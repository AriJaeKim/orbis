"""Archive comparison, promotion and release verification."""
import json
import os
import time
import zipfile
from .release_profiles import (UU, TOP, BINARIES, DEFAULT_PROFILE, RELEASE_PROFILES, Stop,
    manifest_filename, archive_filename, patch_filename)


def write_text(path, text):
    with open(path, 'w', encoding='utf-8', newline='\n') as f:
        f.write(text)


def utc_now():
    return time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())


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
            if rel in out:
                raise Stop('duplicate archive entry: ' + rel)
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


def verify_archive_set(out, public_key, *, retained_out=None, profile=DEFAULT_PROFILE):
    """Check a signed manifest and its archives, using retained_out for unstaged archives during a build."""
    out = os.path.abspath(out)
    manifest_name = manifest_filename(profile)
    path = os.path.join(out, manifest_name)
    problems = []
    try:
        pub = UU.load_public_key(public_key)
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
                UU.verify_golden({k: v[1] for k, v in ents.items()}, profile, pub)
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
