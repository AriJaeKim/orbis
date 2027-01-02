"""Build and sign TUF 1.0.31 metadata that `fw_core::tuf` verifies.

Standard library only, Python 3.9+. Private seeds are read from files that
`tools/release.py keygen` writes. They never appear on the command line or in output.

  python -m tools.tuf_sign root --version 1 --expires 2027-12-31T00:00:00Z
      --role root=2:PUB,PUB,PUB --role timestamp=1:PUB --role snapshot=1:PUB --role targets=2:PUB,PUB
      --out root.json
  python -m tools.tuf_sign targets --version 1 --expires ... --add NAME=FILE --out targets.json
  python -m tools.tuf_sign snapshot --version 1 --expires ... --meta targets.json --out snapshot.json
  python -m tools.tuf_sign timestamp --version 1 --expires ... --meta snapshot.json --out timestamp.json
  python -m tools.tuf_sign sign FILE --key SEED_FILE      add or replace one signature

A build command writes unsigned metadata. Each key holder then runs `sign`, so a 2-of-3 role
never needs two seeds on one computer. Sign targets before building snapshot, and snapshot
before building timestamp: each parent pins the digest of the finished file.
A new root must be signed by the threshold of the old root and by its own.
"""
import argparse
import datetime
import json
import os
import re
import stat
import sys
import tempfile

from .release_license import read_seed
from .release_profiles import ED, UU, Stop

SPEC_VERSION = '1.0.31'
ROLES = ('root', 'timestamp', 'snapshot', 'targets')
PARENT_OF = {'snapshot': 'targets.json', 'timestamp': 'snapshot.json'}
EXPIRES_FORMAT = '%Y-%m-%dT%H:%M:%SZ'
MAX_METADATA_BYTES = 256 * 1024
CONTROL = re.compile('[\x00-\x1f\x7f-\x9f]')


class TufError(Exception):
    """Input that cannot become valid metadata."""


def key_object(public_hex):
    ED.from_hex(public_hex, ED.PUBLIC_KEY_LEN)
    return {'keytype': 'ed25519', 'scheme': 'ed25519', 'keyval': {'public': public_hex.lower()}}


def key_id(key):
    return UU.sha256_bytes(UU.canonical_json(key))


def check_canonical(value):
    """Refuse what canonical JSON dialects encode differently, exactly as the verifier does."""
    if isinstance(value, dict):
        for name, item in value.items():
            check_canonical(name)
            check_canonical(item)
    elif isinstance(value, list):
        for item in value:
            check_canonical(item)
    elif isinstance(value, str):
        if CONTROL.search(value):
            raise TufError('metadata text contains a control character')
    elif isinstance(value, bool) or value is None:
        return
    elif not isinstance(value, int) or value < 0:
        raise TufError('metadata numbers must be non-negative integers')


def signed_base(role, version, expires):
    if version < 1:
        raise TufError('version must be at least 1')
    datetime.datetime.strptime(expires, EXPIRES_FORMAT)
    return {'_type': role, 'spec_version': SPEC_VERSION, 'version': version, 'expires': expires}


def build_root(version, expires, roles):
    """`roles` maps every role to (threshold, [public key hex])."""
    if set(roles) != set(ROLES):
        raise TufError('root needs exactly these roles: ' + ', '.join(ROLES))
    signed = signed_base('root', version, expires)
    signed.update(consistent_snapshot=False, keys={}, roles={})
    for role, (threshold, publics) in roles.items():
        ids = []
        for public in publics:
            key = key_object(public)
            ids.append(key_id(key))
            signed['keys'][ids[-1]] = key
        if len(set(ids)) != len(ids) or not 1 <= threshold <= len(ids):
            raise TufError('%s needs distinct keys and a threshold they can meet' % role)
        signed['roles'][role] = {'keyids': ids, 'threshold': threshold}
    return signed


def build_targets(version, expires, files):
    signed = signed_base('targets', version, expires)
    signed['targets'] = {name: {'length': os.path.getsize(path), 'hashes': {'sha256': UU.sha256_file(path)}}
                         for name, path in files.items()}
    return signed


def build_pinning(role, version, expires, child_bytes):
    """Snapshot pins targets.json and timestamp pins snapshot.json."""
    child_name = PARENT_OF[role]
    child = UU.decode_json(child_bytes.decode('utf-8'))
    if child['signed']['_type'] + '.json' != child_name:
        raise TufError('%s pins %s' % (role, child_name))
    if not child['signatures']:
        raise TufError('sign %s first: signing it later changes its digest' % child_name)
    signed = signed_base(role, version, expires)
    signed['meta'] = {child_name: {'version': child['signed']['version'], 'length': len(child_bytes),
                                   'hashes': {'sha256': UU.sha256_bytes(child_bytes)}}}
    return signed


def add_signature(envelope, seed):
    """Return `envelope` with this key's signature added or replaced."""
    check_canonical(envelope['signed'])
    keyid = key_id(key_object(ED.to_hex(ED.public_key(seed))))
    others = [s for s in envelope['signatures'] if s['keyid'] != keyid]
    signature = ED.to_hex(ED.sign(seed, UU.canonical_json(envelope['signed'])))
    ordered = sorted(others + [{'keyid': keyid, 'sig': signature}], key=lambda s: s['keyid'])
    return {'signatures': ordered, 'signed': envelope['signed']}


def encode(envelope):
    check_canonical(envelope['signed'])
    data = (json.dumps(envelope, indent=1, sort_keys=True, ensure_ascii=False) + '\n').encode('utf-8')
    if len(data) > MAX_METADATA_BYTES:
        raise TufError('metadata is larger than the verifier accepts')
    return data


def write_atomic(path, data):
    target = os.path.abspath(path)
    if os.path.islink(target) or getattr(os.path, 'isjunction', lambda _p: False)(target):
        raise TufError('refusing to write through symlink or junction: ' + str(path))
    if os.path.lexists(target):
        info = os.lstat(target)
        if stat.S_ISLNK(info.st_mode) or bool(getattr(info, 'st_file_attributes', 0) & 0x400):
            raise TufError('refusing to write through symlink or junction: ' + str(path))
    folder = os.path.dirname(target)
    if folder and not os.path.isdir(folder):
        os.makedirs(folder, exist_ok=True)
    handle, staged = tempfile.mkstemp(dir=folder or '.', prefix='.tuf-')
    try:
        with os.fdopen(handle, 'wb') as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        os.replace(staged, target)
    except BaseException:
        try:
            os.unlink(staged)
        except OSError:
            pass
        raise


def split_pair(text, what):
    name, separator, value = text.partition('=')
    if not (name and separator and value):
        raise TufError('expected ' + what)
    return name, value


def parse_roles(items):
    roles = {}
    for item in items:
        name, value = split_pair(item, 'ROLE=THRESHOLD:PUBLIC_KEY,...')
        threshold, _, publics = value.partition(':')
        if name in roles or not threshold.isdigit():
            raise TufError('invalid or repeated role ' + name)
        roles[name] = (int(threshold), [p for p in publics.split(',') if p])
    return roles


def parse_files(items):
    files = {}
    for item in items:
        name, path = split_pair(item, 'NAME=FILE')
        if name in files:
            raise TufError('repeated target ' + name)
        files[name] = path
    return files


def parser():
    top = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = top.add_subparsers(dest='command', required=True)
    for role in ROLES:
        sub = commands.add_parser(role)
        sub.add_argument('--version', type=int, required=True)
        sub.add_argument('--expires', required=True)
        sub.add_argument('--out', required=True)
        if role == 'root':
            sub.add_argument('--role', action='append', required=True)
        elif role == 'targets':
            sub.add_argument('--add', action='append', required=True)
        else:
            sub.add_argument('--meta', required=True)
    sign = commands.add_parser('sign')
    sign.add_argument('file')
    sign.add_argument('--key', required=True)
    return top


def run(args):
    if args.command == 'sign':
        envelope = UU.decode_json(UU.read_bytes(args.file, 'metadata', MAX_METADATA_BYTES).decode('utf-8'))
        seed = read_seed(args.key)
        write_atomic(args.file, encode(add_signature(envelope, seed)))
        return args.file
    if args.command == 'root':
        signed = build_root(args.version, args.expires, parse_roles(args.role))
    elif args.command == 'targets':
        signed = build_targets(args.version, args.expires, parse_files(args.add))
    else:
        child = UU.read_bytes(args.meta, 'metadata', MAX_METADATA_BYTES)
        signed = build_pinning(args.command, args.version, args.expires, child)
    write_atomic(args.out, encode({'signatures': [], 'signed': signed}))
    return args.out


def main(argv=None):
    try:
        print(run(parser().parse_args(argv)))
    except (TufError, Stop, UU.UpdateError, OSError, ValueError, KeyError, TypeError) as error:
        print('error: %s' % error, file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
