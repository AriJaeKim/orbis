"""Offline primitives for signed release manifests and licenses."""
from contextlib import ExitStack
import hashlib
import importlib.util
import json
import math
import os
import re
import sys
import stat
import subprocess
import tarfile
import tempfile
from pathlib import Path, PureWindowsPath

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


_SEMVER = re.compile(r'(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?', re.ASCII)


def version_number(part):
    # The native updater represents both core and numeric prerelease fields as u64.
    value = int(part)
    if (len(part) > 1 and part.startswith('0')) or value >= 1 << 64:
        raise ValueError('not a version: invalid numeric identifier %r' % part)
    return value


def version_key(s):
    """A sortable key for 'X.Y.Z' or 'X.Y.Z-pre.1' (semver 2.0 ordering); ValueError otherwise."""
    m = _SEMVER.fullmatch(s) if isinstance(s, str) else None
    if not m:
        raise ValueError('not a version (X.Y.Z): %r' % (s,))
    nums = tuple(version_number(m.group(i)) for i in (1, 2, 3))
    pre = m.group(4)
    if pre is None:
        return (nums, 1, ())
    ids = tuple((0, version_number(x)) if x.isdigit() else (1, x) for x in pre.split('.'))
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


# Golden artifact identity is read as data. Never execute a staged image.
GOLDEN_BINS = ('fw-daemon', 'fw-golden', 'fw-golden-worker')
GOLDEN_FILE = 'golden-artifacts.json'
BUILD_RECORD = 'golden-build.json'
FRAME_START = b'ORBIS_GOLDEN_V1_BEGIN'
FRAME_END = b'ORBIS_GOLDEN_V1_END'
MAX_IMAGE_BYTES = 512 << 20
MAX_FRAME_BYTES = 1024
MAX_SIDECAR_BYTES = 128 << 10


def golden_identity(raw):
    try:
        doc = decode_json(raw)
        if (isinstance(doc, dict) and len(raw) <= MAX_FRAME_BYTES
                and set(doc) == {'clean', 'commit_sha', 'protocol', 'target'}
                and doc['clean'] is True and type(doc['protocol']) is int and doc['protocol'] == 1
                and re.fullmatch('[0-9a-f]{40}', doc['commit_sha'])
                and re.fullmatch('[a-z0-9_]+(-[a-z0-9_.]+){2,}', doc['target'])
                and canonical_json(doc) == raw):
            return doc
    except (ValueError, TypeError):
        pass
    raise Refused('invalid golden build identity')


def golden_fields(files, profile, identity):
    if profile not in ('headless', 'barebones', 'essential', 'full'):
        raise Refused('invalid golden profile')
    doc = golden_identity(identity)
    suffix = '.exe' if '-windows-' in doc['target'] else ''
    artifacts = {}
    for name in GOLDEN_BINS:
        file = name + suffix
        data = files.get(file)
        if (not data or len(data) > MAX_IMAGE_BYTES or (name if suffix else name + '.exe') in files
                or data.count(FRAME_START) != 1 or data.count(FRAME_END) != 1
                or FRAME_START + identity + FRAME_END not in data):
            raise Refused('missing, duplicate or mismatched build frame in ' + name)
        artifacts[name] = dict(file=file, bytes=len(data), sha256=sha256_bytes(data))
    return dict(doc, version=1, kind='orbis-golden', profile=profile, artifacts=artifacts)


def verify_golden(files, profile, pub):
    try:
        raw = files[GOLDEN_FILE]
        if len(raw) > MAX_SIDECAR_BYTES:
            raise Refused('oversized golden sidecar')
        signed = decode_json(raw)
        identity = canonical_json({k: signed[k] for k in ('clean', 'commit_sha', 'protocol', 'target')})
        expected = golden_fields(files, profile, identity)
        sig = ED.from_hex(signed['signature'], ED.SIGNATURE_LEN)
        if (canonical_json(dict(expected, signature=ED.to_hex(sig))) == raw
                and ED.verify(pub, canonical_json(expected), sig)):
            return
    except (ValueError, TypeError, KeyError, AttributeError):
        pass
    raise Refused('invalid golden sidecar')


def regular(path, directory=False):
    try:
        info = path.lstat()
    except OSError as exc:
        raise Refused('missing golden input ' + path.name) from exc
    expected = stat.S_ISDIR if directory else stat.S_ISREG
    if not expected(info.st_mode) or getattr(info, 'st_file_attributes', 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise Refused('invalid or linked golden input ' + path.name)
    return path


def sign_golden(root, profile, seed, pub, expected_commit):
    root = regular(Path(root), directory=True)
    identity = read_bytes(regular(root / BUILD_RECORD), BUILD_RECORD, MAX_FRAME_BYTES)
    doc = golden_identity(identity)
    if doc['target'] not in NATIVE_TARGETS:
        raise Refused('unsupported golden target ' + doc['target'])
    if (not isinstance(expected_commit, str) or not re.fullmatch('[0-9a-f]{40}', expected_commit)
            or doc['commit_sha'] != expected_commit):
        raise Refused('golden build commit does not match expected commit')
    files = {n: read_bytes(regular(root / n), n, MAX_IMAGE_BYTES)
             for b in GOLDEN_BINS for n in (b, b + '.exe') if os.path.lexists(root / n)}
    return sign_images(files, profile, seed, pub, identity)


def sign_images(files, profile, seed, pub, identity):
    doc = golden_fields(files, profile, identity)
    doc['signature'] = ED.to_hex(ED.sign(seed, canonical_json(doc)))
    files[GOLDEN_FILE] = canonical_json(doc)
    verify_golden(files, profile, pub)
    return files[GOLDEN_FILE]


NATIVE_TARGETS = {
    'x86_64-unknown-linux-gnu': 'linux-x86_64',
    'x86_64-pc-windows-msvc': 'windows-x86_64',
    'aarch64-apple-darwin': 'macos-arm64',
    'x86_64-apple-darwin': 'macos-x86_64',
}
NOTICE_FILES = ('LICENSE', 'NOTICE', 'docs/licenses/Apache-2.0-security-guidance.txt')


def _regular_rel(base, rel):
    cur = base
    for part in Path(rel).parts[:-1]:
        cur = regular(cur / part, directory=True)
    return regular(base / rel)


def clean_export(targets=None):
    """Create a fresh build tree, or recheck it against git before signing."""
    sha = os.environ['GITHUB_SHA']
    status = subprocess.check_output(['git', 'status', '--porcelain', '-z', '--untracked-files=all'])
    allowed = (b'?? staging/', b'?? release-out/') if targets is None else ()
    if (not re.fullmatch('[0-9a-f]{40}', sha)
            or subprocess.check_output(['git', 'rev-parse', 'HEAD']).decode().strip() != sha
            or any(line and not line.startswith(allowed) for line in status.split(b'\0'))):
        raise Refused('release requires a clean pinned checkout')
    export = Path(os.environ['RUNNER_TEMP']) / 'orbis-native'
    output = export.with_name('orbis-native-target')
    with tempfile.TemporaryFile() as archive:
        subprocess.run(['git', 'archive', '--format=tar', sha], stdout=archive, check=True)
        archive.seek(0)
        with tarfile.open(fileobj=archive) as bundle:
            if targets is not None:
                if not targets or not set(targets) <= NATIVE_TARGETS.keys():
                    raise Refused('invalid native build targets')
                export.mkdir(mode=0o700)
                bundle.extractall(export, filter='data')
                output.mkdir(mode=0o700)
                for target in targets:
                    (output / target).mkdir()
                    (output / target / BUILD_RECORD).write_bytes(canonical_json(
                        dict(clean=True, commit_sha=sha, target=target, protocol=1)))
                return
            regular(export, directory=True)
            expected = set()
            for member in bundle:
                path = regular(export / member.name, directory=member.isdir())
                expected.add(path)
                if not member.isdir() and (not member.isfile() or
                        read_bytes(path, member.name, member.size) != bundle.extractfile(member).read()):
                    raise Refused('modified native build source')
            if set(export.rglob('*')) != expected:
                raise Refused('unexpected native build source')
    return regular(output, directory=True)


def native_archive(root, output, seed):
    """Sign staged final bytes only, then independently read back the archive."""
    import zipfile
    regular(root, directory=True)
    raw = read_bytes(regular(root / BUILD_RECORD), BUILD_RECORD, MAX_FRAME_BYTES)
    doc = golden_identity(raw)
    target = doc['target']
    if (doc['commit_sha'] != os.environ['GITHUB_SHA'] or target not in NATIVE_TARGETS
            or root.name != f"fleet-watch-{os.environ['RELEASE_TAG']}-{NATIVE_TARGETS[target]}"):
        raise Refused('native build identity does not match pinned release')
    build = regular(output / target, directory=True)
    if read_bytes(regular(build / BUILD_RECORD), BUILD_RECORD, MAX_FRAME_BYTES) != raw:
        raise Refused('native build record differs from clean export')
    binaries, suffix = regular(build / 'release', directory=True), ('.exe' if '-windows-' in target else '')
    names = [b + suffix for b in (*GOLDEN_BINS, 'fleet-watch', 'fw-hook-shim', 'fw-mcp')]
    files, other_hashes = {}, {}
    for name in names:
        staged = read_bytes(regular(root / name), name, MAX_IMAGE_BYTES)
        if not staged or staged != read_bytes(regular(binaries / name), name, MAX_IMAGE_BYTES):
            raise Refused('staged binary differs from build output')
        if name.removesuffix('.exe') in GOLDEN_BINS:
            files[name] = staged
        else:
            other_hashes[name] = sha256_bytes(staged)
    export = output.with_name('orbis-native')
    for name in NOTICE_FILES:
        expected = read_bytes(_regular_rel(export, name), name, MAX_IMAGE_BYTES)
        if read_bytes(_regular_rel(root, name), name, MAX_IMAGE_BYTES) != expected:
            raise Refused('staged notice differs from clean export: ' + name)
        other_hashes[name] = sha256_bytes(expected)
    pub = load_public_key(os.path.join(PKG, 'rust', 'assets', 'update_key.pub'))
    sidecar = sign_images(files, 'full', seed, pub, raw)
    del files, staged
    names.extend([GOLDEN_FILE, *NOTICE_FILES])
    dest = Path('release-out') / (root.name + ('.zip' if suffix else '.tar.gz'))
    dest.parent.mkdir(exist_ok=True)
    regular(dest.parent, directory=True)
    with ExitStack() as rollback:
        with tempfile.TemporaryDirectory(dir=dest.parent) as work, tempfile.TemporaryDirectory(dir=root) as metadata:
            archive, checksum = Path(work) / dest.name, Path(work) / (dest.name + '.sha256')
            signed = Path(metadata) / GOLDEN_FILE
            signed.write_bytes(sidecar)
            sources = {n: signed if n == GOLDEN_FILE else root / n for n in names}
            if suffix:
                with zipfile.ZipFile(archive, 'x', zipfile.ZIP_DEFLATED) as z:
                    [z.write(s, root.name + '/' + n) for n, s in sources.items()]
                with zipfile.ZipFile(archive) as z:
                    files = {n: z.read(root.name + '/' + n) for n in names}
            else:
                with tarfile.open(archive, 'x:gz') as tar:
                    [tar.add(s, root.name + '/' + n, recursive=False) for n, s in sources.items()]
                with tarfile.open(archive) as tar:
                    files = {n: tar.extractfile(root.name + '/' + n).read() for n in names}
            verify_golden(files, 'full', pub)
            if (bad := next((n for n, d in other_hashes.items() if sha256_bytes(files[n]) != d), None)):
                raise Refused(('archived notice differs from source: ' if bad in NOTICE_FILES else 'archived executable differs from build output: ') + bad)
            checksum.write_text(sha256_file(archive) + '  ' + dest.name + '\n', encoding='ascii')
            # Publish only complete files. Never overwrite a concurrent winner.
            promote, outputs = (os.rename if os.name == 'nt' else os.link), (root / GOLDEN_FILE, dest.with_name(checksum.name), dest)
            for source, final in zip((signed, checksum, archive), outputs):
                promote(source, final)
                rollback.callback(final.unlink)
        rollback.pop_all()
        return outputs


def sign_native():
    try:
        key = ED.from_hex(os.environ.pop('ORBIS_GOLDEN_RELEASE_SEED', ''), ED.SEED_LEN)
    except ValueError:
        raise SystemExit('missing or invalid release signing key') from None
    stages = list(regular(Path('staging'), directory=True).glob('fleet-watch-*'))
    if not stages:
        raise Refused('missing native staging directory')
    output = clean_export()
    with ExitStack() as rollback:
        [rollback.callback(p.unlink) for d in stages for p in native_archive(d, output, key)]
        rollback.pop_all()


if __name__ == '__main__':
    cmd = sys.argv[1:]
    clean_export(cmd[1:]) if cmd[:1] == ['export'] else sign_native() if cmd == ['sign-native'] else sys.exit('expected export TARGET... or sign-native')
