"""Focused tests for owner-side offline license keygen, mint, and verify in tools/release.py (L2)."""
import importlib.util
import json
import subprocess
import os
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

REPO = Path(__file__).resolve().parent.parent


def _load_release():
    spec = importlib.util.spec_from_file_location('fw_release_l2', REPO / 'tools' / 'release.py')
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


RELEASE = _load_release()


class ReleaseLicenseTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.lic_pub = self.tmp / 'license_key.pub'
        self.upd_pub = self.tmp / 'update_key.pub'
        self.upd_seed = RELEASE.ED.generate_seed()
        self.upd_pub.write_text(RELEASE.ED.to_hex(RELEASE.ED.public_key(self.upd_seed)) + '\n', encoding='utf-8')

    def tearDown(self):
        self._tmp.cleanup()

    def _run(self, argv):
        with mock.patch.object(RELEASE, 'LICENSE_PUBKEY_FILE', str(self.lic_pub)), \
             mock.patch.object(RELEASE, 'PUBKEY_FILE', str(self.upd_pub)):
            return RELEASE.main(argv)

    def test_keygen_mint_and_verify_roundtrip(self):
        seed_path = self.tmp / 'license.seed'
        lic_path = self.tmp / 'customer-acme.json'
        self.assertEqual(self._run(['license', 'keygen', '--out', str(seed_path), '--write-pub']), 0)
        self.assertTrue(seed_path.is_file())
        self.assertTrue(self.lic_pub.is_file())
        self.assertEqual(
            self._run([
                'license', 'mint',
                '--key', str(seed_path),
                '--customer', 'Acme Corp',
                '--seats', '25',
                '--edition', 'enterprise',
                '--expiry', '2028-01-01T00:00:00Z',
                '--out', str(lic_path),
            ]),
            0,
        )
        data = json.loads(lic_path.read_text(encoding='utf-8'))
        self.assertEqual(data['schema'], 1)
        self.assertEqual(data['customer'], 'Acme Corp')
        self.assertEqual(data['seats'], 25)
        self.assertEqual(data['edition'], 'enterprise')
        self.assertEqual(data['expiry'], '2028-01-01T00:00:00Z')
        self.assertEqual(len(data['signature']), RELEASE.ED.SIGNATURE_LEN * 2)
        self.assertEqual(
            self._run(['license', 'verify', '--license', str(lic_path), '--now', '2027-06-01T00:00:00Z']),
            0,
        )
        # Expired at the exact expiry instant (matches L1 >= semantics).
        self.assertEqual(
            self._run(['license', 'verify', '--license', str(lic_path), '--now', '2028-01-01T00:00:00Z']),
            1,
        )

    def test_keygen_refuses_inside_pkg_and_overwrite(self):
        inside = REPO / 'rust' / 'assets' / 'should-not-exist.seed'
        self.assertEqual(self._run(['license', 'keygen', '--out', str(inside)]), 1)
        self.assertFalse(inside.exists())
        seed_path = self.tmp / 'one.seed'
        self.assertEqual(self._run(['license', 'keygen', '--out', str(seed_path), '--write-pub']), 0)
        self.assertEqual(self._run(['license', 'keygen', '--out', str(seed_path)]), 1)
        # Replacing a different pubkey requires --replace-pub.
        seed_path2 = self.tmp / 'two.seed'
        self.assertEqual(self._run(['license', 'keygen', '--out', str(seed_path2), '--write-pub']), 1)
        seed_path3 = self.tmp / 'three.seed'
        self.assertEqual(
            self._run(['license', 'keygen', '--out', str(seed_path3), '--write-pub', '--replace-pub']),
            0,
        )

    def test_mint_rejects_update_key_reuse(self):
        upd_seed_path = self.tmp / 'update.seed'
        upd_seed_path.write_text(RELEASE.ED.to_hex(self.upd_seed) + '\n', encoding='utf-8')
        lic_path = self.tmp / 'bad-reuse.json'
        self.assertEqual(
            self._run([
                'license', 'mint',
                '--key', str(upd_seed_path),
                '--customer', 'Acme',
                '--seats', '5',
                '--edition', 'pro',
                '--expiry', '2028-01-01T00:00:00Z',
                '--out', str(lic_path),
            ]),
            1,
        )
        self.assertFalse(lic_path.exists())

    def test_mint_validates_inputs_and_overwrite_guard(self):
        seed_path = self.tmp / 'lic.seed'
        self.assertEqual(self._run(['license', 'keygen', '--out', str(seed_path), '--write-pub']), 0)
        lic_path = self.tmp / 'lic.json'
        bad_cases = [
            ['--customer', '   ', '--seats', '1', '--edition', 'pro', '--expiry', '2028-01-01T00:00:00Z'],
            ['--customer', 'Acme', '--seats', '0', '--edition', 'pro', '--expiry', '2028-01-01T00:00:00Z'],
            ['--customer', 'Acme', '--seats', '1', '--edition', '', '--expiry', '2028-01-01T00:00:00Z'],
            ['--customer', 'Acme', '--seats', '1', '--edition', 'pro', '--expiry', '2028-01-01T00:00:00'],
            ['--customer', 'Acme', '--seats', '1', '--edition', 'pro', '--expiry', 'not-a-date'],
        ]
        for extra in bad_cases:
            self.assertEqual(
                self._run(['license', 'mint', '--key', str(seed_path), *extra, '--out', str(lic_path)]),
                1,
                msg=f'expected failure for {extra}',
            )
            self.assertFalse(lic_path.exists())
        # Valid write, then overwrite refused without --force, allowed with --force.
        base = [
            'license', 'mint', '--key', str(seed_path),
            '--customer', 'Acme', '--seats', '3', '--edition', 'team',
            '--expiry', '2028-01-01T00:00:00Z', '--out', str(lic_path),
        ]
        self.assertEqual(self._run(base), 0)
        self.assertEqual(self._run(base), 1)
        self.assertEqual(self._run([*base, '--force']), 0)

    def test_mint_rejects_mismatched_pubkey_and_tampered_verify(self):
        seed_a = self.tmp / 'a.seed'
        seed_b = self.tmp / 'b.seed'
        self.assertEqual(self._run(['license', 'keygen', '--out', str(seed_a), '--write-pub']), 0)
        self.assertEqual(self._run(['license', 'keygen', '--out', str(seed_b)]), 0)
        lic_path = self.tmp / 'lic.json'
        # Minting with seed_b when license_key.pub holds seed_a's pubkey must fail closed.
        self.assertEqual(
            self._run([
                'license', 'mint', '--key', str(seed_b),
                '--customer', 'Acme', '--seats', '2', '--edition', 'pro',
                '--expiry', '2028-01-01T00:00:00Z', '--out', str(lic_path),
            ]),
            1,
        )
        # Mint with seed_a, then tamper with seats and verify must fail.
        self.assertEqual(
            self._run([
                'license', 'mint', '--key', str(seed_a),
                '--customer', 'Acme', '--seats', '2', '--edition', 'pro',
                '--expiry', '2028-01-01T00:00:00Z', '--out', str(lic_path),
            ]),
            0,
        )
        tampered = json.loads(lic_path.read_text(encoding='utf-8'))
        tampered['seats'] = 999
        lic_path.write_text(json.dumps(tampered, indent=2, sort_keys=True) + '\n', encoding='utf-8')
        self.assertEqual(
            self._run(['license', 'verify', '--license', str(lic_path), '--now', '2027-01-01T00:00:00Z']),
            1,
        )

    def test_verify_rejects_update_key_as_pub(self):
        seed_a = self.tmp / 'a.seed'
        self.assertEqual(self._run(['license', 'keygen', '--out', str(seed_a), '--write-pub']), 0)
        lic_path = self.tmp / 'lic.json'
        self.assertEqual(
            self._run([
                'license', 'mint', '--key', str(seed_a),
                '--customer', 'Acme', '--seats', '2', '--edition', 'pro',
                '--expiry', '2028-01-01T00:00:00Z', '--out', str(lic_path),
            ]),
            0,
        )
        self.assertEqual(
            self._run([
                'license', 'verify', '--license', str(lic_path),
                '--pub', str(self.upd_pub), '--now', '2027-01-01T00:00:00Z',
            ]),
            1,
        )

    def test_license_subcommand_missing_returns_2(self):
        self.assertEqual(self._run(['license']), 2)

    def test_mint_normalizes_expiry_to_py39_utc_and_rejects_fractional_or_past(self):
        seed_path = self.tmp / 'norm.seed'
        self.assertEqual(self._run(['license', 'keygen', '--out', str(seed_path), '--write-pub']), 0)
        lic_path = self.tmp / 'norm.json'
        # Offset timestamp is normalized to canonical YYYY-MM-DDTHH:MM:SSZ (Python 3.9+ safe).
        self.assertEqual(
            self._run([
                'license', 'mint', '--key', str(seed_path),
                '--customer', 'Acme', '--seats', '4', '--edition', 'pro',
                '--expiry', '2028-01-01T02:00:00+02:00', '--out', str(lic_path),
            ]),
            0,
        )
        data = json.loads(lic_path.read_text(encoding='utf-8'))
        self.assertEqual(data['expiry'], '2028-01-01T00:00:00Z')
        self.assertEqual(
            self._run(['license', 'verify', '--license', str(lic_path), '--now', '2027-12-31T23:59:59Z']),
            0,
        )
        # Compact ISO (3.11+ input) is also normalized to canonical YYYY-MM-DDTHH:MM:SSZ.
        if sys.version_info >= (3, 11):
            lic_compact = self.tmp / 'compact.json'
            self.assertEqual(
                self._run([
                    'license', 'mint', '--key', str(seed_path),
                    '--customer', 'Acme', '--seats', '4', '--edition', 'pro',
                    '--expiry', '20280101T000000Z', '--out', str(lic_compact),
                ]),
                0,
            )
            self.assertEqual(json.loads(lic_compact.read_text(encoding='utf-8'))['expiry'], '2028-01-01T00:00:00Z')
        # Fractional seconds refused.
        lic_frac = self.tmp / 'frac.json'
        self.assertEqual(
            self._run([
                'license', 'mint', '--key', str(seed_path),
                '--customer', 'Acme', '--seats', '4', '--edition', 'pro',
                '--expiry', '2028-01-01T00:00:00.500000Z', '--out', str(lic_frac),
            ]),
            1,
        )
        self.assertFalse(lic_frac.exists())
        # Past expiry refused unless --allow-expired is passed.
        lic_past = self.tmp / 'past.json'
        past_cmd = [
            'license', 'mint', '--key', str(seed_path),
            '--customer', 'Acme', '--seats', '4', '--edition', 'pro',
            '--expiry', '2020-01-01T00:00:00Z', '--out', str(lic_past),
        ]
        self.assertEqual(self._run(past_cmd), 1)
        self.assertFalse(lic_past.exists())
        self.assertEqual(self._run([*past_cmd, '--allow-expired']), 0)
        self.assertTrue(lic_past.is_file())

    def test_verify_parity_missing_update_key_and_whitespace_expiry(self):
        seed_path = self.tmp / 'par.seed'
        self.assertEqual(self._run(['license', 'keygen', '--out', str(seed_path), '--write-pub']), 0)
        lic_path = self.tmp / 'par.json'
        self.assertEqual(
            self._run([
                'license', 'mint', '--key', str(seed_path),
                '--customer', 'Acme', '--seats', '2', '--edition', 'pro',
                '--expiry', '2028-01-01T00:00:00Z', '--out', str(lic_path),
            ]),
            0,
        )
        # Missing update_key.pub fails closed in verify (matches L1 update_key_unavailable).
        missing_upd = self.tmp / 'no_update_key.pub'
        with mock.patch.object(RELEASE, 'LICENSE_PUBKEY_FILE', str(self.lic_pub)), \
             mock.patch.object(RELEASE, 'PUBKEY_FILE', str(missing_upd)):
            self.assertEqual(RELEASE.main(['license', 'verify', '--license', str(lic_path), '--now', '2027-01-01T00:00:00Z']), 1)
        # Expiry with surrounding whitespace is rejected by verify even if signed.
        seed = RELEASE.read_seed(str(seed_path))
        ws_payload = {
            'schema': 1, 'customer': 'Acme', 'edition': 'pro', 'seats': 2,
            'expiry': ' 2028-01-01T00:00:00Z ',
        }
        ws_payload['signature'] = RELEASE.ED.to_hex(
            RELEASE.ED.sign(seed, RELEASE.UU.manifest_signing_bytes(ws_payload))
        )
        ws_path = self.tmp / 'ws.json'
        ws_path.write_text(json.dumps(ws_payload, indent=2, sort_keys=True) + '\n', encoding='utf-8')
        self.assertEqual(
            self._run(['license', 'verify', '--license', str(ws_path), '--now', '2027-01-01T00:00:00Z']),
            1,
        )

    def _rust_cli_binary(self):
        override = os.environ.get('FLEET_WATCH_RUST_BIN_DIR')
        directory = Path(override) if override else REPO / 'rust' / 'target' / 'debug'
        name = 'fleet-watch.exe' if os.name == 'nt' else 'fleet-watch'
        path = directory / name
        if override and not path.is_file():
            raise AssertionError(
                f'FLEET_WATCH_RUST_BIN_DIR is set but required binary is missing: {path}'
            )
        return path if path.is_file() else None

    def test_explicit_bin_dir_fails_closed_when_cli_missing(self):
        missing_dir = self.tmp / 'empty-bins'
        missing_dir.mkdir()
        with mock.patch.dict(os.environ, {'FLEET_WATCH_RUST_BIN_DIR': str(missing_dir)}):
            with self.assertRaisesRegex(AssertionError, 'fleet-watch'):
                self._rust_cli_binary()

    def test_roundtrip_with_l1_license_check_when_present(self):
        binary = self._rust_cli_binary()
        if binary is None:
            self.skipTest('build native CLI to check license interoperability')
        seed_path = self.tmp / 'rt.seed'
        lic_path = self.tmp / 'rt.json'
        self.assertEqual(self._run(['license', 'keygen', '--out', str(seed_path), '--write-pub']), 0)
        self.assertEqual(
            self._run([
                'license', 'mint', '--key', str(seed_path),
                '--customer', 'Acme', '--seats', '5', '--edition', 'team',
                '--expiry', '2028-01-01T02:00:00+02:00', '--out', str(lic_path),
            ]),
            0,
        )
        result = subprocess.run([str(binary), 'license', '--json', '--license-file', str(lic_path),
                                 '--pub-key', str(self.lic_pub), '--update-key', str(self.upd_pub),
                                 '--now', '2027-06-01T00:00:00Z'], capture_output=True, check=True)
        self.assertEqual(json.loads(result.stdout)['mode'], 'licensed')


if __name__ == '__main__':
    unittest.main()
