"""Archive comparison, promotion and release verification."""
import hashlib
import io
import json
import os
import stat
import time
import zipfile
from .release_profiles import (UU, TOP, BINARIES, DEFAULT_PROFILE, RELEASE_PROFILES, Stop,
    manifest_filename, archive_filename, patch_filename)

ARCHIVE_STREAM_CHUNK_BYTES = 64 * 1024


def write_text(path, text):
    with open(path, 'w', encoding='utf-8', newline='\n') as f:
        f.write(text)


def utc_now():
    return time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())


def zip_entries(path, *, patch_base=False):
    """Index (sha256, data, ZipInfo) by relative path. Patch bases retain only VERSION data."""
    out = {}
    prefix = TOP + '/'
    with zipfile.ZipFile(path) as zf:
        for info in zf.infolist():
            if info.is_dir():
                continue
            if not info.filename.startswith(prefix):
                raise Stop('%s: entry outside %s/: %s' % (path, TOP, info.filename))
            rel = UU.safe_rel(info.filename[len(prefix):])
            if rel in out:
                raise Stop('duplicate archive entry: ' + rel)
            if patch_base:
                digest = hashlib.sha256()
                data = bytearray() if rel == 'VERSION' else None
                with zf.open(info) as member:
                    while chunk := member.read(ARCHIVE_STREAM_CHUNK_BYTES):
                        digest.update(chunk)
                        if data is not None:
                            data.extend(chunk)
                out[rel] = (digest.hexdigest(), data, info)
            else:
                data = zf.read(info)
                out[rel] = (UU.sha256_bytes(data), data, info)
    if 'VERSION' not in out:
        raise Stop('%s has no VERSION file' % path)
    return out


def build_patch(out, stage, prev_version, version, new_entries, base, profile=DEFAULT_PROFILE):
    prev_zip = os.path.join(out, archive_filename(prev_version, profile))
    if not os.path.isfile(prev_zip):
        raise Stop('no previous full zip %s to diff against (build %s first, or drop --from %s)'
                   % (prev_zip, prev_version, prev_version))
    if base is None or base['file'] != os.path.basename(prev_zip):
        raise Stop('no signed manifest identity for patch base ' + prev_zip)
    # Diff exactly the bytes we authenticated, even if the path is replaced.
    data = UU.read_bytes(prev_zip, 'patch base', base['size'])
    if len(data) != base['size'] or UU.sha256_bytes(data) != base['sha256']:
        raise Stop('patch base does not match the signed manifest: ' + prev_zip)
    old_entries = zip_entries(io.BytesIO(data), patch_base=True)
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


def read_manifest(path, pub, profile):
    m = UU.parse_manifest(UU.read_bytes(path, 'manifest', UU.MAX_MANIFEST_BYTES))
    UU.verify_manifest(m, pub)
    metadata = m.get('profile', {'id': DEFAULT_PROFILE})
    if not isinstance(metadata, dict) or metadata.get('id') != profile:
        raise UU.Refused('manifest does not match profile ' + profile)
    if m['full']['file'] != archive_filename(m['latest'], profile):
        raise UU.Refused('manifest full archive does not match version and profile')
    for patch in m.get('patches', []):
        if patch['file'] != patch_filename(patch['from'], patch['to'], profile):
            raise UU.Refused('manifest patch does not match versions and profile')
    previous = m.get('previous_full', {})
    if not isinstance(previous, dict) or m['latest'] in previous:
        raise UU.Refused('invalid previous full archive history')
    for version, entry in previous.items():
        UU._check_entry(entry, 'previous_full')
        try:
            UU.version_key(version)
        except ValueError as e:
            raise UU.Refused('invalid previous archive version') from e
        if entry['file'] != archive_filename(version, profile):
            raise UU.Refused('previous archive does not match version and profile')
    return m


def load_old_manifest(out, pub, profile=DEFAULT_PROFILE):
    path = os.path.join(out, manifest_filename(profile))
    try:
        info = os.lstat(path)
    except FileNotFoundError:
        return {}
    except OSError as e:
        raise Stop('cannot inspect previous manifest: %s' % e) from e
    if not stat.S_ISREG(info.st_mode):
        raise Stop('previous manifest is not a regular file: ' + path)
    return read_manifest(path, pub, profile)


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
        UU._check_entry(entry, 'published archive')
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


def verify_archive_set(out, public_key, *, retained_out=None, profile=DEFAULT_PROFILE):
    """Check a signed manifest and its archives, using retained_out for unstaged archives during a build."""
    out = os.path.abspath(out)
    manifest_name = manifest_filename(profile)
    path = os.path.join(out, manifest_name)
    problems = []
    try:
        pub = UU.load_public_key(public_key)
        m = read_manifest(path, pub, profile)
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
                UU.verify_golden({k: v[1] for k, v in ents.items()}, profile, pub)
                v = ents['VERSION'][1].decode('utf-8', 'replace').strip()
                if v != m['latest']:
                    problems.append('full: VERSION inside is %s, manifest says %s' % (v, m['latest']))
                expected_bins = RELEASE_PROFILES[profile]['binaries']
                for b in BINARIES:
                    images = [ents[n][1] for n in (b, b + '.exe') if n in ents]
                    if b in expected_bins and (not images or not all(images)):
                        problems.append('full: missing or empty %s binary for profile %s' % (b, profile))
                    elif b not in expected_bins and images:
                        problems.append('full: unexpected %s binary for profile %s' % (b, profile))
            except (Stop, UU.UpdateError, zipfile.BadZipFile) as e:
                problems.append('full: %s' % e)
        else:
            try:
                with zipfile.ZipFile(fpath) as zf:
                    pj = json.loads(zf.read(UU.PATCH_JSON).decode('utf-8'))
                    for rel, h in pj['files'].items():
                        data = zf.read(rel)
                        if not data and rel.removesuffix('.exe') in BINARIES:
                            problems.append('%s: empty executable %s' % (label, rel))
                        if UU.sha256_bytes(data) != h:
                            problems.append('%s: %s does not match patch.json' % (label, rel))
                    if pj.get('from') != entry['from'] or pj.get('to') != entry['to']:
                        problems.append('%s: patch.json from/to differ from the manifest' % label)
            except (KeyError, ValueError, zipfile.BadZipFile) as e:
                problems.append('%s: unreadable patch: %s' % (label, e))
        print('verify: %-22s %s ok (%s bytes)' % (label, entry['file'], format(entry['size'], ',')))
    for p in problems:
        print('verify: PROBLEM ' + p)
    return 1 if problems else 0
