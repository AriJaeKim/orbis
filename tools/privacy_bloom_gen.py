"""Keyed-MAC Bloom filter generator and runtime matcher for OSS privacy gating.

Produces a <= 4 KiB (`~2 KiB` bitset) keyed HMAC-SHA256 Bloom filter JSON fixture
containing zero plaintext PII substrings. The 256-bit key lives strictly outside Git
(`ORBIS_PRIVACY_FILTER_KEY` or `~/.fleet-watch/privacy_filter.key`).

Pure Python 3.9+ stdlib; bit-for-bit compatible with `rust/crates/fw-core/src/privacy_bloom.rs`.
"""

from __future__ import annotations

import argparse
import base64
from dataclasses import dataclass
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import secrets
import struct
import sys
import unicodedata

SCHEMA_VERSION = 1
MAC_ALG_HMAC_SHA256 = "hmac-sha256-v1"
DOMAIN_TAG = b"orbis-privacy-bloom-v1\x00"
ALLOWLIST_DOMAIN_TAG = b"orbis-privacy-bloom-allow-v1\x00"

KEY_BYTES = 32
DEFAULT_M_BITS = 16_384
MIN_M_BITS = 1_024
MAX_M_BITS = 65_536
DEFAULT_K_HASHES = 16
MIN_K_HASHES = 1
MAX_K_HASHES = 32
MAX_FIXTURE_BYTES = 4_096
MIN_TOKEN_LEN = 3
MAX_TOKEN_LEN = 128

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
_HEX64_RE = re.compile(r"^[0-9a-fA-F]{64}\Z")


def parse_filter_key(raw: str) -> bytes:
    """Parse a 32-byte key from trimmed 64-char ASCII hex or standard/URL-safe base64."""
    trimmed = raw.strip()
    if _HEX64_RE.fullmatch(trimmed):
        return bytes.fromhex(trimmed)
    for decoder in (base64.b64decode, base64.urlsafe_b64decode):
        try:
            padded = trimmed + "=" * ((4 - len(trimmed) % 4) % 4)
            decoded = decoder(padded.encode("ascii"))
            if len(decoded) == KEY_BYTES:
                return decoded
        except (ValueError, UnicodeEncodeError):
            continue
    raise ValueError("Privacy filter key must decode to 32 bytes (64 hex chars or base64)")


def load_key_from_file(path: Path) -> bytes:
    raw = path.read_text(encoding="utf-8")
    if len(raw) > 512:
        raise ValueError(f"Privacy filter key file too large: {path}")
    return parse_filter_key(raw)


def default_key_path(environ=None) -> Path | None:
    if environ is not None:
        home = environ.get("HOME") or environ.get("USERPROFILE")
    else:
        home = os.environ.get("HOME") or os.environ.get("USERPROFILE")
    if not home:
        return None
    return Path(home) / DEFAULT_KEY_REL_PATH


def load_key_from_env(*, environ=None) -> bytes | None:
    """Resolve optional 32-byte key from env var, key-file env var, or ~/.fleet-watch/."""
    raw = (
        environ.get(ENV_PRIVACY_FILTER_KEY, "")
        if environ is not None
        else os.environ.get(ENV_PRIVACY_FILTER_KEY, "")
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
            raise FileNotFoundError(f"Configured privacy filter key file not found: {target}")
        return load_key_from_file(target)
    default_path = default_key_path(environ)
    if default_path is not None and default_path.is_file():
        return load_key_from_file(default_path)
    return None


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
    if any(b < 0x20 or b == 0x7F or b == 0x20 for b in encoded):
        return None
    return lowered


def _trim_non_alnum(s: str) -> str:
    start = 0
    end = len(s)
    while start < end and not (s[start].isascii() and s[start].isalnum()):
        start += 1
    while end > start and not (s[end - 1].isascii() and s[end - 1].isalnum()):
        end -= 1
    return s[start:end]


def _emit_compound(raw: str, out: set[str]) -> None:
    span = _trim_non_alnum(raw)
    if not span:
        return
    if MIN_TOKEN_LEN <= len(span) <= MAX_TOKEN_LEN:
        out.add(span)
    for seg in _NON_COMPOUND_RE.split(span):
        trimmed = _trim_non_alnum(seg)
        if MIN_TOKEN_LEN <= len(trimmed) <= MAX_TOKEN_LEN:
            out.add(trimmed)
    for word in _NON_ALNUM_RE.split(span):
        if MIN_TOKEN_LEN <= len(word) <= MAX_TOKEN_LEN:
            out.add(word)


def extract_canonical_tokens(data: bytes | str) -> set[str]:
    """Extract deterministic multi-granularity canonical tokens matching fw-core."""
    if isinstance(data, bytes):
        text = data.decode("utf-8", errors="ignore")
    else:
        text = data
    if not text.isascii():
        text = unicodedata.normalize("NFKC", text)
    lowered = text.lower()
    tokens: set[str] = set()
    for match in _SPAN_RE.finditer(lowered):
        span = _trim_non_alnum(match.group(0))
        if not span:
            continue
        if "@" in span:
            parts = span.split("@")
            if len(parts) == 2:
                local = _trim_non_alnum(parts[0])
                domain = _trim_non_alnum(parts[1])
                if local and domain and "." in domain:
                    full = f"{local}@{domain}"
                    if MIN_TOKEN_LEN <= len(full) <= MAX_TOKEN_LEN:
                        tokens.add(full)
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


def allowlist_mac16(key: bytes, norm_path: str, canonical_token: str) -> str:
    msg = ALLOWLIST_DOMAIN_TAG + norm_path.encode("utf-8") + b"\x00" + canonical_token.encode("utf-8")
    return hmac.digest(key, msg, "sha256")[:8].hex()


@dataclass
class KeyedBloomFilter:
    m_bits: int
    k_hashes: int
    bits: bytearray
    allowlist: set[tuple[str, str]]

    @classmethod
    def empty(cls, m_bits: int = DEFAULT_M_BITS, k_hashes: int = DEFAULT_K_HASHES) -> "KeyedBloomFilter":
        _validate_params(m_bits, k_hashes)
        return cls(m_bits=m_bits, k_hashes=k_hashes, bits=bytearray(m_bits // 8), allowlist=set())

    def is_empty_bitset(self) -> bool:
        return not any(self.bits)

    def _bit_positions(self, key: bytes, canonical_token: str) -> list[int]:
        msg = DOMAIN_TAG + canonical_token.encode("utf-8")
        digest = hmac.digest(key, msg, "sha256")
        h1, h2 = struct.unpack_from("<QQ", digest, 0)
        h2 |= 1
        mask = self.m_bits - 1
        return [
            (h1 + i * h2 + (i * (i - 1) // 2)) & mask
            for i in range(self.k_hashes)
        ]

    def insert_token(self, key: bytes, raw_token: str) -> None:
        token = canonicalize_token(raw_token)
        if token is None:
            raise ValueError("Invalid privacy bloom token")
        for bit in self._bit_positions(key, token):
            self.bits[bit >> 3] |= 1 << (bit & 7)

    def insert_allowlist(self, key: bytes, rel_path: str, raw_token: str) -> None:
        norm_path = normalize_rel_path(rel_path)
        token = canonicalize_token(raw_token)
        if not norm_path or token is None:
            raise ValueError("Invalid allowlist path or token")
        self.allowlist.add((norm_path, allowlist_mac16(key, norm_path, token)))

    def contains_canonical(self, key: bytes, canonical: str, norm_path: str | None = None) -> bool:
        if self.is_empty_bitset():
            return False
        for bit in self._bit_positions(key, canonical):
            if (self.bits[bit >> 3] & (1 << (bit & 7))) == 0:
                return False
        if norm_path and self.allowlist:
            if (norm_path, allowlist_mac16(key, norm_path, canonical)) in self.allowlist:
                return False
        return True

    def contains_token(self, key: bytes, raw_token: str, rel_path: str | None = None) -> bool:
        token = canonicalize_token(raw_token)
        if token is None:
            return False
        norm_path = normalize_rel_path(rel_path) if rel_path else None
        return self.contains_canonical(key, token, norm_path)

    def matches_data(self, key: bytes, data: bytes | str, rel_path: str | None = None) -> bool:
        if self.is_empty_bitset():
            return False
        norm_path = normalize_rel_path(rel_path) if rel_path else None
        for token in extract_canonical_tokens(data):
            if self.contains_canonical(key, token, norm_path):
                return True
        return False

    def to_json_bytes(self) -> bytes:
        allowlist_macs = [
            {"path": p, "mac16": m}
            for p, m in sorted(self.allowlist)
        ]
        payload = {
            "schema_version": SCHEMA_VERSION,
            "mac_alg": MAC_ALG_HMAC_SHA256,
            "m_bits": self.m_bits,
            "k_hashes": self.k_hashes,
            "bits_b64": base64.b64encode(bytes(self.bits)).decode("ascii"),
            "allowlist_macs": allowlist_macs,
        }
        encoded = (json.dumps(payload, indent=2) + "\n").encode("utf-8")
        if len(encoded) > MAX_FIXTURE_BYTES:
            raise ValueError(
                f"Serialized privacy bloom fixture is {len(encoded)} bytes (limit {MAX_FIXTURE_BYTES})"
            )
        return encoded

    @classmethod
    def from_json_bytes(cls, raw: bytes) -> "KeyedBloomFilter":
        if len(raw) > MAX_FIXTURE_BYTES:
            raise ValueError(f"Privacy bloom fixture exceeds {MAX_FIXTURE_BYTES} byte limit")
        try:
            doc = json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise ValueError(f"Invalid privacy bloom JSON: {exc}") from exc
        if not isinstance(doc, dict):
            raise ValueError("Privacy bloom JSON root must be an object")
        allowed_keys = {"schema_version", "mac_alg", "m_bits", "k_hashes", "bits_b64", "allowlist_macs"}
        extra = set(doc.keys()) - allowed_keys
        if extra:
            raise ValueError(f"Unexpected fields in privacy bloom JSON: {sorted(extra)}")
        if doc.get("schema_version") != SCHEMA_VERSION:
            raise ValueError(f"Unsupported schema_version: {doc.get('schema_version')!r}")
        if doc.get("mac_alg") != MAC_ALG_HMAC_SHA256:
            raise ValueError(f"Unsupported mac_alg: {doc.get('mac_alg')!r}")
        m_bits = doc.get("m_bits")
        k_hashes = doc.get("k_hashes")
        _validate_params(m_bits, k_hashes)
        bits_b64 = doc.get("bits_b64")
        if not isinstance(bits_b64, str):
            raise ValueError("bits_b64 must be a string")
        try:
            bits = bytearray(base64.b64decode(bits_b64.encode("ascii"), validate=True))
        except Exception as exc:
            raise ValueError(f"Invalid bits_b64: {exc}") from exc
        if len(bits) != m_bits // 8:
            raise ValueError(f"Bitset length {len(bits)} does not match m_bits // 8 ({m_bits // 8})")
        allowlist_raw = doc.get("allowlist_macs", [])
        if not isinstance(allowlist_raw, list):
            raise ValueError("allowlist_macs must be a list")
        allowlist: set[tuple[str, str]] = set()
        for entry in allowlist_raw:
            if not isinstance(entry, dict) or set(entry.keys()) != {"path", "mac16"}:
                raise ValueError("Invalid allowlist_macs entry shape")
            path_val = entry["path"]
            mac_val = entry["mac16"]
            if not isinstance(path_val, str) or not isinstance(mac_val, str):
                raise ValueError("Invalid allowlist_macs field types")
            norm = normalize_rel_path(path_val)
            if not norm or not _HEX16_RE.fullmatch(mac_val):
                raise ValueError("Invalid allowlist_macs path or mac16")
            allowlist.add((norm, mac_val))
        return cls(m_bits=m_bits, k_hashes=k_hashes, bits=bits, allowlist=allowlist)

    @classmethod
    def from_file(cls, path: Path) -> "KeyedBloomFilter":
        data = path.read_bytes()
        return cls.from_json_bytes(data)


def load_input_spec(path: Path) -> tuple[list[str], list[tuple[str, str]]]:
    """Read tokens and optional allowlist pairs from a local gitignored JSON spec."""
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
            if canonical is not None:
                tokens.append(canonical)
    allowlist: list[tuple[str, str]] = []
    raw_allow = doc.get("allowlist", ())
    if not isinstance(raw_allow, (list, tuple)):
        raise ValueError("Field 'allowlist' must be a list of {path, token} objects")
    for entry in raw_allow:
        if not isinstance(entry, dict):
            raise ValueError("Each allowlist entry must be an object")
        p = entry.get("path")
        t = entry.get("token")
        if not isinstance(p, str) or not isinstance(t, str):
            raise ValueError("Allowlist entries require string 'path' and 'token'")
        allowlist.append((p, t))
    return tokens, allowlist


def generate_filter(
    *,
    key: bytes,
    tokens: list[str],
    allowlist: list[tuple[str, str]] = (),
    m_bits: int = DEFAULT_M_BITS,
    k_hashes: int = DEFAULT_K_HASHES,
) -> KeyedBloomFilter:
    bloom = KeyedBloomFilter.empty(m_bits=m_bits, k_hashes=k_hashes)
    for token in tokens:
        bloom.insert_token(key, token)
    for rel_path, token in allowlist:
        bloom.insert_allowlist(key, rel_path, token)
    return bloom


def _resolve_cli_key(key_arg: str | None) -> bytes:
    if key_arg:
        candidate = Path(key_arg)
        if candidate.is_file():
            return load_key_from_file(candidate)
        return parse_filter_key(key_arg)
    key = load_key_from_env()
    if key is None:
        raise ValueError(
            f"No key provided; pass --key, set {ENV_PRIVACY_FILTER_KEY}, or create ~/{DEFAULT_KEY_REL_PATH}"
        )
    return key


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Generate a <= 4 KiB keyed HMAC-SHA256 Bloom filter fixture with zero plaintext PII."
    )
    parser.add_argument("--in", dest="input_path", type=Path, help="Input JSON spec (tokens / literals)")
    parser.add_argument("--token", action="append", default=[], help="Additional private token to insert")
    parser.add_argument("--key", help="Path to 32-byte key file, or inline hex/base64 key")
    parser.add_argument("--out", dest="output_path", type=Path, default=DEFAULT_FIXTURE_REL_PATH)
    parser.add_argument("--m-bits", type=int, default=DEFAULT_M_BITS)
    parser.add_argument("--k-hashes", type=int, default=DEFAULT_K_HASHES)
    parser.add_argument("--empty", action="store_true", help="Emit a valid empty baseline fixture")
    parser.add_argument(
        "--generate-key",
        type=Path,
        help="Write a fresh 256-bit random hex key to this path (outside Git) and exit",
    )
    args = parser.parse_args(argv)

    if args.generate_key is not None:
        args.generate_key.parent.mkdir(parents=True, exist_ok=True)
        key_hex = secrets.token_hex(KEY_BYTES)
        args.generate_key.write_text(key_hex + "\n", encoding="utf-8")
        if os.name == "posix":
            os.chmod(args.generate_key, 0o600)
        return 0

    if args.empty:
        bloom = KeyedBloomFilter.empty(m_bits=args.m_bits, k_hashes=args.k_hashes)
    else:
        tokens: list[str] = []
        allowlist: list[tuple[str, str]] = []
        if args.input_path is not None:
            spec_tokens, spec_allow = load_input_spec(args.input_path)
            tokens.extend(spec_tokens)
            allowlist.extend(spec_allow)
        tokens.extend(args.token)
        key = _resolve_cli_key(args.key)
        bloom = generate_filter(
            key=key,
            tokens=tokens,
            allowlist=allowlist,
            m_bits=args.m_bits,
            k_hashes=args.k_hashes,
        )

    encoded = bloom.to_json_bytes()
    args.output_path.parent.mkdir(parents=True, exist_ok=True)
    args.output_path.write_bytes(encoded)
    return 0


if __name__ == "__main__":
    sys.exit(main())
