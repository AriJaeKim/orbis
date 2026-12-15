"""Command line options shared by the release commands."""
import argparse
from .release_profiles import (PROFILE_ORDER, DEFAULT_PROFILE)


def build_parser(default_out, license_pubkey):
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
    p.add_argument('--out', help='releases folder (default %s)' % default_out)
    p.add_argument('--min-supported', help='oldest installed version the channel still updates (default: unchanged)')
    p.add_argument(
        '--artifacts', required=True,
        help='directory holding the native executables for the selected profile',
    )
    p.add_argument(
        '--commit', required=True,
        help='expected 40-char git commit SHA embedded in golden binaries; '
             'the package checkout must be at this commit',
    )
    p.add_argument(
        '--profile', choices=PROFILE_ORDER, default=DEFAULT_PROFILE,
        help='release profile to package (default: %s)' % DEFAULT_PROFILE,
    )
    p.add_argument(
        '--debt-baseline', metavar='FILE',
        help='docs/feature_wiring_debt.json of the previous release '
             '(default: read it from the newest older vX.Y.Z tag)',
    )
    p.add_argument(
        '--allow-unchanged-debt-reason', metavar='TEXT',
        help='release although the remaining wiring debt did not shrink, '
             'and record why',
    )
    p.add_argument(
        '--allow-bootstrap-debt-baseline', action='store_true',
        help='let this release set the wiring debt baseline when the '
             'previous release tag predates the ledger',
    )
    p.add_argument(
        '--live-lane-receipt',
        help='nightly provider/Colab live-lane receipt; when given, the build '
             'stops unless it is intact, signed, on --commit and at most 36 '
             'hours old (see tools/live_lane_receipt.py)',
    )
    p.add_argument(
        '--live-lane-pubkey', metavar='PATH',
        help='hex Ed25519 public key the receipt must be signed by '
             '(default: rust/assets/live_lane_key.pub when that file exists)',
    )
    p.add_argument(
        '--allow-unsigned-live-lane-receipt', action='store_true',
        help='accept a receipt without checking a signature; refused when a '
             'public key is given or configured',
    )
    p = sub.add_parser('verify', help='check a releases folder with the public key only')
    p.add_argument('--out', help='releases folder (default %s)' % default_out)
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
    lv.add_argument('--pub', help='license public key path (default %s)' % license_pubkey)
    lv.add_argument('--now', help='override current time with an ISO 8601 UTC timestamp')
    return ap, lp
