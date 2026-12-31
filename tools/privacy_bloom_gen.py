"""Keyed-MAC Bloom filter generator and runtime matcher for OSS privacy gating.

Produces a <= 4 KiB (`~2 KiB` bitset) keyed HMAC-SHA256 Bloom filter JSON fixture
with zero plaintext PII substrings. Pure Python 3.9+ stdlib; bit-for-bit compatible
with `rust/crates/fw-core/src/privacy_bloom.rs`.
"""

from __future__ import annotations

import argparse
import base64
from dataclasses import dataclass
import hmac
import json
import os
from pathlib import Path
import re
import secrets
import sys
import unicodedata

SCHEMA_VERSION = 1
MAC_ALG_HMAC_SHA256 = "hmac-sha256-v1"
DOMAIN_TAG = b"orbis-privacy-bloom-v1\x00"
ALLOWLIST_DOMAIN_TAG = b"orbis-privacy-bloom-allow-v1\x00"
KEY_CHECK_DOMAIN_TAG = b"orbis-privacy-bloom-keycheck-v1"
KEY_BYTES, MAX_KEY_FILE_BYTES = 32, 512
DEFAULT_M_BITS, MIN_M_BITS, MAX_M_BITS = 16_384, 1_024, 65_536
DEFAULT_K_HASHES, MIN_K_HASHES, MAX_K_HASHES = 16, 1, 32
MAX_FIXTURE_BYTES, MIN_TOKEN_LEN, MAX_TOKEN_LEN = 4_096, 3, 128

ENV_PRIVACY_FILTER_KEY = "ORBIS_PRIVACY_FILTER_KEY"
ENV_PRIVACY_FILTER_KEY_FILE = "ORBIS_PRIVACY_FILTER_KEY_FILE"
ENV_PRIVACY_BLOOM_FILE = "FW_PRIVACY_BLOOM_FILE"
ENV_PRIVACY_REQUIRE_BLOOM = "FW_PRIVACY_REQUIRE_BLOOM"
DEFAULT_KEY_REL_PATH = Path(".fleet-watch") / "privacy_filter.key"
DEFAULT_FIXTURE_REL_PATH = Path("tests") / "fixtures" / "oss_privacy_bloom.json"

_SPAN_RE = re.compile(r"[a-z0-9._%+\-@]+")
_NON_COMPOUND_RE = re.compile(r"[^a-z0-9_\-]+")
_NON_ALNUM_RE = re.compile(r"[^a-z0-9]+")
_HEX16_RE = re.compile(r"^[0-9a-f]{16}\Z")
_HEX64_LOWER_RE = re.compile(r"^[0-9a-f]{64}\Z")
_HEX64_RE = re.compile(r"^[0-9a-fA-F]{64}\Z")
_URLSAFE_B64_RE = re.compile(r"^[A-Za-z0-9_\-]+={0,2}\Z")


def parse_filter_key(raw: str) -> bytes:
    """Parse a 32-byte key from 64-char hex or validated standard/URL-safe base64."""
    trimmed = raw.strip()
    if _HEX64_RE.fullmatch(trimmed):
        return bytes.fromhex(trimmed)
    padded = trimmed + "=" * ((4 - len(trimmed) % 4) % 4)
    try:
        decoded = base64.b64decode(padded.encode("ascii"), validate=True)
        if len(decoded) == KEY_BYTES:
            return decoded
    except (ValueError, UnicodeEncodeError):
        pass
    if _URLSAFE_B64_RE.fullmatch(padded):
        try:
            decoded = base64.urlsafe_b64decode(padded.encode("ascii"))
            if len(decoded) == KEY_BYTES:
                return decoded
        except (ValueError, UnicodeEncodeError):
            pass
    raise ValueError("Privacy filter key must decode to 32 bytes (hex or valid base64)")


def _read_bounded_bytes(path: Path, limit: int, label: str) -> bytes:
    try:
        size = path.stat().st_size
    except OSError as exc:
        raise FileNotFoundError(f"Configured {label} file not found") from exc
    if size > limit:
        raise ValueError(f"{label} exceeds {limit} byte limit")
    with path.open("rb") as fh:
        data = fh.read(limit + 1)
    if len(data) > limit:
        raise ValueError(f"{label} exceeds {limit} byte limit")
    return data


def load_key_from_file(path: Path) -> bytes:
    data = _read_bounded_bytes(path, MAX_KEY_FILE_BYTES, "privacy filter key")
    try:
        return parse_filter_key(data.decode("utf-8"))
    except UnicodeDecodeError as exc:
        raise ValueError("Privacy filter key file is not valid UTF-8") from exc


def default_key_path(environ=None) -> Path | None:
    if environ is not None:
        home = (environ.get("HOME") or "").strip() or (environ.get("USERPROFILE") or "").strip()
    else:
        home = (os.environ.get("HOME") or "").strip() or (os.environ.get("USERPROFILE") or "").strip()
    return Path(home) / DEFAULT_KEY_REL_PATH if home else None


def load_key_from_env(*, environ=None) -> bytes | None:
    raw = (
        environ.get(ENV_PRIVACY_FILTER_KEY, "") if environ is not None else os.environ.get(ENV_PRIVACY_FILTER_KEY, "")
    ).strip()
    if raw:
        return parse_filter_key(raw)
    key_file = (
        environ.get(ENV_PRIVACY_FILTER_KEY_FILE, "")
        if environ is not None
        else os.environ.get(ENV_PRIVACY_FILTER_KEY_FILE, "")
    ).strip()
    if key_file:
        target = Path(key_file)
        if not target.is_file():
            raise FileNotFoundError("Configured privacy filter key file not found")
        return load_key_from_file(target)
    default_path = default_key_path(environ)
    return load_key_from_file(default_path) if (default_path is not None and default_path.is_file()) else None


def require_bloom_enabled(*, environ=None) -> bool:
    raw = (
        environ.get(ENV_PRIVACY_REQUIRE_BLOOM, "")
        if environ is not None
        else os.environ.get(ENV_PRIVACY_REQUIRE_BLOOM, "")
    )
    return raw.strip().lower() in ("1", "true", "yes", "on")


def normalize_rel_path(path: str) -> str:
    s = path.strip().replace("\\", "/")
    while s.startswith("./"):
        s = s[2:]
    while s.startswith("/"):
        s = s[1:]
    return s.lower()


def canonicalize_token(raw: str) -> str | None:
    text = raw.strip()
    if not text.isascii():
        text = unicodedata.normalize("NFKC", text)
    lowered = text.lower()
    encoded = lowered.encode("utf-8")
    if not (MIN_TOKEN_LEN <= len(encoded) <= MAX_TOKEN_LEN):
        return None
    return None if any(b < 0x20 or b == 0x7F or b == 0x20 for b in encoded) else lowered


def _trim_non_alnum(s: str) -> str:
    start, end = 0, len(s)
    while start < end and not (s[start].isascii() and s[start].isalnum()):
        start += 1
    while end > start and not (s[end - 1].isascii() and s[end - 1].isalnum()):
        end -= 1
    return s[start:end]


def _emit_bounded(tok: str, out: set[str]) -> None:
    if MIN_TOKEN_LEN <= len(tok) <= MAX_TOKEN_LEN:
        out.add(tok)


def _emit_compound(raw: str, out: set[str]) -> None:
    span = _trim_non_alnum(raw)
    if not span:
        return
    _emit_bounded(span, out)
    for seg in _NON_COMPOUND_RE.split(span):
        trimmed = _trim_non_alnum(seg)
        if not trimmed:
            continue
        _emit_bounded(trimmed, out)
        for sep in ("_", "-"):
            if sep in trimmed:
                for part in trimmed.split(sep):
                    p = _trim_non_alnum(part)
                    if p:
                        _emit_bounded(p, out)
    for word in _NON_ALNUM_RE.split(span):
        if word:
            _emit_bounded(word, out)


def extract_canonical_tokens(data: bytes | str) -> set[str]:
    """Extract deterministic multi-granularity canonical tokens matching fw-core."""
    text = data.decode("utf-8", errors="ignore") if isinstance(data, bytes) else data
    if not text.isascii():
        text = unicodedata.normalize("NFKC", text)
    tokens: set[str] = set()
    for match in _SPAN_RE.finditer(text.lower()):
        span = _trim_non_alnum(match.group(0))
        if not span:
            continue
        if "@" in span:
            parts = span.split("@")
            if len(parts) == 2:
                local, domain = _trim_non_alnum(parts[0]), _trim_non_alnum(parts[1])
                if local and domain and "." in domain:
                    _emit_bounded(f"{local}@{domain}", tokens)
            for part in parts:
                _emit_compound(part, tokens)
        else:
            _emit_compound(span, tokens)
    return tokens


def _validate_params(m_bits: int, k_hashes: int) -> None:
    if not isinstance(m_bits, int) or isinstance(m_bits, bool):
        raise ValueError("m_bits must be an integer")
    if not isinstance(k_hashes, int) or isinstance(k_hashes, bool):
        raise ValueError("k_hashes must be an integer")
    if not (MIN_M_BITS <= m_bits <= MAX_M_BITS) or (m_bits & (m_bits - 1)) != 0:
        raise ValueError(f"m_bits must be a power of 2 in [{MIN_M_BITS}, {MAX_M_BITS}]")
    if not (MIN_K_HASHES <= k_hashes <= MAX_K_HASHES):
        raise ValueError(f"k_hashes must be in [{MIN_K_HASHES}, {MAX_K_HASHES}]")


def compute_key_check_mac(key: bytes) -> str:
    return hmac.digest(key, KEY_CHECK_DOMAIN_TAG, "sha256").hex()


def allowlist_mac16(key: bytes, norm_path: str, canonical_token: str) -> str:
    msg = ALLOWLIST_DOMAIN_TAG + norm_path.encode("utf-8") + b"\x00" + canonical_token.encode("utf-8")
    return hmac.digest(key, msg, "sha256")[:8].hex()


@dataclass
class KeyedBloomFilter:
    m_bits: int
    k_hashes: int
    bits: bytearray
    allowlist: set[tuple[str, str]]
    key_check_mac: str | None = None

    @classmethod
    def empty(cls, m_bits: int = DEFAULT_M_BITS, k_hashes: int = DEFAULT_K_HASHES) -> "KeyedBloomFilter":
        _validate_params(m_bits, k_hashes)
        return cls(m_bits=m_bits, k_hashes=k_hashes, bits=bytearray(m_bits // 8), allowlist=set())

    def is_empty_bitset(self) -> bool:
        return not any(self.bits)

    def set_key_check(self, key: bytes) -> None:
        self.key_check_mac = compute_key_check_mac(key)

    def validate_for_key(self, key: bytes, *, require_non_empty: bool = False) -> None:
        if self.key_check_mac is not None:
            if not hmac.compare_digest(self.key_check_mac, compute_key_check_mac(key)):
                raise ValueError("Privacy filter key does not match fixture key_check_mac")
        if require_non_empty and self.is_empty_bitset():
            raise ValueError("Required privacy bloom fixture has an empty bitset")

    def _index_stream_int(self, key: bytes, canonical_token: str) -> tuple[int, int, int]:
        bpi = self.m_bits.bit_length() - 1
        mask = self.m_bits - 1
        blocks = ((self.k_hashes * bpi + 7) // 8 + 31) // 32
        tok_bytes = canonical_token.encode("utf-8")
        if blocks == 1:
            raw = hmac.digest(key, DOMAIN_TAG + b"\x00" + tok_bytes, "sha256")
        else:
            raw = b"".join(hmac.digest(key, DOMAIN_TAG + bytes((c,)) + tok_bytes, "sha256") for c in range(blocks))
        return int.from_bytes(raw, "little"), bpi, mask

    def insert_token(self, key: bytes, raw_token: str) -> None:
        token = canonicalize_token(raw_token)
        if token is None or token not in extract_canonical_tokens(token):
            raise ValueError("Invalid or non-extractable privacy bloom token")
        self.validate_for_key(key, require_non_empty=False)
        if self.key_check_mac is None:
            self.set_key_check(key)
        val, bpi, mask = self._index_stream_int(key, token)
        for i in range(self.k_hashes):
            bit = (val >> (i * bpi)) & mask
            self.bits[bit >> 3] |= 1 << (bit & 7)

    def insert_allowlist(self, key: bytes, rel_path: str, raw_token: str) -> None:
        norm_path, token = normalize_rel_path(rel_path), canonicalize_token(raw_token)
        if not norm_path or token is None:
            raise ValueError("Invalid allowlist path or token")
        self.validate_for_key(key, require_non_empty=False)
        self.allowlist.add((norm_path, allowlist_mac16(key, norm_path, token)))

    def contains_canonical(self, key: bytes, canonical: str, norm_path: str | None = None) -> bool:
        if self.is_empty_bitset():
            return False
        val, bpi, mask = self._index_stream_int(key, canonical)
        bits = self.bits
        for i in range(self.k_hashes):
            bit = (val >> (i * bpi)) & mask
            if not (bits[bit >> 3] & (1 << (bit & 7))):
                return False
        if norm_path and self.allowlist and (norm_path, allowlist_mac16(key, norm_path, canonical)) in self.allowlist:
            return False
        return True

    def matches_data(self, key: bytes, data: bytes | str, rel_path: str | None = None) -> bool:
        if self.is_empty_bitset():
            return False
        norm_path = normalize_rel_path(rel_path) if rel_path else None
        return any(self.contains_canonical(key, t, norm_path) for t in extract_canonical_tokens(data))

    def to_json_bytes(self) -> bytes:
        payload: dict[str, object] = {
            "schema_version": SCHEMA_VERSION, "mac_alg": MAC_ALG_HMAC_SHA256,
            "m_bits": self.m_bits, "k_hashes": self.k_hashes,
            "bits_b64": base64.b64encode(bytes(self.bits)).decode("ascii"),
            "allowlist_macs": [{"path": p, "mac16": m} for p, m in sorted(self.allowlist)],
        }
        if self.key_check_mac is not None:
            payload["key_check_mac"] = self.key_check_mac
        encoded = (json.dumps(payload, indent=2) + "\n").encode("utf-8")
        if len(encoded) > MAX_FIXTURE_BYTES:
            raise ValueError(f"Serialized fixture is {len(encoded)} bytes (limit {MAX_FIXTURE_BYTES})")
        return encoded

    @classmethod
    def from_json_bytes(cls, raw: bytes) -> "KeyedBloomFilter":
        if len(raw) > MAX_FIXTURE_BYTES:
            raise ValueError(f"Privacy bloom fixture exceeds {MAX_FIXTURE_BYTES} byte limit")
        try:
            doc = json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise ValueError("Invalid privacy bloom JSON") from exc
        allowed = {"schema_version", "mac_alg", "m_bits", "k_hashes", "bits_b64", "allowlist_macs", "key_check_mac"}
        if not isinstance(doc, dict) or (set(doc.keys()) - allowed):
            raise ValueError("Invalid or unexpected fields in privacy bloom JSON")
        if doc.get("schema_version") != SCHEMA_VERSION or doc.get("mac_alg") != MAC_ALG_HMAC_SHA256:
            raise ValueError("Unsupported schema_version or mac_alg")
        m_bits, k_hashes = doc.get("m_bits"), doc.get("k_hashes")
        _validate_params(m_bits, k_hashes)
        bits_b64 = doc.get("bits_b64")
        if not isinstance(bits_b64, str):
            raise ValueError("bits_b64 must be a string")
        try:
            bits = bytearray(base64.b64decode(bits_b64.encode("ascii"), validate=True))
        except Exception as exc:
            raise ValueError("Invalid bits_b64") from exc
        if len(bits) != m_bits // 8:
            raise ValueError("Bitset length mismatch")
        allowlist_raw = doc.get("allowlist_macs", [])
        if not isinstance(allowlist_raw, list):
            raise ValueError("allowlist_macs must be a list")
        allowlist: set[tuple[str, str]] = set()
        for entry in allowlist_raw:
            if not isinstance(entry, dict) or set(entry.keys()) != {"path", "mac16"}:
                raise ValueError("Invalid allowlist_macs entry shape")
            p_val, m_val = entry["path"], entry["mac16"]
            if not isinstance(p_val, str) or not isinstance(m_val, str):
                raise ValueError("Invalid allowlist_macs field types")
            norm = normalize_rel_path(p_val)
            if not norm or not _HEX16_RE.fullmatch(m_val):
                raise ValueError("Invalid allowlist_macs path or mac16")
            allowlist.add((norm, m_val))
        kcm = doc.get("key_check_mac")
        if kcm is not None and (not isinstance(kcm, str) or not _HEX64_LOWER_RE.fullmatch(kcm)):
            raise ValueError("Invalid key_check_mac")
        return cls(m_bits=m_bits, k_hashes=k_hashes, bits=bits, allowlist=allowlist, key_check_mac=kcm)

    @classmethod
    def from_file(cls, path: Path) -> "KeyedBloomFilter":
        return cls.from_json_bytes(_read_bounded_bytes(path, MAX_FIXTURE_BYTES, "privacy bloom fixture"))


def load_input_spec(path: Path) -> tuple[list[str], list[tuple[str, str]]]:
    doc = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(doc, dict):
        raise ValueError("Input spec must be a JSON object")
    tokens: list[str] = []
    for field in ("tokens", "bloom_tokens", "literals"):
        values = doc.get(field, ())
        if not isinstance(values, (list, tuple)):
            raise ValueError(f"Field '{field}' must be a list of strings")
        for item in values:
            if not isinstance(item, str):
                raise ValueError(f"Entries in '{field}' must be strings")
            canonical = canonicalize_token(item)
            if canonical is None or canonical not in extract_canonical_tokens(canonical):
                raise ValueError(f"Non-extractable token in '{field}'")
            tokens.append(canonical)
    allowlist: list[tuple[str, str]] = []
    raw_allow = doc.get("allowlist", ())
    if not isinstance(raw_allow, (list, tuple)):
        raise ValueError("Field 'allowlist' must be a list of {path, token} objects")
    for entry in raw_allow:
        if not isinstance(entry, dict) or not isinstance(entry.get("path"), str) or not isinstance(entry.get("token"), str):
            raise ValueError("Allowlist entries require string 'path' and 'token'")
        allowlist.append((entry["path"], entry["token"]))
    return tokens, allowlist


def generate_filter(
    *, key: bytes, tokens: list[str], allowlist: list[tuple[str, str]] = (),
    m_bits: int = DEFAULT_M_BITS, k_hashes: int = DEFAULT_K_HASHES,
) -> KeyedBloomFilter:
    bloom = KeyedBloomFilter.empty(m_bits=m_bits, k_hashes=k_hashes)
    bloom.set_key_check(key)
    for token in tokens:
        bloom.insert_token(key, token)
    for rel_path, token in allowlist:
        bloom.insert_allowlist(key, rel_path, token)
    return bloom


def _write_new_key_file(path: Path, *, force: bool) -> None:
    if path.exists() and not force:
        raise FileExistsError("Key file already exists; pass --force to overwrite")
    path.parent.mkdir(parents=True, exist_ok=True)
    flags = os.O_CREAT | os.O_WRONLY | (os.O_TRUNC if force else os.O_EXCL)
    fd = os.open(str(path), flags, 0o600)
    try:
        os.write(fd, (secrets.token_hex(KEY_BYTES) + "\n").encode("ascii"))
    finally:
        os.close(fd)
    if os.name == "posix":
        os.chmod(path, 0o600)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Generate a <= 4 KiB keyed HMAC-SHA256 Bloom fixture.")
    parser.add_argument("--in", dest="input_path", type=Path, help="Input JSON spec (tokens / literals)")
    parser.add_argument("--token", action="append", default=[], help="Additional private token")
    parser.add_argument("--key", help="Path to 32-byte key file, or inline hex/base64 key")
    parser.add_argument("--out", dest="output_path", type=Path, default=DEFAULT_FIXTURE_REL_PATH)
    parser.add_argument("--m-bits", type=int, default=DEFAULT_M_BITS)
    parser.add_argument("--k-hashes", type=int, default=DEFAULT_K_HASHES)
    parser.add_argument("--empty", action="store_true", help="Emit a valid empty baseline fixture")
    parser.add_argument("--generate-key", type=Path, help="Write a fresh 256-bit hex key and exit")
    parser.add_argument("--force", action="store_true", help="Allow --generate-key to overwrite an existing file")
    args = parser.parse_args(argv)
    if args.generate_key is not None:
        _write_new_key_file(args.generate_key, force=args.force)
        return 0
    if args.empty:
        bloom = KeyedBloomFilter.empty(m_bits=args.m_bits, k_hashes=args.k_hashes)
    else:
        tokens, allowlist = load_input_spec(args.input_path) if args.input_path is not None else ([], [])
        tokens.extend(args.token)
        if args.key:
            p = Path(args.key)
            key = load_key_from_file(p) if p.is_file() else parse_filter_key(args.key)
        else:
            key = load_key_from_env()
            if key is None:
                raise ValueError(f"No key provided; pass --key or set {ENV_PRIVACY_FILTER_KEY}")
        bloom = generate_filter(key=key, tokens=tokens, allowlist=allowlist, m_bits=args.m_bits, k_hashes=args.k_hashes)
    encoded = bloom.to_json_bytes()
    args.output_path.parent.mkdir(parents=True, exist_ok=True)
    args.output_path.write_bytes(encoded)
    return 0


if __name__ == "__main__":
    sys.exit(main())
