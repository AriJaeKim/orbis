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
from pathlib import Path
from runpy import run_path as _run_path
import stat
import sys
import tempfile
import time
import zipfile

PKG = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PUBKEY_FILE = os.path.join(PKG, 'rust', 'assets', 'update_key.pub')
LICENSE_PUBKEY_FILE = os.path.join(PKG, 'rust', 'assets', 'license_key.pub')
LIVE_LANE_PUBKEY_FILE = os.path.join(PKG, 'rust', 'assets', 'live_lane_key.pub')  # trusted when present
DEFAULT_OUT = os.path.join(PKG, 'releases')
RELEASE_DOCS = ('LICENSE', 'NOTICE', 'README.md', 'AGENTS.md', 'CONTRIBUTING.md',
                'CODE_OF_CONDUCT.md', 'SECURITY.md', 'CHANGELOG.md',
                'docs/licenses/Apache-2.0-security-guidance.txt')

# Load the guard by filename so it cannot come from another checkout.
_sibling_imports = _run_path(str(Path(__file__).resolve().parent / "checkout_imports.py"))["sibling_imports"]
with _sibling_imports(globals(),
                      'release_profiles', 'release_manifest', 'release_archives', 'release_license', 'release_cli',
                      'release_gates', 'live_lane_receipt'):
    from .release_profiles import (MANIFEST, UU, ED, TOP, BINARIES, PROFILE_ORDER,
        DEFAULT_PROFILE, RELEASE_PROFILES, Stop, get_profile, profiles_manifest, manifest_filename,
        archive_filename, patch_filename, _patch_matches_profile, cmd_profiles)
    from .release_archives import (write_text, utc_now, zip_entries, build_patch, file_entry,
        load_old_manifest, check_archive_identity, promote_release, verify_archive_set)
    from .release_license import (LICENSE_SCHEMA_VERSION, MAX_LICENSE_BYTES, read_seed,
        _parse_utc_timestamp, _valid_license_pubkey, _write_license_file)
    from .release_cli import (build_parser)
    from .release_gates import check_release
    from .live_lane_receipt import (release_gate_problem)


def _load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        sys.exit('release.py: cannot load ' + path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def inside_pkg(path):
    root = os.path.normcase(os.path.realpath(PKG))
    p = os.path.normcase(os.path.realpath(path))
    return p == root or p.startswith(root.rstrip(os.sep) + os.sep)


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


def build_full_zip(stage, version, root, profile, sidecar):
    """Archive the native executables for the selected profile, public verification keys and OSS notices."""
    spec = get_profile(profile)
    dest = os.path.join(stage, archive_filename(version, profile))
    suffix = '.exe' if os.path.isfile(os.path.join(root, 'fleet-watch.exe')) else ''
    with zipfile.ZipFile(dest, 'w', zipfile.ZIP_DEFLATED) as archive:
        archive.writestr(zipfile.ZipInfo(TOP + '/VERSION'), version + '\n')
        archive.writestr(zipfile.ZipInfo(TOP + '/' + UU.GOLDEN_FILE), sidecar)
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


def cmd_build(a):
    profile = getattr(a, 'profile', DEFAULT_PROFILE) or DEFAULT_PROFILE
    get_profile(profile)
    problem = release_gate_problem(
        getattr(a, 'live_lane_receipt', None), a.commit, pubkey_file=getattr(a, 'live_lane_pubkey', None),
        trusted_pubkey_file=LIVE_LANE_PUBKEY_FILE, allow_unsigned=getattr(a, 'allow_unsigned_live_lane_receipt', False))
    if problem:
        raise Stop(problem)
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
    check_release(PKG, version, a.commit, getattr(a, 'debt_baseline', None),
                  getattr(a, 'allow_unchanged_debt_reason', None),
                  getattr(a, 'allow_bootstrap_debt_baseline', False))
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
    manifest_name = manifest_filename(profile)
    old_patches = old.get('patches') if isinstance(old.get('patches'), list) else []
    with tempfile.TemporaryDirectory(prefix='release-', dir=out) as stage:
        sidecar = UU.sign_golden(root, profile, seed, UU.load_public_key(PUBKEY_FILE), a.commit)
        full_zip = build_full_zip(stage, version, root, profile, sidecar)
        new_entries = zip_entries(full_zip)
        full = file_entry(full_zip)
        profile_info = get_profile(profile, new_entries, full["size"])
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


def verify_releases(out, *, retained_out=None, profile=DEFAULT_PROFILE):
    return verify_archive_set(out, PUBKEY_FILE, retained_out=retained_out, profile=profile)


def cmd_verify(a):
    profile = getattr(a, 'profile', DEFAULT_PROFILE) or DEFAULT_PROFILE
    return verify_releases(a.out or DEFAULT_OUT, profile=profile)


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
    ap, lp = build_parser(DEFAULT_OUT, LICENSE_PUBKEY_FILE)
    a = ap.parse_args(argv)
    if not a.cmd or (a.cmd == 'license' and not a.license_cmd):
        (lp if a.cmd == 'license' else ap).print_help()
        return 2
    try:
        return {'keygen': cmd_keygen, 'build': cmd_build, 'verify': cmd_verify,
                'profiles': cmd_profiles, 'license': cmd_license}[a.cmd](a)
    except (Stop, UU.UpdateError) as e:
        print('release.py: %s' % e, file=sys.stderr)
        return 1


if __name__ == '__main__':
    sys.exit(main())
