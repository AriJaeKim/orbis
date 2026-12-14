"""Signing seed reads, offline license validation and atomic output."""
from datetime import datetime, timezone
import os
import tempfile
from .release_profiles import (ED, Stop)


LICENSE_SCHEMA_VERSION = 1
MAX_LICENSE_BYTES = 16 * 1024


def read_seed(path):
    try:
        with open(path, encoding='utf-8') as f:
            lines = [l.strip() for l in f if l.strip() and not l.strip().startswith('#')]
    except OSError as e:
        raise Stop('cannot read the key file %s: %s' % (path, e))
    if len(lines) != 1:
        raise Stop('%s must hold exactly one hex line (the private seed)' % path)
    try:
        return ED.from_hex(lines[0], ED.SEED_LEN)
    except ValueError as e:
        raise Stop('%s is not a %d-byte hex seed: %s' % (path, ED.SEED_LEN, e))


def _parse_utc_timestamp(value, label='--expiry', *, allow_strip=True):
    if not isinstance(value, str) or not value.strip():
        raise Stop('%s must be a non-empty ISO 8601 timestamp with a UTC offset' % label)
    raw = value.strip() if allow_strip else value
    if not allow_strip and raw != value.strip():
        raise Stop('%s must not contain leading or trailing whitespace' % label)
    iso = raw[:-1] + '+00:00' if raw.endswith('Z') else raw
    try:
        dt = datetime.fromisoformat(iso)
    except ValueError as e:
        raise Stop('%s is not a valid ISO 8601 timestamp: %s' % (label, e))
    if dt.utcoffset() is None:
        raise Stop('%s must include a UTC offset (for example 2027-12-31T23:59:59Z)' % label)
    return dt.astimezone(timezone.utc), raw


def _valid_license_pubkey(key):
    identity = b'\x01' + bytes(ED.PUBLIC_KEY_LEN - 1)
    point = ED._decompress(key)
    return (point is not None and key != identity
            and ED._compress(ED._scalar_mult(ED._Q, point)) == identity)


def _write_license_file(out, raw_bytes, force=False):
    out = os.path.abspath(out)
    if os.path.islink(out):
        raise Stop('refusing to write through symlink %s' % out)
    if os.path.lexists(out) and not force:
        raise Stop('refusing to overwrite %s (pass --force to replace)' % out)
    folder = os.path.dirname(out)
    if folder and not os.path.isdir(folder):
        os.makedirs(folder)
    if not force:
        fd = os.open(out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
        with os.fdopen(fd, 'wb') as f:
            f.write(raw_bytes)
        return out
    fd, tmp = tempfile.mkstemp(prefix='.license-', dir=folder or '.')
    try:
        with os.fdopen(fd, 'wb') as f:
            f.write(raw_bytes)
        if os.name != 'nt':
            os.chmod(tmp, 0o644)
        os.replace(tmp, out)
    except Exception:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise
    return out
