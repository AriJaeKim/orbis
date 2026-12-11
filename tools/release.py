"""Sign a platform-specific native binary bundle, verify a release, or issue an offline license.

The GitHub release workflow builds platform packages. The optional build command accepts
a directory of already built binaries for one platform and writes a signed manifest and
archive. Supply a separate output directory per platform and keep the signing seed outside
the repository. Run with --help for the available commands.
"""
import argparse
from datetime import datetime, timezone
import importlib.util
import json
import os
import stat
import sys
import tempfile
import time
import zipfile

PKG = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PUBKEY_FILE = os.path.join(PKG, 'rust', 'assets', 'update_key.pub')
LICENSE_PUBKEY_FILE = os.path.join(PKG, 'rust', 'assets', 'license_key.pub')
LICENSE_SCHEMA_VERSION = 1
MAX_LICENSE_BYTES = 16 * 1024
DEFAULT_OUT = os.path.join(PKG, 'releases')
MANIFEST = 'manifest.json'
RELEASE_DOCS = ('LICENSE', 'NOTICE', 'README.md', 'AGENTS.md', 'CONTRIBUTING.md',
                'CODE_OF_CONDUCT.md', 'SECURITY.md', 'CHANGELOG.md')


def _load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        sys.exit('release.py: cannot load ' + path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


UU = _load('release_manifest', os.path.join(os.path.dirname(__file__), 'release_manifest.py'))
ED = UU.ED
TOP = 'fleet-watch'
BINARIES = ('fleet-watch', 'fw-daemon', 'fw-hook-shim', 'fw-mcp')
PROFILE_ORDER = ('headless', 'barebones', 'essential', 'full')
DEFAULT_PROFILE = 'full'

RELEASE_PROFILES = {
    'headless': {
        'id': 'headless',
        'label': 'Headless Server',
        'binaries': ('fleet-watch', 'fw-daemon', 'fw-mcp'),
        'components': (
            'fw-daemon (8.27 MB)',
            'fleet-watch CLI (2.49 MB)',
            'fw-mcp (3.45 MB)',
        ),
        'addons': (
            'headless service unit (systemd / Task Scheduler / launchd)',
        ),
        'footprint': {
            'platform': 'windows-x64',
            'version': '0.1.0',
            'uncompressed_mb': 14.2,
            'exact_core_mb': 14.21,
            'zip_mb': 5.5,
            'addons_total_mb': 0.0,
            'total_with_addons_mb': 14.2,
            'uncompressed': '14.2 MB core archive binaries (8.27 + 2.49 + 3.45 = 14.21 MB; ~5.5 MB zip); no separate add-ons',
            'live_ram': '~38-45 MB live RSS RAM',
            'recommended_min_ram': '128 MB',
            'binary_sizes_mb': {
                'fw-daemon': 8.27,
                'fleet-watch': 2.49,
                'fw-mcp': 3.45,
            },
            'addons_mb': {},
            'notes': '',
        },
    },
    'barebones': {
        'id': 'barebones',
        'label': 'Barebones',
        'binaries': ('fleet-watch', 'fw-daemon', 'fw-hook-shim', 'fw-mcp'),
        'components': (
            'fw-daemon (8.27 MB)',
            'fleet-watch CLI (2.49 MB)',
            'fw-mcp (3.45 MB)',
            'fw-hook-shim (2.37 MB)',
        ),
        'addons': (
            'Main Console Web UI (3.34 MB)',
            'pacing/burn gates',
            'Auto router & fallback chain',
        ),
        'footprint': {
            'platform': 'windows-x64',
            'version': '0.1.0',
            'uncompressed_mb': 16.6,
            'exact_core_mb': 16.58,
            'zip_mb': 6.4,
            'addons_total_mb': 3.34,
            'total_with_addons_mb': 19.9,
            'uncompressed': '16.6 MB core archive binaries (14.21 + 2.37 = 16.58 MB; ~6.4 MB zip); + 3.34 MB Web UI add-on (19.9 MB total)',
            'live_ram': '~40-60 MB daemon RSS RAM',
            'recommended_min_ram': '256 MB',
            'binary_sizes_mb': {
                'fw-daemon': 8.27,
                'fleet-watch': 2.49,
                'fw-mcp': 3.45,
                'fw-hook-shim': 2.37,
            },
            'addons_mb': {
                'web-ui': 3.34,
            },
            'notes': '',
        },
    },
    'essential': {
        'id': 'essential',
        'label': 'Pared Down (Essential)',
        'binaries': ('fleet-watch', 'fw-daemon', 'fw-hook-shim', 'fw-mcp'),
        'components': (
            'fw-daemon (8.27 MB)',
            'fleet-watch CLI (2.49 MB)',
            'fw-mcp (3.45 MB)',
            'fw-hook-shim (2.37 MB)',
        ),
        'addons': (
            'Main Console Web UI (3.34 MB)',
            'Android APK (0.12 MB)',
            'safety/guard hooks',
            'local SQLite repo RAG index',
            'Coach Loop',
            'starter 24/7 autopilot loops',
            'starter skills',
        ),
        'footprint': {
            'platform': 'windows-x64',
            'version': '0.1.0',
            'uncompressed_mb': 16.6,
            'exact_core_mb': 16.58,
            'zip_mb': 6.4,
            'addons_total_mb': 3.46,
            'total_with_addons_mb': 20.0,
            'uncompressed': '16.6 MB core archive binaries (16.58 MB; ~6.4 MB zip); + 3.46 MB add-ons (Web UI 3.34 MB + Android APK 0.12 MB = 20.0 MB total) plus local SQLite repo RAG index',
            'live_ram': '~45-80 MB daemon RSS RAM',
            'recommended_min_ram': '256-512 MB',
            'binary_sizes_mb': {
                'fw-daemon': 8.27,
                'fleet-watch': 2.49,
                'fw-mcp': 3.45,
                'fw-hook-shim': 2.37,
            },
            'addons_mb': {
                'web-ui': 3.34,
                'android-apk': 0.12,
            },
            'notes': 'plus local SQLite repo RAG index',
        },
    },
    'full': {
        'id': 'full',
        'label': 'Full',
        'binaries': ('fleet-watch', 'fw-daemon', 'fw-hook-shim', 'fw-mcp'),
        'components': (
            'fw-daemon (8.27 MB)',
            'fleet-watch CLI (2.49 MB)',
            'fw-mcp (3.45 MB)',
            'fw-hook-shim (2.37 MB)',
        ),
        'addons': (
            'Main Console Web UI (3.34 MB)',
            'Android APK (0.12 MB)',
            'Desktop Tauri app (3.45 MB)',
            'Orbis topology',
            '2D customizable grid',
            'Theme Studio',
            'local SQLite repo RAG index',
            'all 24/7 improvement loops',
            'sanitized config/layout/routing/swipe presets (zero secrets or personal paths)',
        ),
        'footprint': {
            'platform': 'windows-x64',
            'version': '0.1.0',
            'uncompressed_mb': 16.6,
            'exact_core_mb': 16.58,
            'zip_mb': 6.4,
            'addons_total_mb': 6.91,
            'total_with_addons_mb': 23.5,
            'uncompressed': '16.6 MB core archive binaries (16.58 MB; ~6.4 MB zip); + 6.91 MB add-ons (Web UI 3.34 MB + Android APK 0.12 MB + Desktop Tauri app 3.45 MB = 23.5 MB total) plus local SQLite repo RAG index',
            'live_ram': '~45-80 MB daemon RSS + ~120-220 MB while Desktop WebView2 window is open',
            'recommended_min_ram': '512 MB',
            'binary_sizes_mb': {
                'fw-daemon': 8.27,
                'fleet-watch': 2.49,
                'fw-mcp': 3.45,
                'fw-hook-shim': 2.37,
            },
            'addons_mb': {
                'web-ui': 3.34,
                'android-apk': 0.12,
                'desktop-tauri': 3.45,
            },
            'notes': 'optional local LLMs like Bonsai/Qwen separate',
        },
    },
}


class Stop(Exception):
    pass


def get_profile(profile=DEFAULT_PROFILE):
    """Return a JSON-serializable manifest copy for one named release profile."""
    spec = RELEASE_PROFILES.get(profile)
    if spec is None:
        raise Stop('unknown release profile %r (expected one of %s)' % (profile, ', '.join(PROFILE_ORDER)))
    fp = dict(spec['footprint'])
    fp['binary_sizes_mb'] = dict(fp['binary_sizes_mb'])
    fp['addons_mb'] = dict(fp['addons_mb'])
    return {
        'id': spec['id'],
        'label': spec['label'],
        'binaries': list(spec['binaries']),
        'components': list(spec['components']),
        'addons': list(spec['addons']),
        'footprint': fp,
    }


def profiles_manifest():
    """Return the complete manifest describing all four release profiles."""
    return {
        'schema': 1,
        'default': DEFAULT_PROFILE,
        'profiles': {name: get_profile(name) for name in PROFILE_ORDER},
    }


def manifest_filename(profile=DEFAULT_PROFILE):
    get_profile(profile)
    if profile == DEFAULT_PROFILE:
        return MANIFEST
    return f'manifest-{profile}.json'


def archive_filename(version, profile=DEFAULT_PROFILE):
    get_profile(profile)
    if profile == DEFAULT_PROFILE:
        return f'{TOP}-{version}.zip'
    return f'{TOP}-{profile}-{version}.zip'


def patch_filename(prev_version, version, profile=DEFAULT_PROFILE):
    get_profile(profile)
    if profile == DEFAULT_PROFILE:
        return f'patch-{prev_version}-to-{version}.zip'
    return f'patch-{profile}-{prev_version}-to-{version}.zip'


def _patch_matches_profile(filename, profile):
    if profile == DEFAULT_PROFILE:
        other_prefixes = tuple(f'patch-{name}-' for name in PROFILE_ORDER if name != DEFAULT_PROFILE)
        return filename.startswith('patch-') and not filename.startswith(other_prefixes)
    return filename.startswith(f'patch-{profile}-')


def inside_pkg(path):
    root = os.path.normcase(os.path.realpath(PKG))
    p = os.path.normcase(os.path.realpath(path))
    return p == root or p.startswith(root.rstrip(os.sep) + os.sep)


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


def write_text(path, text):
    with open(path, 'w', encoding='utf-8', newline='\n') as f:
        f.write(text)


def utc_now():
    return time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())


# ----- keygen ---------------------------------------------------------------------------------------------------

def _write_seed_file(out, seed):
    out = os.path.abspath(out)
    if os.path.lexists(out):
        raise Stop('refusing to overwrite %s' % out)
    if inside_pkg(out):
        raise Stop('the private key must not live inside the package (%s); pick a path outside it' % PKG)
    folder = os.path.dirname(out)
    if folder and not os.path.isdir(folder):
        os.makedirs(folder)
    fd = os.open(out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, 'w', encoding='utf-8', newline='\n') as f:
        f.write(ED.to_hex(seed) + '\n')
    if os.name != 'nt':
        os.chmod(out, stat.S_IRUSR | stat.S_IWUSR)
    return out


def _write_pubkey_file(pubkey_path, pub, replace_pub):
    new = ED.to_hex(pub) + '\n'
    if os.path.isfile(pubkey_path):
        with open(pubkey_path, encoding='utf-8') as f:
            old = f.read()
        if old != new and not replace_pub:
            raise Stop('%s already holds a different key; add --replace-pub to replace it (every installed '
                       'copy then needs a fresh install, because it will not trust the new key)' % pubkey_path)
    write_text(pubkey_path, new)
    return pubkey_path


def cmd_keygen(a):
    seed = ED.generate_seed()
    pub = ED.public_key(seed)
    out = _write_seed_file(a.out, seed)
    print('private seed written to %s (keep it out of the package and out of git; back it up)' % out)
    print('public key: ' + ED.to_hex(pub))
    if a.write_pub:
        _write_pubkey_file(PUBKEY_FILE, pub, a.replace_pub)
        print('public key stored in ' + PUBKEY_FILE)
    else:
        print('store it with: python -I tools/release.py keygen ... --write-pub, or paste it into ' + PUBKEY_FILE)
    return 0


# ----- build ----------------------------------------------------------------------------------------------------

def build_full_zip(stage, version, root, profile=DEFAULT_PROFILE):
    """Archive the native executables for the selected profile, public verification keys and OSS notices."""
    spec = get_profile(profile)
    dest = os.path.join(stage, archive_filename(version, profile))
    suffix = '.exe' if os.path.isfile(os.path.join(root, 'fleet-watch.exe')) else ''
    with zipfile.ZipFile(dest, 'w', zipfile.ZIP_DEFLATED) as archive:
        archive.writestr(zipfile.ZipInfo(TOP + '/VERSION'), version + '\n')
        files = [(name, os.path.join(PKG, name), 0o644) for name in RELEASE_DOCS]
        files.append(('update_key.pub', PUBKEY_FILE, 0o644))
        if os.path.lexists(LICENSE_PUBKEY_FILE):
            files.append(('license_key.pub', LICENSE_PUBKEY_FILE, 0o644))
        for binary in spec['binaries']:
            name = binary + suffix
            files.append((name, os.path.join(root, name), 0o755))
        for name, source, mode in files:
            if not os.path.isfile(source) or os.path.islink(source):
                raise Stop('missing or linked release file: ' + name)
            with open(source, 'rb') as stream:
                info = zipfile.ZipInfo(TOP + '/' + name)
                info.create_system = 3
                info.external_attr = (0o100000 | mode) << 16
                archive.writestr(info, stream.read(), compress_type=zipfile.ZIP_DEFLATED)
    return dest


def zip_entries(path):
    """{package-relative path: (sha256, data, ZipInfo)} of a full zip (its one top folder stripped)."""
    out = {}
    prefix = TOP + '/'
    with zipfile.ZipFile(path) as zf:
        for info in zf.infolist():
            if info.is_dir():
                continue
            if not info.filename.startswith(prefix):
                raise Stop('%s: entry outside %s/: %s' % (path, TOP, info.filename))
            rel = UU.safe_rel(info.filename[len(prefix):])
            data = zf.read(info)
            out[rel] = (UU.sha256_bytes(data), data, info)
    if 'VERSION' not in out:
        raise Stop('%s has no VERSION file' % path)
    return out


def build_patch(out, stage, prev_version, version, new_entries, profile=DEFAULT_PROFILE):
    prev_zip = os.path.join(out, archive_filename(prev_version, profile))
    if not os.path.isfile(prev_zip):
        raise Stop('no previous full zip %s to diff against (build %s first, or drop --from %s)'
                   % (prev_zip, prev_version, prev_version))
    old_entries = zip_entries(prev_zip)
    old_version = old_entries['VERSION'][1].decode('utf-8', 'replace').strip()
    if old_version != prev_version:
        raise Stop('%s holds VERSION %s, not %s' % (prev_zip, old_version, prev_version))
    changed = sorted(rel for rel, (h, _, _) in new_entries.items() if rel not in old_entries or old_entries[rel][0] != h)
    deleted = sorted(rel for rel in old_entries if rel not in new_entries)
    name = patch_filename(prev_version, version, profile)
    dest = os.path.join(stage, name)
    pj = {'schema': 1, 'from': prev_version, 'to': version,
          'files': {rel: new_entries[rel][0] for rel in changed}, 'deleted': deleted}
    with zipfile.ZipFile(dest, 'w', zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        zi = zipfile.ZipInfo(UU.PATCH_JSON, date_time=new_entries['VERSION'][2].date_time)
        zi.create_system = 3
        zi.external_attr = (0o100000 | 0o644) << 16
        zi.compress_type = zipfile.ZIP_DEFLATED
        z.writestr(zi, (json.dumps(pj, indent=2, sort_keys=True) + '\n').encode('utf-8'))
        for rel in changed:
            _, data, info = new_entries[rel]
            zi = zipfile.ZipInfo(rel, date_time=info.date_time)
            zi.create_system = info.create_system
            zi.external_attr = info.external_attr
            zi.compress_type = zipfile.ZIP_DEFLATED
            z.writestr(zi, data)
    return dest, changed, deleted


def file_entry(path):
    return {'file': os.path.basename(path), 'sha256': UU.sha256_file(path), 'size': os.path.getsize(path)}


def load_old_manifest(out, profile=DEFAULT_PROFILE):
    path = os.path.join(out, manifest_filename(profile))
    if not os.path.isfile(path):
        return {}
    try:
        with open(path, encoding='utf-8') as f:
            m = json.load(f)
        return m if isinstance(m, dict) else {}
    except (OSError, ValueError) as e:
        print('warning: ignoring the unreadable previous %s: %s' % (path, e))
        return {}


def check_archive_identity(path, entry):
    if os.path.islink(path) or not os.path.isfile(path):
        raise Stop('archive name is occupied by a non-regular file: %s' % path)
    try:
        UU.verify_release_file(path, entry)
    except UU.UpdateError as e:
        raise Stop('refusing to replace an existing release archive: %s' % e)


def promote_release(stage, out, archives, published, profile=DEFAULT_PROFILE):
    """Publish verified ZIPs without clobbering any existing or previously named archive."""
    manifest_name = manifest_filename(profile)
    identities = {}
    for entry in published:
        try:
            UU._check_entry(entry, 'published archive')
        except UU.UpdateError:
            continue
        name = os.path.normcase(entry['file'])
        identities.setdefault(name, set()).add((entry['sha256'], entry['size']))

    pending = []
    for entry in archives:
        name = entry['file']
        dest = os.path.join(out, name)
        expected = identities.get(os.path.normcase(name))
        if expected is not None and expected != {(entry['sha256'], entry['size'])}:
            raise Stop('refusing to change the identity of a published release archive: %s' % name)
        if os.path.lexists(dest):
            check_archive_identity(dest, entry)
        else:
            pending.append(entry)

    # Windows rename refuses existing names. On POSIX, link supplies the same no-clobber guarantee.
    promote = os.rename if os.name == 'nt' else os.link
    try:
        for entry in pending:
            name = entry['file']
            dest = os.path.join(out, name)
            try:
                promote(os.path.join(stage, name), dest)
            except FileExistsError:
                check_archive_identity(dest, entry)
        os.replace(os.path.join(stage, manifest_name), os.path.join(out, manifest_name))
    except OSError as e:
        raise Stop('could not publish the staged release: %s' % e)


def cmd_build(a):
    profile = getattr(a, 'profile', DEFAULT_PROFILE) or DEFAULT_PROFILE
    get_profile(profile)
    version = a.version.strip()
    try:
        UU.version_key(version)
    except ValueError as e:
        raise Stop(str(e))
    froms = []
    for v in a.from_versions or []:
        v = v.strip()
        try:
            UU.version_key(v)
        except ValueError as e:
            raise Stop(str(e))
        if UU.cmp_version(v, version) >= 0:
            raise Stop('--from %s is not older than --version %s' % (v, version))
        if v not in froms:
            froms.append(v)
    seed = read_seed(a.key)
    pub = ED.public_key(seed)
    try:
        pkg_pub = UU.load_public_key(PUBKEY_FILE)
    except UU.UpdateError as e:
        raise Stop('%s; run keygen --write-pub first' % e)
    if pkg_pub != pub:
        raise Stop('%s does not hold the public key of --key %s; installed copies would refuse this release. '
                   'Use the matching seed, or keygen --write-pub --replace-pub for a new key' % (PUBKEY_FILE, a.key))
    out = os.path.abspath(a.out or DEFAULT_OUT)
    os.makedirs(out, exist_ok=True)
    old = load_old_manifest(out, profile=profile)
    if isinstance(old.get('latest'), str):
        try:
            if UU.cmp_version(old['latest'], version) > 0:
                print('warning: the previous manifest published %s, newer than %s' % (old['latest'], version))
        except ValueError:
            pass
    oldest = a.min_supported or (old.get('min_supported') if isinstance(old.get('min_supported'), str) else None) or '0.0.0'
    try:
        UU.version_key(oldest)
    except ValueError as e:
        raise Stop('--min-supported: %s' % e)
    if UU.cmp_version(oldest, version) > 0:
        raise Stop('--min-supported %s is newer than the version being built' % oldest)

    old_patches = old.get('patches')
    if not isinstance(old_patches, list):
        old_patches = []
    kept = []
    for p in old_patches:
        if not isinstance(p, dict) or p.get('to') == version or not isinstance(p.get('file'), str):
            continue
        if not os.path.isfile(os.path.join(out, p['file'])):
            continue
        if not _patch_matches_profile(p['file'], profile):
            continue
        try:
            UU._check_entry(p, 'patches')
            UU.version_key(p.get('from'))
            UU.version_key(p.get('to'))
        except (UU.UpdateError, ValueError):
            continue
        kept.append({'from': p['from'], 'to': p['to'], 'file': p['file'], 'sha256': p['sha256'], 'size': p['size']})

    return build_signed(a, out, old, version, oldest, kept, froms, seed, a.artifacts, profile=profile)


def build_signed(a, out, old, version, oldest, kept, froms, seed, root, profile=DEFAULT_PROFILE):
    profile_info = get_profile(profile)
    manifest_name = manifest_filename(profile)
    old_patches = old.get('patches') if isinstance(old.get('patches'), list) else []
    with tempfile.TemporaryDirectory(prefix='release-', dir=out) as stage:
        full_zip = build_full_zip(stage, version, root, profile=profile)
        new_entries = zip_entries(full_zip)
        full = file_entry(full_zip)
        print('full   %s  (%d files, %s bytes)' % (full['file'], len(new_entries), format(full['size'], ',')))
        new_patches = []
        for prev in froms:
            dest, changed, deleted = build_patch(out, stage, prev, version, new_entries, profile=profile)
            entry = {'from': prev, 'to': version, **file_entry(dest)}
            new_patches.append(entry)
            print('patch  %s  (%d changed, %d deleted, %s bytes)' % (entry['file'], len(changed), len(deleted),
                                                                  format(entry['size'], ',')))
            for rel in changed:
                print('         + ' + rel)
            for rel in deleted:
                print('         - ' + rel)
        patches = sorted(kept + new_patches, key=lambda p: (UU.version_key(p['from']), UU.version_key(p['to'])))
        m = {'schema': 1, 'latest': version, 'published': utc_now(), 'notes': a.notes or '', 'min_supported': oldest,
             'profile': profile_info, 'full': full, 'patches': patches}
        m['signature'] = ED.to_hex(ED.sign(seed, UU.canonical_json(m)))
        write_text(os.path.join(stage, manifest_name), json.dumps(m, indent=2, sort_keys=True) + '\n')
        if verify_releases(stage, retained_out=out, profile=profile):
            raise Stop('the staged release does not verify')
        promote_release(stage, out, [full, *new_patches], [old.get('full'), *old_patches], profile=profile)

    print('wrote  %s  (profile %s, latest %s, min_supported %s, %d patch entries)'
          % (manifest_name, profile, version, oldest, len(patches)))
    print('next: copy %s to the repo\'s releases/ folder and push (docs/UPDATES.md)' % out)
    return 0


# ----- verify ---------------------------------------------------------------------------------------------------

def verify_releases(out, *, retained_out=None, profile=DEFAULT_PROFILE):
    """Check a signed manifest and its archives, using retained_out for unstaged archives during a build."""
    out = os.path.abspath(out)
    manifest_name = manifest_filename(profile)
    path = os.path.join(out, manifest_name)
    problems = []
    try:
        pub = UU.load_public_key(PUBKEY_FILE)
        m = UU.parse_manifest(UU.read_bytes(path, 'manifest'))
        UU.verify_manifest(m, pub)
    except UU.UpdateError as e:
        print('verify: %s' % e)
        return 1
    print('verify: %s signature ok (latest %s, published %s)' % (manifest_name, m['latest'], m.get('published')))
    entries = [('full', m['full'])] + [('patch %s->%s' % (p['from'], p['to']), p) for p in m.get('patches', [])]
    for label, entry in entries:
        fpath = os.path.join(out, entry['file'])
        if retained_out is not None and not os.path.lexists(fpath):
            fpath = os.path.join(retained_out, entry['file'])
        if not os.path.isfile(fpath):
            problems.append('%s: missing %s' % (label, entry['file']))
            continue
        try:
            UU.verify_release_file(fpath, entry)
        except UU.UpdateError as e:
            problems.append('%s: %s' % (label, e))
            continue
        if label == 'full':
            try:
                ents = zip_entries(fpath)
                v = ents['VERSION'][1].decode('utf-8', 'replace').strip()
                if v != m['latest']:
                    problems.append('full: VERSION inside is %s, manifest says %s' % (v, m['latest']))
                prof = m.get('profile')
                if prof is not None:
                    if not isinstance(prof, dict) or prof.get('id') not in RELEASE_PROFILES:
                        problems.append('manifest: invalid profile metadata')
                    else:
                        if prof['id'] != profile:
                            problems.append('manifest: profile is %s, expected %s' % (prof['id'], profile))
                        expected_bins = RELEASE_PROFILES[prof['id']]['binaries']
                        for b in expected_bins:
                            if b not in ents and (b + '.exe') not in ents:
                                problems.append('full: missing %s binary for profile %s' % (b, prof['id']))
                        for b in BINARIES:
                            if b not in expected_bins and (b in ents or (b + '.exe') in ents):
                                problems.append('full: unexpected %s binary for profile %s' % (b, prof['id']))
                elif profile != DEFAULT_PROFILE:
                    problems.append('manifest: missing profile metadata for %s' % profile)
            except (Stop, UU.UpdateError, zipfile.BadZipFile) as e:
                problems.append('full: %s' % e)
        else:
            try:
                with zipfile.ZipFile(fpath) as zf:
                    pj = json.loads(zf.read(UU.PATCH_JSON).decode('utf-8'))
                    for rel, h in pj['files'].items():
                        if UU.sha256_bytes(zf.read(rel)) != h:
                            problems.append('%s: %s does not match patch.json' % (label, rel))
                    if pj.get('from') != entry['from'] or pj.get('to') != entry['to']:
                        problems.append('%s: patch.json from/to differ from the manifest' % label)
            except (KeyError, ValueError, zipfile.BadZipFile) as e:
                problems.append('%s: unreadable patch: %s' % (label, e))
        print('verify: %-22s %s ok (%s bytes)' % (label, entry['file'], format(entry['size'], ',')))
    for p in problems:
        print('verify: PROBLEM ' + p)
    return 1 if problems else 0


def cmd_verify(a):
    profile = getattr(a, 'profile', DEFAULT_PROFILE) or DEFAULT_PROFILE
    return verify_releases(a.out or DEFAULT_OUT, profile=profile)


def cmd_profiles(a):
    if a.json:
        payload = get_profile(a.profile) if a.profile else profiles_manifest()
        print(json.dumps(payload, indent=2, sort_keys=True))
        return 0
    names = [a.profile] if a.profile else list(PROFILE_ORDER)
    for name in names:
        spec = get_profile(name)
        fp = spec['footprint']
        print('%s (%s):' % (spec['id'], spec['label']))
        print('  binaries:   %s' % ', '.join(spec['binaries']))
        print('  components: %s' % ' + '.join(spec['components']))
        if spec['addons']:
            print('  add-ons:    %s' % ' + '.join(spec['addons']))
        print('  disk/zip:   %s' % fp['uncompressed'])
        print('  live RAM:   %s (min recommended: %s)' % (fp['live_ram'], fp['recommended_min_ram']))
    return 0


# ----- license --------------------------------------------------------------------------------------------------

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


def _reject_update_key_reuse(pub, *, require_update_key=False):
    if not os.path.isfile(PUBKEY_FILE):
        if require_update_key:
            raise Stop('update public key %s is missing' % PUBKEY_FILE)
        return
    try:
        update_pub = UU.load_public_key(PUBKEY_FILE)
    except UU.UpdateError as e:
        if require_update_key:
            raise Stop('update public key %s is unreadable: %s' % (PUBKEY_FILE, e))
        return
    if pub == update_pub:
        raise Stop('license signing key must be separate from %s' % PUBKEY_FILE)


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


def cmd_license_keygen(a):
    seed = ED.generate_seed()
    pub = ED.public_key(seed)
    _reject_update_key_reuse(pub)
    out = _write_seed_file(a.out, seed)
    print('license private seed written to %s (keep it out of the package and out of git; back it up)' % out)
    print('license public key: ' + ED.to_hex(pub))
    if a.write_pub:
        _write_pubkey_file(LICENSE_PUBKEY_FILE, pub, a.replace_pub)
        print('license public key stored in ' + LICENSE_PUBKEY_FILE)
    else:
        print('store it with: python -I tools/release.py license keygen ... --write-pub, or paste it into '
              + LICENSE_PUBKEY_FILE)
    return 0


def cmd_license_mint(a):
    customer = (a.customer or '').strip()
    edition = (a.edition or '').strip()
    if not customer:
        raise Stop('--customer must be non-empty')
    if not edition:
        raise Stop('--edition must be non-empty')
    if type(a.seats) is not int or a.seats < 1:
        raise Stop('--seats must be an integer >= 1')
    expiry_dt, _ = _parse_utc_timestamp(a.expiry, '--expiry')
    if expiry_dt.microsecond != 0:
        raise Stop('--expiry must not include fractional seconds')
    expiry = expiry_dt.strftime('%Y-%m-%dT%H:%M:%SZ')
    if expiry_dt <= datetime.now(timezone.utc) and not getattr(a, 'allow_expired', False):
        raise Stop('--expiry %s is not in the future (pass --allow-expired to mint anyway)' % expiry)
    key_path = os.path.abspath(a.key)
    if inside_pkg(key_path):
        raise Stop('the license private key must not live inside the package (%s)' % PKG)
    seed = read_seed(key_path)
    pub = ED.public_key(seed)
    _reject_update_key_reuse(pub)
    pub_path = a.pub or (LICENSE_PUBKEY_FILE if os.path.isfile(LICENSE_PUBKEY_FILE) else None)
    if pub_path is not None:
        try:
            expected_pub = UU.load_public_key(pub_path)
        except UU.UpdateError as e:
            raise Stop('cannot read license public key %s: %s' % (pub_path, e))
        if expected_pub != pub:
            raise Stop('%s does not hold the public key of --key %s; installed copies would reject this license'
                       % (pub_path, a.key))
    payload = {
        'schema': LICENSE_SCHEMA_VERSION,
        'customer': customer,
        'edition': edition,
        'seats': a.seats,
        'expiry': expiry,
    }
    payload['signature'] = ED.to_hex(ED.sign(seed, UU.manifest_signing_bytes(payload)))
    raw = (json.dumps(payload, indent=2, sort_keys=True) + '\n').encode('utf-8')
    if len(raw) > MAX_LICENSE_BYTES:
        raise Stop('minted license exceeds %d bytes' % MAX_LICENSE_BYTES)
    out = _write_license_file(a.out, raw, force=a.force)
    print('wrote  %s  (customer=%s, edition=%s, seats=%d, expiry=%s)'
          % (out, customer, edition, a.seats, expiry))
    return 0


def cmd_license_verify(a):
    pub_path = a.pub or LICENSE_PUBKEY_FILE
    try:
        pub = UU.load_public_key(pub_path)
    except UU.UpdateError as e:
        print('license verify: %s' % e)
        return 1
    try:
        _reject_update_key_reuse(pub, require_update_key=True)
    except Stop as e:
        print('license verify: %s' % e)
        return 1
    if not _valid_license_pubkey(pub):
        print('license verify: invalid public key %s' % pub_path)
        return 1
    lic_path = os.path.abspath(a.license)
    try:
        with open(lic_path, 'rb') as f:
            raw = f.read(MAX_LICENSE_BYTES + 1)
    except OSError as e:
        print('license verify: cannot read %s: %s' % (lic_path, e))
        return 1
    if len(raw) > MAX_LICENSE_BYTES:
        print('license verify: %s exceeds %d bytes' % (lic_path, MAX_LICENSE_BYTES))
        return 1
    try:
        data = UU.decode_json(raw)
        if not isinstance(data, dict):
            raise ValueError('license JSON must be an object')
        schema = data.get('schema')
        seats = data.get('seats')
        if (type(schema) is not int or schema != LICENSE_SCHEMA_VERSION
                or type(seats) is not int or seats < 1
                or any(not isinstance(data.get(field), str) or not data[field].strip()
                       for field in ('customer', 'edition', 'expiry', 'signature'))):
            raise ValueError('missing or invalid license fields')
        expiry_dt, expiry_raw = _parse_utc_timestamp(data['expiry'], 'expiry', allow_strip=False)
        sig = ED.from_hex(data['signature'], ED.SIGNATURE_LEN)
        signed = UU.manifest_signing_bytes(data)
    except (ValueError, OverflowError, Stop) as e:
        print('license verify: invalid license: %s' % e)
        return 1
    if not ED.verify(pub, signed, sig):
        print('license verify: signature check failed')
        return 1
    now_dt = datetime.now(timezone.utc) if a.now is None else _parse_utc_timestamp(a.now, '--now')[0]
    if now_dt >= expiry_dt:
        print('license verify: EXPIRED (customer=%r, edition=%r, seats=%d, expiry=%r)'
              % (data['customer'], data['edition'], seats, expiry_raw))
        return 1
    print('license verify: ok (customer=%r, edition=%r, seats=%d, expiry=%r)'
          % (data['customer'], data['edition'], seats, expiry_raw))
    return 0


def cmd_license(a):
    handlers = {
        'keygen': cmd_license_keygen,
        'mint': cmd_license_mint,
        'verify': cmd_license_verify,
    }
    return handlers[a.license_cmd](a)


def main(argv=None):
    ap = argparse.ArgumentParser(description='Fleet Watch release tool (see the module docstring).')
    sub = ap.add_subparsers(dest='cmd')
    p = sub.add_parser('keygen', help='make the Ed25519 signing key')
    p.add_argument('--out', required=True, help='where to write the private seed (outside the package)')
    p.add_argument('--write-pub', action='store_true', help='also store the public key in rust/assets/update_key.pub')
    p.add_argument('--replace-pub', action='store_true', help='with --write-pub: replace a different existing key')
    p = sub.add_parser('build', help='build and sign a release')
    p.add_argument('--version', required=True, help='the version being released, X.Y.Z')
    p.add_argument('--key', required=True, help='the private seed file from keygen')
    p.add_argument('--from', dest='from_versions', action='append', metavar='X.Y.W',
                   help='also build a patch from this earlier version (repeatable; its full zip must be in --out)')
    p.add_argument('--notes', help='release notes shown with the update notice')
    p.add_argument('--out', help='releases folder (default %s)' % DEFAULT_OUT)
    p.add_argument('--min-supported', help='oldest installed version the channel still updates (default: unchanged)')
    p.add_argument('--artifacts', required=True, help='directory holding the native executables for the selected profile')
    p.add_argument('--profile', choices=PROFILE_ORDER, default=DEFAULT_PROFILE,
                   help='release profile to package (default: %s)' % DEFAULT_PROFILE)
    p = sub.add_parser('verify', help='check a releases folder with the public key only')
    p.add_argument('--out', help='releases folder (default %s)' % DEFAULT_OUT)
    p.add_argument('--profile', choices=PROFILE_ORDER, default=DEFAULT_PROFILE,
                   help='release profile manifest to verify (default: %s)' % DEFAULT_PROFILE)
    pp = sub.add_parser('profiles', help='show release profile manifests and expected footprints')
    pp.add_argument('--profile', choices=PROFILE_ORDER, help='show a single profile instead of all profiles')
    pp.add_argument('--json', action='store_true', help='emit machine-readable JSON')
    lp = sub.add_parser('license', help='owner-side offline license keygen, mint, and verify')
    lsub = lp.add_subparsers(dest='license_cmd')
    lk = lsub.add_parser('keygen', help='make a dedicated Ed25519 license signing key')
    lk.add_argument('--out', required=True, help='where to write the private seed (outside the package)')
    lk.add_argument('--write-pub', action='store_true',
                    help='also store the public key in rust/assets/license_key.pub')
    lk.add_argument('--replace-pub', action='store_true', help='with --write-pub: replace a different existing key')
    lm = lsub.add_parser('mint', help='mint a signed offline license.json')
    lm.add_argument('--key', required=True, help='the license private seed file (outside the package)')
    lm.add_argument('--customer', required=True, help='customer name')
    lm.add_argument('--seats', required=True, type=int, help='seat count (>= 1)')
    lm.add_argument('--edition', required=True, help='edition name (for example pro, team, enterprise)')
    lm.add_argument('--expiry', required=True, help='ISO 8601 UTC expiry timestamp (for example 2027-12-31T23:59:59Z)')
    lm.add_argument('--out', required=True, help='where to write the signed license JSON')
    lm.add_argument('--pub', help='optional license public key path to cross-check against --key')
    lm.add_argument('--force', action='store_true', help='overwrite an existing license file')
    lm.add_argument('--allow-expired', action='store_true', help='allow minting a license whose expiry is not in the future')
    lv = lsub.add_parser('verify', help='verify a minted license.json offline')
    lv.add_argument('--license', required=True, help='path to the signed license JSON')
    lv.add_argument('--pub', help='license public key path (default %s)' % LICENSE_PUBKEY_FILE)
    lv.add_argument('--now', help='override current time with an ISO 8601 UTC timestamp')
    a = ap.parse_args(argv)
    if not a.cmd or (a.cmd == 'license' and not a.license_cmd):
        (lp if a.cmd == 'license' else ap).print_help()
        return 2
    try:
        return {'keygen': cmd_keygen, 'build': cmd_build, 'verify': cmd_verify,
                'profiles': cmd_profiles, 'license': cmd_license}[a.cmd](a)
    except Stop as e:
        print('release.py: %s' % e, file=sys.stderr)
        return 1


if __name__ == '__main__':
    sys.exit(main())
