"""Offline primitives for signed release manifests and licenses."""
import hashlib
import importlib.util
import json
import math
import os
import re
import sys
from pathlib import PureWindowsPath

MAX_MANIFEST_BYTES = 1 << 20


MAX_JSON_DEPTH = 128


PATCH_JSON = 'patch.json'


HERE = os.path.dirname(os.path.abspath(__file__))
PKG = os.path.dirname(HERE)


class UpdateError(Exception):
    """Something stopped the command; nothing was changed unless the message says otherwise."""


class Fail(UpdateError):
    """An environmental failure: network, missing file, unwritable folder."""


class Refused(UpdateError):
    """An integrity or safety refusal: bad signature, wrong hash, unsafe path, downgrade, per-user file."""


def _load_sibling(name):
    """Import a module from this folder by path (python -I keeps the script folder off sys.path)."""
    mod = sys.modules.get(name)
    if mod is not None and os.path.dirname(os.path.abspath(getattr(mod, '__file__', '') or '/')) == HERE:
        return mod
    path = os.path.join(HERE, name + '.py')
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise ImportError('cannot load ' + path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


ED = _load_sibling('ed25519')


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for chunk in iter(lambda: f.read(1 << 20), b''):
            h.update(chunk)
    return h.hexdigest()


def read_bytes(path, what, limit=None):
    try:
        with open(path, 'rb') as f:
            data = f.read() if limit is None else f.read(limit + 1)
    except OSError as e:
        raise Fail('cannot read %s %s: %s' % (what, path, e.strerror or e))
    if limit is not None and len(data) > limit:
        raise Refused('%s exceeds the size limit: %s' % (what, path))
    return data


def canonical_json(obj):
    """The bytes a manifest signature covers: sorted keys, no spaces, UTF-8."""
    return json.dumps(obj, sort_keys=True, separators=(',', ':'), ensure_ascii=False, allow_nan=False).encode('utf-8')


def finite_float(value):
    number = float(value)
    if not math.isfinite(number):
        raise ValueError('non-finite JSON number')
    return number


def unique_json_fields(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError('duplicate field %r' % key)
        result[key] = value
    return result


def check_json_depth(value, depth=0):
    if isinstance(value, (dict, list)):
        if depth >= MAX_JSON_DEPTH:
            raise ValueError('JSON nesting exceeds the limit')
        for child in value.values() if isinstance(value, dict) else value:
            check_json_depth(child, depth + 1)


def decode_json(text):
    """Strict JSON from text or UTF-8 bytes (optional BOM): unique keys, finite numbers, bounded nesting.
    ValueError otherwise, a too-deep document included."""
    if isinstance(text, (bytes, bytearray)):
        text = bytes(text).decode('utf-8')
    try:
        value = json.loads(text.removeprefix('﻿'), object_pairs_hook=unique_json_fields,
                           parse_float=finite_float, parse_constant=finite_float)
        check_json_depth(value)
    except RecursionError as exc:
        raise ValueError('JSON nesting exceeds the limit') from exc
    return value


_SEMVER = re.compile(r'^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$')


def version_key(s):
    """A sortable key for 'X.Y.Z' or 'X.Y.Z-pre.1' (semver 2.0 ordering); ValueError otherwise."""
    m = _SEMVER.match(str(s).strip()) if isinstance(s, str) else None
    if not m:
        raise ValueError('not a version (X.Y.Z): %r' % (s,))
    nums = tuple(int(m.group(i)) for i in (1, 2, 3))
    pre = m.group(4)
    if pre is None:
        return (nums, 1, ())
    ids = tuple((0, int(x)) if x.isdigit() else (1, x) for x in pre.split('.'))
    return (nums, 0, ids)


def cmp_version(a, b):
    ka, kb = version_key(a), version_key(b)
    return (ka > kb) - (ka < kb)


def load_public_key(path):
    """The 32-byte public key from update_key.pub (one hex line; '#' comment lines allowed)."""
    text = read_bytes(path, 'public key').decode('utf-8', 'replace')
    lines = [l.strip() for l in text.splitlines() if l.strip() and not l.strip().startswith('#')]
    if len(lines) != 1:
        raise Refused('%s must hold exactly one hex line (the public key)' % path)
    try:
        return ED.from_hex(lines[0], ED.PUBLIC_KEY_LEN)
    except ValueError as e:
        raise Refused('%s is not a %d-byte hex key: %s' % (path, ED.PUBLIC_KEY_LEN, e))


def parse_manifest(data):
    if len(data) > MAX_MANIFEST_BYTES:
        raise Refused('manifest exceeds the size limit')
    try:
        m = decode_json(data.decode('utf-8'))
    except (ValueError, RecursionError) as e:
        raise Refused('manifest is not valid JSON: %s' % e)
    if not isinstance(m, dict):
        raise Refused('manifest is not a JSON object')
    return m


def manifest_signing_bytes(m):
    return canonical_json({k: v for k, v in m.items() if k != 'signature'})


def _check_entry(e, what):
    if not isinstance(e, dict):
        raise Refused('manifest %s is not an object' % what)
    f = e.get('file')
    if not isinstance(f, str) or not f or '/' in f or '\\' in f or f in ('.', '..') or not f.lower().endswith('.zip'):
        raise Refused('manifest %s.file is not a plain zip file name: %r' % (what, f))
    if not isinstance(e.get('sha256'), str) or not re.fullmatch(r'[0-9a-f]{64}', e['sha256']):
        raise Refused('manifest %s.sha256 is not a 64-hex sha256' % what)
    if not isinstance(e.get('size'), int) or isinstance(e.get('size'), bool) or e['size'] < 0:
        raise Refused('manifest %s.size is not a byte count' % what)


def check_manifest_shape(m):
    if type(m.get('schema')) is not int or m['schema'] != 1:
        raise Refused('unsupported manifest schema %r (this version understands schema 1)' % (m.get('schema'),))
    for key in ('latest', 'min_supported'):
        try:
            version_key(m.get(key))
        except ValueError:
            raise Refused('manifest %s is not a version: %r' % (key, m.get(key)))
    _check_entry(m.get('full'), 'full')
    patches = m.get('patches', [])
    if not isinstance(patches, list):
        raise Refused('manifest patches is not a list')
    for i, p in enumerate(patches):
        _check_entry(p, 'patches[%d]' % i)
        for key in ('from', 'to'):
            try:
                version_key(p.get(key))
            except ValueError:
                raise Refused('manifest patches[%d].%s is not a version: %r' % (i, key, p.get(key)))
    for key in ('notes', 'published'):
        if not isinstance(m.get(key, ''), str):
            raise Refused('manifest %s is not a string' % key)


def verify_manifest(m, pub):
    """Raise Refused unless m carries a valid signature by pub over everything else in it, and is well formed."""
    sig_hex = m.get('signature')
    if not isinstance(sig_hex, str):
        raise Refused('manifest has no signature')
    try:
        sig = ED.from_hex(sig_hex, ED.SIGNATURE_LEN)
    except ValueError:
        raise Refused('manifest signature is not %d bytes of hex' % ED.SIGNATURE_LEN)
    try:
        signed = manifest_signing_bytes(m)
    except (ValueError, RecursionError) as e:
        raise Refused('manifest cannot be encoded for signature verification: %s' % e) from e
    if not ED.verify(pub, signed, sig):
        raise Refused('manifest signature does not verify with the package key: the manifest was altered, '
                      'corrupted in transit, or signed with a different key. Do not install from it.')
    check_manifest_shape(m)


def safe_rel(name):
    """The package-relative path a zip entry may be written to. Refused for anything that could leave PKG."""
    if not isinstance(name, str) or not name:
        raise Refused('empty zip entry name')
    if '\\' in name or any(ord(c) < 32 or 0xD800 <= ord(c) <= 0xDFFF for c in name) or '\x7f' in name:
        raise Refused('zip entry with a backslash or control character: %r' % name)
    if name.startswith('/') or re.match(r'^[A-Za-z]:', name) or ':' in name:
        raise Refused('zip entry with an absolute path, drive letter or colon: %r' % name)
    parts = name.split('/')
    if any(p in ('', '.', '..') for p in parts):
        raise Refused('zip entry with "..", "." or an empty path component: %r' % name)
    if os.name == 'nt' and any(windows_alias(p) for p in parts):
        raise Refused('Windows path alias or invalid component: %r' % name)
    root = os.path.normcase(os.path.realpath(PKG))
    dest = os.path.normcase(os.path.realpath(os.path.join(PKG, *parts)))
    if dest != root and not dest.startswith(root.rstrip(os.sep) + os.sep):
        raise Refused('zip entry resolves outside the package folder: %r' % name)
    return name


def windows_alias(part):
    is_reserved = getattr(os.path, 'isreserved', None)
    if is_reserved is not None:
        return is_reserved(part)
    return part.endswith((' ', '.')) or PureWindowsPath(part).is_reserved() or any(c in '<>"|?*' for c in part)


def verify_release_file(path, entry):
    size = os.path.getsize(path)
    if size != entry['size']:
        raise Refused('%s is %d bytes, the signed manifest says %d' % (os.path.basename(path), size, entry['size']))
    h = sha256_file(path)
    if h != entry['sha256']:
        raise Refused('sha256 of %s does not match the signed manifest (%s != %s): the file was altered or corrupted'
                      % (os.path.basename(path), h, entry['sha256']))
