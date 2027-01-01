#![forbid(unsafe_code)]
//! Keyed-MAC Bloom filter for zero-PII open-source privacy gating.
//!
//! Commits only a <= 4 KiB bitset (`tests/fixtures/oss_privacy_bloom.json`) keyed with an
//! out-of-repo 256-bit secret (`ORBIS_PRIVACY_FILTER_KEY` or `~/.fleet-watch/privacy_filter.key`).
//! Independent bit indices are sliced from `HMAC-SHA256(key, DOMAIN_TAG || counter || token)`.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

pub const SCHEMA_VERSION: u32 = 1;
pub const MAC_ALG_HMAC_SHA256: &str = "hmac-sha256-v1";
pub const DOMAIN_TAG: &[u8] = b"orbis-privacy-bloom-v1\0";
pub const ALLOWLIST_DOMAIN_TAG: &[u8] = b"orbis-privacy-bloom-allow-v1\0";
pub const KEY_CHECK_DOMAIN_TAG: &[u8] = b"orbis-privacy-bloom-keycheck-v1";

pub const KEY_BYTES: usize = 32;
pub const MAX_KEY_FILE_BYTES: u64 = 512;
pub const DEFAULT_M_BITS: usize = 16_384;
pub const MIN_M_BITS: usize = 1_024;
pub const MAX_M_BITS: usize = 65_536;
pub const DEFAULT_K_HASHES: usize = 16;
pub const MIN_K_HASHES: usize = 1;
pub const MAX_K_HASHES: usize = 32;
pub const MAX_FIXTURE_BYTES: usize = 4_096;
pub const MIN_TOKEN_LEN: usize = 3;
pub const MAX_TOKEN_LEN: usize = 128;

pub const ENV_PRIVACY_FILTER_KEY: &str = "ORBIS_PRIVACY_FILTER_KEY";
pub const ENV_PRIVACY_FILTER_KEY_FILE: &str = "ORBIS_PRIVACY_FILTER_KEY_FILE";
pub const ENV_PRIVACY_BLOOM_FILE: &str = "FW_PRIVACY_BLOOM_FILE";
pub const ENV_PRIVACY_REQUIRE_BLOOM: &str = "FW_PRIVACY_REQUIRE_BLOOM";
pub const DEFAULT_KEY_REL_PATH: &str = ".fleet-watch/privacy_filter.key";
pub const DEFAULT_FIXTURE_REL_PATH: &str = "tests/fixtures/oss_privacy_bloom.json";

/// 256-bit secret key for the keyed Bloom filter. Never prints raw bytes in Debug output.
#[derive(Clone, PartialEq, Eq)]
pub struct PrivacyFilterKey([u8; KEY_BYTES]);

impl fmt::Debug for PrivacyFilterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PrivacyFilterKey(<redacted>)")
    }
}

impl PrivacyFilterKey {
    pub const fn from_bytes(bytes: [u8; KEY_BYTES]) -> Self { Self(bytes) }
    pub const fn as_bytes(&self) -> &[u8; KEY_BYTES] { &self.0 }

    /// Parse a 32-byte key from trimmed 64-char hex or standard/URL-safe base64 (padded or not).
    pub fn parse(raw: &str) -> Result<Self, PrivacyBloomError> {
        let trimmed = raw.trim();
        if trimmed.len() == KEY_BYTES * 2 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            let mut out = [0u8; KEY_BYTES];
            let b = trimmed.as_bytes();
            for i in 0..KEY_BYTES {
                let hi = hex_nibble(b[i * 2]).ok_or(PrivacyBloomError::InvalidKey)?;
                let lo = hex_nibble(b[i * 2 + 1]).ok_or(PrivacyBloomError::InvalidKey)?;
                out[i] = (hi << 4) | lo;
            }
            return Ok(Self(out));
        }
        for decoded in [
            STANDARD.decode(trimmed),
            STANDARD_NO_PAD.decode(trimmed),
            URL_SAFE.decode(trimmed),
            URL_SAFE_NO_PAD.decode(trimmed),
        ] {
            if let Ok(bytes) = decoded
                && bytes.len() == KEY_BYTES
            {
                let mut out = [0u8; KEY_BYTES];
                out.copy_from_slice(&bytes);
                return Ok(Self(out));
            }
        }
        Err(PrivacyBloomError::InvalidKey)
    }

    /// Load a key from disk, enforcing `<= MAX_KEY_FILE_BYTES` before reading.
    pub fn from_file(path: &Path) -> Result<Self, PrivacyBloomError> {
        let meta = std::fs::metadata(path).map_err(|_| PrivacyBloomError::KeyReadFailed)?;
        if meta.len() > MAX_KEY_FILE_BYTES {
            return Err(PrivacyBloomError::InvalidKey);
        }
        let raw = std::fs::read_to_string(path).map_err(|_| PrivacyBloomError::KeyReadFailed)?;
        Self::parse(&raw)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrivacyBloomError {
    InvalidKey,
    KeyReadFailed,
    KeyMismatch,
    EmptyRequiredBitset,
    FixtureTooLarge,
    FixtureReadFailed,
    InvalidJson,
    UnsupportedSchema,
    UnsupportedMacAlg,
    InvalidParameters,
    InvalidBitset,
    InvalidAllowlistEntry,
    InvalidKeyCheckMac,
    InvalidToken,
}

impl fmt::Display for PrivacyBloomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidKey => "privacy filter key must decode to 32 bytes (hex or base64)",
            Self::KeyReadFailed => "failed to read privacy filter key file",
            Self::KeyMismatch => "privacy filter key does not match fixture key_check_mac",
            Self::EmptyRequiredBitset => "required privacy bloom fixture has an empty bitset",
            Self::FixtureTooLarge => "privacy bloom fixture exceeds 4 KiB limit",
            Self::FixtureReadFailed => "failed to read privacy bloom fixture",
            Self::InvalidJson => "invalid privacy bloom JSON payload",
            Self::UnsupportedSchema => "unsupported privacy bloom schema_version",
            Self::UnsupportedMacAlg => "unsupported privacy bloom mac_alg",
            Self::InvalidParameters => "invalid privacy bloom m_bits or k_hashes",
            Self::InvalidBitset => "invalid privacy bloom base64 bitset or length mismatch",
            Self::InvalidAllowlistEntry => "invalid privacy bloom allowlist_macs entry",
            Self::InvalidKeyCheckMac => "invalid privacy bloom key_check_mac hex",
            Self::InvalidToken => "invalid or non-extractable canonical privacy bloom token",
        })
    }
}

impl std::error::Error for PrivacyBloomError {}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub struct AllowlistMac {
    pub path: String,
    pub mac16: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct FixtureWire {
    schema_version: u32,
    mac_alg: String,
    m_bits: usize,
    k_hashes: usize,
    bits_b64: String,
    #[serde(default)]
    allowlist_macs: Vec<AllowlistMac>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key_check_mac: Option<String>,
}

/// Validated keyed-MAC Bloom filter ready for insertion or read-only scanning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyedBloomFilter {
    m_bits: usize,
    k_hashes: usize,
    bits: Vec<u8>,
    allowlist: HashSet<(String, String)>,
    key_check_mac: Option<String>,
}

impl KeyedBloomFilter {
    pub fn new(m_bits: usize, k_hashes: usize) -> Result<Self, PrivacyBloomError> {
        validate_params(m_bits, k_hashes)?;
        Ok(Self {
            m_bits,
            k_hashes,
            bits: vec![0u8; m_bits / 8],
            allowlist: HashSet::new(),
            key_check_mac: None,
        })
    }

    pub fn with_defaults() -> Self {
        Self::new(DEFAULT_M_BITS, DEFAULT_K_HASHES).expect("default bloom parameters are valid")
    }

    pub fn m_bits(&self) -> usize { self.m_bits }
    pub fn k_hashes(&self) -> usize { self.k_hashes }
    pub fn bitset_bytes(&self) -> &[u8] { &self.bits }
    pub fn key_check_mac(&self) -> Option<&str> { self.key_check_mac.as_deref() }
    pub fn is_empty_bitset(&self) -> bool { self.bits.iter().all(|&b| b == 0) }
    pub fn set_key_check(&mut self, key: &PrivacyFilterKey) {
        self.key_check_mac = Some(compute_key_check_mac(key));
    }

    /// Verify `key_check_mac` when present and enforce non-empty bitset when required.
    pub fn validate_for_key(
        &self,
        key: &PrivacyFilterKey,
        require_non_empty: bool,
    ) -> Result<(), PrivacyBloomError> {
        if let Some(expected) = &self.key_check_mac {
            let actual = compute_key_check_mac(key);
            if !constant_time_eq(expected.as_bytes(), actual.as_bytes()) {
                return Err(PrivacyBloomError::KeyMismatch);
            }
        }
        if require_non_empty && self.is_empty_bitset() {
            return Err(PrivacyBloomError::EmptyRequiredBitset);
        }
        Ok(())
    }

    pub fn from_json_bytes(raw: &[u8]) -> Result<Self, PrivacyBloomError> {
        if raw.len() > MAX_FIXTURE_BYTES {
            return Err(PrivacyBloomError::FixtureTooLarge);
        }
        let wire: FixtureWire =
            serde_json::from_slice(raw).map_err(|_| PrivacyBloomError::InvalidJson)?;
        if wire.schema_version != SCHEMA_VERSION {
            return Err(PrivacyBloomError::UnsupportedSchema);
        }
        if wire.mac_alg != MAC_ALG_HMAC_SHA256 {
            return Err(PrivacyBloomError::UnsupportedMacAlg);
        }
        validate_params(wire.m_bits, wire.k_hashes)?;
        let bits = STANDARD
            .decode(wire.bits_b64.trim())
            .map_err(|_| PrivacyBloomError::InvalidBitset)?;
        if bits.len() != wire.m_bits / 8 {
            return Err(PrivacyBloomError::InvalidBitset);
        }
        let mut allowlist = HashSet::with_capacity(wire.allowlist_macs.len());
        for entry in wire.allowlist_macs {
            let norm_path = normalize_rel_path(&entry.path);
            if norm_path.is_empty() || !is_lower_hex(&entry.mac16, 16) {
                return Err(PrivacyBloomError::InvalidAllowlistEntry);
            }
            allowlist.insert((norm_path, entry.mac16));
        }
        if let Some(mac) = &wire.key_check_mac
            && !is_lower_hex(mac, 64)
        {
            return Err(PrivacyBloomError::InvalidKeyCheckMac);
        }
        Ok(Self {
            m_bits: wire.m_bits,
            k_hashes: wire.k_hashes,
            bits,
            allowlist,
            key_check_mac: wire.key_check_mac,
        })
    }

    pub fn from_file(path: &Path) -> Result<Self, PrivacyBloomError> {
        let meta = std::fs::metadata(path).map_err(|_| PrivacyBloomError::FixtureReadFailed)?;
        if meta.len() > MAX_FIXTURE_BYTES as u64 {
            return Err(PrivacyBloomError::FixtureTooLarge);
        }
        let raw = std::fs::read(path).map_err(|_| PrivacyBloomError::FixtureReadFailed)?;
        Self::from_json_bytes(&raw)
    }

    pub fn to_json_bytes(&self) -> Result<Vec<u8>, PrivacyBloomError> {
        let mut allowlist_macs: Vec<AllowlistMac> = self
            .allowlist
            .iter()
            .map(|(path, mac16)| AllowlistMac { path: path.clone(), mac16: mac16.clone() })
            .collect();
        allowlist_macs.sort_by(|a, b| (&a.path, &a.mac16).cmp(&(&b.path, &b.mac16)));
        let wire = FixtureWire {
            schema_version: SCHEMA_VERSION,
            mac_alg: MAC_ALG_HMAC_SHA256.to_owned(),
            m_bits: self.m_bits,
            k_hashes: self.k_hashes,
            bits_b64: STANDARD.encode(&self.bits),
            allowlist_macs,
            key_check_mac: self.key_check_mac.clone(),
        };
        let mut out = serde_json::to_vec_pretty(&wire).map_err(|_| PrivacyBloomError::InvalidJson)?;
        out.push(b'\n');
        if out.len() > MAX_FIXTURE_BYTES {
            return Err(PrivacyBloomError::FixtureTooLarge);
        }
        Ok(out)
    }

    /// Insert a single canonical token (must round-trip through `extract_canonical_tokens`).
    pub fn insert_token(
        &mut self,
        key: &PrivacyFilterKey,
        raw_token: &str,
    ) -> Result<(), PrivacyBloomError> {
        let token = canonicalize_token(raw_token).ok_or(PrivacyBloomError::InvalidToken)?;
        if !extract_canonical_tokens(&token).iter().any(|t| t == &token) {
            return Err(PrivacyBloomError::InvalidToken);
        }
        self.validate_for_key(key, false)?;
        if self.key_check_mac.is_none() {
            self.set_key_check(key);
        }
        let m_bits = self.m_bits;
        let k_hashes = self.k_hashes;
        visit_bit_indices(m_bits, k_hashes, key, &token, |bit| {
            self.bits[bit >> 3] |= 1u8 << (bit & 7);
            true
        });
        Ok(())
    }

    pub fn insert_allowlist(
        &mut self,
        key: &PrivacyFilterKey,
        rel_path: &str,
        raw_token: &str,
    ) -> Result<(), PrivacyBloomError> {
        let norm_path = normalize_rel_path(rel_path);
        let token = canonicalize_token(raw_token).ok_or(PrivacyBloomError::InvalidToken)?;
        if norm_path.is_empty() {
            return Err(PrivacyBloomError::InvalidAllowlistEntry);
        }
        self.validate_for_key(key, false)?;
        self.allowlist
            .insert((norm_path.clone(), allowlist_mac16(key, &norm_path, &token)));
        Ok(())
    }

    pub fn contains_token(&self, key: &PrivacyFilterKey, raw_token: &str) -> bool {
        if self.is_empty_bitset() {
            return false;
        }
        let Some(token) = canonicalize_token(raw_token) else {
            return false;
        };
        self.contains_canonical(key, &token, None)
    }

    fn contains_canonical(
        &self,
        key: &PrivacyFilterKey,
        canonical: &str,
        norm_path: Option<&str>,
    ) -> bool {
        let mut all_set = true;
        visit_bit_indices(self.m_bits, self.k_hashes, key, canonical, |bit| {
            if (self.bits[bit >> 3] & (1u8 << (bit & 7))) == 0 {
                all_set = false;
                return false;
            }
            true
        });
        if !all_set {
            return false;
        }
        if let Some(path) = norm_path
            && !self.allowlist.is_empty()
        {
            let mac16 = allowlist_mac16(key, path, canonical);
            if self.allowlist.contains(&(path.to_owned(), mac16)) {
                return false;
            }
        }
        true
    }

    pub fn matches_text(&self, key: &PrivacyFilterKey, text: &str, rel_path: Option<&str>) -> bool {
        if self.is_empty_bitset() {
            return false;
        }
        let norm_path = rel_path.map(normalize_rel_path);
        let path_ref = norm_path.as_deref().filter(|p| !p.is_empty());
        let mut seen = HashSet::new();
        let mut matched = false;
        visit_canonical_tokens(text, |token| {
            if !matched
                && seen.insert(token.to_owned())
                && self.contains_canonical(key, token, path_ref)
            {
                matched = true;
            }
        });
        matched
    }

    pub fn matching_lines(
        &self,
        key: &PrivacyFilterKey,
        text: &str,
        rel_path: Option<&str>,
    ) -> Vec<usize> {
        if self.is_empty_bitset() {
            return Vec::new();
        }
        let norm_path = rel_path.map(normalize_rel_path);
        let path_ref = norm_path.as_deref().filter(|p| !p.is_empty());
        let mut hit_lines = Vec::new();
        let mut cache: HashMap<String, bool> = HashMap::new();
        for (idx, line) in text.lines().enumerate() {
            let mut line_hit = false;
            visit_canonical_tokens(line, |token| {
                if line_hit {
                    return;
                }
                let matched = match cache.get(token) {
                    Some(&v) => v,
                    None => {
                        let v = self.contains_canonical(key, token, path_ref);
                        cache.insert(token.to_owned(), v);
                        v
                    }
                };
                if matched {
                    line_hit = true;
                }
            });
            if line_hit {
                hit_lines.push(idx + 1);
            }
        }
        hit_lines
    }
}

/// Slice `k_hashes` independent `log2(m_bits)`-bit indices from counter-mode HMAC-SHA256 blocks.
fn visit_bit_indices(
    m_bits: usize,
    k_hashes: usize,
    key: &PrivacyFilterKey,
    canonical: &str,
    mut f: impl FnMut(usize) -> bool,
) {
    let bits_per_index = m_bits.trailing_zeros();
    let mask = (m_bits - 1) as u32;
    let mut emitted = 0usize;
    let mut acc: u32 = 0;
    let mut acc_bits: u32 = 0;
    let mut counter: u8 = 0;
    while emitted < k_hashes {
        let mut msg = Vec::with_capacity(DOMAIN_TAG.len() + 1 + canonical.len());
        msg.extend_from_slice(DOMAIN_TAG);
        msg.push(counter);
        msg.extend_from_slice(canonical.as_bytes());
        let digest = hmac_sha256(key.as_bytes(), &msg);
        counter = counter.wrapping_add(1);
        for &byte in &digest {
            acc |= u32::from(byte) << acc_bits;
            acc_bits += 8;
            while acc_bits >= bits_per_index && emitted < k_hashes {
                let bit = (acc & mask) as usize;
                acc >>= bits_per_index;
                acc_bits -= bits_per_index;
                emitted += 1;
                if !f(bit) {
                    return;
                }
            }
            if emitted == k_hashes {
                return;
            }
        }
    }
}

pub fn compute_key_check_mac(key: &PrivacyFilterKey) -> String {
    encode_hex(&hmac_sha256(key.as_bytes(), KEY_CHECK_DOMAIN_TAG))
}

pub fn load_key_from_env() -> Result<Option<PrivacyFilterKey>, PrivacyBloomError> {
    if let Ok(raw) = std::env::var(ENV_PRIVACY_FILTER_KEY)
        && !raw.trim().is_empty()
    {
        return PrivacyFilterKey::parse(&raw).map(Some);
    }
    if let Ok(path_str) = std::env::var(ENV_PRIVACY_FILTER_KEY_FILE)
        && !path_str.trim().is_empty()
    {
        return PrivacyFilterKey::from_file(Path::new(path_str.trim())).map(Some);
    }
    if let Some(default_path) = default_key_path()
        && default_path.is_file()
    {
        return PrivacyFilterKey::from_file(&default_path).map(Some);
    }
    Ok(None)
}

pub fn default_key_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))?;
    Some(PathBuf::from(home).join(DEFAULT_KEY_REL_PATH))
}

/// Whether the Bloom filter is mandatory, read through `env_get`. Missing and unrecognized
/// values leave it optional.
pub fn require_bloom_with(env_get: impl Fn(&str) -> Option<String>) -> bool {
    env_get(ENV_PRIVACY_REQUIRE_BLOOM)
        .as_deref()
        .and_then(crate::env_bool::parse)
        == Some(true)
}

pub fn require_bloom_from_env() -> bool {
    require_bloom_with(|name| std::env::var(name).ok())
}

pub fn canonicalize_token(raw: &str) -> Option<String> {
    let lowered = raw.trim().to_lowercase();
    if !(MIN_TOKEN_LEN..=MAX_TOKEN_LEN).contains(&lowered.len())
        || lowered.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return None;
    }
    Some(lowered)
}

pub fn normalize_rel_path(path: &str) -> String {
    let mut s = path.trim().replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_owned();
    }
    while let Some(rest) = s.strip_prefix('/') {
        s = rest.to_owned();
    }
    s.to_ascii_lowercase()
}

pub fn extract_canonical_tokens(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    visit_canonical_tokens(text, |token| {
        if seen.insert(token.to_owned()) {
            out.push(token.to_owned());
        }
    });
    out
}

fn visit_canonical_tokens(text: &str, mut emit: impl FnMut(&str)) {
    let lowered = if text.is_ascii() { text.to_ascii_lowercase() } else { text.to_lowercase() };
    let bytes = lowered.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && !is_span_byte(bytes[i]) {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && is_span_byte(bytes[i]) {
            i += 1;
        }
        if start == i {
            break;
        }
        let span = trim_non_alnum(&lowered[start..i]);
        if span.is_empty() {
            continue;
        }
        if span.contains('@') {
            let mut parts = span.split('@');
            if let (Some(raw_l), Some(raw_d), None) = (parts.next(), parts.next(), parts.next()) {
                let (local, domain) = (trim_non_alnum(raw_l), trim_non_alnum(raw_d));
                if !local.is_empty() && !domain.is_empty() && domain.contains('.') {
                    emit_if_bounded(&format!("{local}@{domain}"), &mut emit);
                }
            }
            for part in span.split('@') {
                emit_compound(part, &mut emit);
            }
        } else {
            emit_compound(span, &mut emit);
        }
    }
}

fn emit_compound(raw: &str, emit: &mut impl FnMut(&str)) {
    let span = trim_non_alnum(raw);
    if span.is_empty() {
        return;
    }
    emit_if_bounded(span, emit);
    for seg in span.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')) {
        let trimmed = trim_non_alnum(seg);
        if trimmed.is_empty() {
            continue;
        }
        emit_if_bounded(trimmed, emit);
        for sep in ['_', '-'] {
            if trimmed.contains(sep) {
                for part in trimmed.split(sep) {
                    let p = trim_non_alnum(part);
                    if !p.is_empty() {
                        emit_if_bounded(p, emit);
                    }
                }
            }
        }
    }
    for word in span.split(|c: char| !c.is_ascii_alphanumeric()) {
        if !word.is_empty() {
            emit_if_bounded(word, emit);
        }
    }
}

fn emit_if_bounded(token: &str, emit: &mut impl FnMut(&str)) {
    if (MIN_TOKEN_LEN..=MAX_TOKEN_LEN).contains(&token.len()) {
        emit(token);
    }
}

fn is_span_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-' | b'@')
}

fn trim_non_alnum(s: &str) -> &str {
    s.trim_matches(|c: char| !c.is_ascii_alphanumeric())
}

/// RFC 2104 HMAC-SHA256 using a 32-byte key (zero extra crates beyond `sha2`).
pub fn hmac_sha256(key: &[u8; KEY_BYTES], msg: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..KEY_BYTES {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    outer.finalize().into()
}

pub fn allowlist_mac16(key: &PrivacyFilterKey, norm_path: &str, canonical_token: &str) -> String {
    let mut msg =
        Vec::with_capacity(ALLOWLIST_DOMAIN_TAG.len() + norm_path.len() + 1 + canonical_token.len());
    msg.extend_from_slice(ALLOWLIST_DOMAIN_TAG);
    msg.extend_from_slice(norm_path.as_bytes());
    msg.push(0);
    msg.extend_from_slice(canonical_token.as_bytes());
    encode_hex(&hmac_sha256(key.as_bytes(), &msg)[..8])
}

fn validate_params(m_bits: usize, k_hashes: usize) -> Result<(), PrivacyBloomError> {
    if !(MIN_M_BITS..=MAX_M_BITS).contains(&m_bits)
        || !m_bits.is_power_of_two()
        || !(MIN_K_HASHES..=MAX_K_HASHES).contains(&k_hashes)
    {
        return Err(PrivacyBloomError::InvalidParameters);
    }
    Ok(())
}

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (&x, &y)| acc | (x ^ y)) == 0
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_bloom_reads_the_shared_bool_vocabulary_and_defaults_off() {
        let with = |value: Option<&str>| {
            require_bloom_with(|name| {
                assert_eq!(name, ENV_PRIVACY_REQUIRE_BLOOM);
                value.map(str::to_owned)
            })
        };
        assert!(["1", "true", "on", "YES"].into_iter().all(|on| with(Some(on))));
        let off = [None, Some(""), Some("0"), Some("false"), Some("maybe")];
        assert!(!off.into_iter().any(with));
    }

    #[test]
    fn hmac_sha256_matches_known_vector() {
        let key = [0x0bu8; KEY_BYTES];
        assert_eq!(
            encode_hex(&hmac_sha256(&key, b"Hi There")),
            "198a607eb44bfbc69903a0f1cf2bbdc5ba0aa3f3d9ae3c1c7a3b1696a0b68cf7"
        );
    }

    #[test]
    fn key_parser_accepts_hex_padded_and_unpadded_base64_and_rejects_corrupt() {
        let raw = [0x5au8; KEY_BYTES];
        let k1 = PrivacyFilterKey::parse(&encode_hex(&raw)).expect("hex");
        let k2 = PrivacyFilterKey::parse(&STANDARD.encode(raw)).expect("std b64");
        let k3 = PrivacyFilterKey::parse(&STANDARD_NO_PAD.encode(raw)).expect("std nopad");
        let k4 = PrivacyFilterKey::parse(&URL_SAFE_NO_PAD.encode(raw)).expect("url nopad");
        assert_eq!((&k1, &k1, &k1), (&k2, &k3, &k4));
        assert_eq!(format!("{k1:?}"), "PrivacyFilterKey(<redacted>)");
        assert_eq!(PrivacyFilterKey::parse("short"), Err(PrivacyBloomError::InvalidKey));
        assert_eq!(
            PrivacyFilterKey::parse(&format!("{}!!!", STANDARD_NO_PAD.encode(raw))),
            Err(PrivacyBloomError::InvalidKey)
        );
    }

    #[test]
    fn catches_synthetic_pii_subtokens_key_check_mac_and_cross_language_parity() {
        let key = PrivacyFilterKey::from_bytes([0x42; KEY_BYTES]);
        let wrong_key = PrivacyFilterKey::from_bytes([0x99; KEY_BYTES]);
        let secrets = [
            "synth_user_91",
            "DESKTOP-9X4K2M1",
            "PrivateVaultDir",
            "jane.synth@corp-priv.example",
        ];
        let mut bloom = KeyedBloomFilter::with_defaults();
        assert_eq!(bloom.validate_for_key(&key, true), Err(PrivacyBloomError::EmptyRequiredBitset));
        assert_eq!(bloom.insert_token(&key, "bad/path"), Err(PrivacyBloomError::InvalidToken));
        for token in secrets {
            bloom.insert_token(&key, token).expect("insert");
        }
        // Cross-language bit-for-bit parity with `tools/privacy_bloom_gen.py`.
        let bitset_digest: [u8; 32] = Sha256::digest(bloom.bitset_bytes()).into();
        assert_eq!(
            encode_hex(&bitset_digest),
            "5091e2e8bf0c0866a773db01fc36b8744491c23090e5a2afa52c9b486401fab3"
        );
        assert_eq!(
            bloom.key_check_mac(),
            Some("a99d4fc35f391e93e586d33f1f0646b640b04a0b805bd2c0fecff1f4005be1a7")
        );
        assert_eq!(bloom.validate_for_key(&key, true), Ok(()));
        assert_eq!(bloom.validate_for_key(&wrong_key, false), Err(PrivacyBloomError::KeyMismatch));

        let json_bytes = bloom.to_json_bytes().expect("serialize");
        assert!(json_bytes.len() <= MAX_FIXTURE_BYTES);
        let lower_json = String::from_utf8_lossy(&json_bytes).to_ascii_lowercase();
        for token in secrets {
            assert!(!lower_json.contains(&token.to_ascii_lowercase()));
        }

        let loaded = KeyedBloomFilter::from_json_bytes(&json_bytes).expect("roundtrip");
        assert!(loaded.matches_text(&key, concat!(r"C:\Users\", "synth_user_91", r"\app.rs"), None));
        assert!(loaded.matches_text(&key, "host = \"prefix_DESKTOP-9X4K2M1\"", None));
        assert!(loaded.matches_text(&key, "env-synth_user_91", None));
        assert!(loaded.matches_text(&key, "/mnt/d/PrivateVaultDir/notes.md", None));
        assert!(loaded.matches_text(&key, "owner: jane.synth@corp-priv.example", None));
        assert_eq!(
            loaded.matching_lines(&key, "ok\nhost = prefix_DESKTOP-9X4K2M1\nok\n/tmp/PrivateVaultDir/a", None),
            vec![2, 4]
        );
        assert!(!loaded.matches_text(&wrong_key, "DESKTOP-9X4K2M1", None));
    }

    #[test]
    fn keyed_allowlist_suppresses_only_exact_path_and_token() {
        let key = PrivacyFilterKey::from_bytes([0x17; KEY_BYTES]);
        let mut bloom = KeyedBloomFilter::with_defaults();
        bloom.insert_token(&key, "synthfolder").expect("insert");
        bloom.insert_allowlist(&key, "docs/allowed.md", "synthfolder").expect("allowlist");
        let bytes = bloom.to_json_bytes().expect("serialize");
        assert!(!String::from_utf8_lossy(&bytes).to_ascii_lowercase().contains("synthfolder"));
        let loaded = KeyedBloomFilter::from_json_bytes(&bytes).expect("load");
        assert!(!loaded.matches_text(&key, "ref: synthfolder", Some("docs/allowed.md")));
        assert!(loaded.matches_text(&key, "ref: synthfolder", Some("docs/other.md")));
    }

    #[test]
    fn zero_false_positives_over_100_000_benign_words_across_five_keys() {
        for seed in [0x11u8, 0x37, 0x73, 0xa5, 0xef] {
            let key = PrivacyFilterKey::from_bytes([seed; KEY_BYTES]);
            let mut bloom = KeyedBloomFilter::with_defaults();
            for i in 0..256 {
                bloom.insert_token(&key, &format!("priv_secret_token_{i:03}")).expect("insert");
            }
            let fps = (0..100_000)
                .filter(|i| bloom.contains_token(&key, &format!("benign_code_identifier_{i:06}")))
                .count();
            assert_eq!(fps, 0, "seed 0x{seed:02x} had {fps} false positives");
        }
    }
}
