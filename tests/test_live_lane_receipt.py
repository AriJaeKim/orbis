"""Tests for the nightly live-lane receipt and its release gate."""

import contextlib
from datetime import datetime, timedelta, timezone
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "tools" / "live_lane_receipt.py"


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


lane = load("live_lane_receipt", SCRIPT)
release = load("release", ROOT / "tools" / "release.py")

HEAD = "a" * 40
OTHER = "b" * 40
NOW = datetime(2026, 12, 15, 12, 0, 0, tzinfo=timezone.utc)
SEED = bytes(range(32))
PASSED = {"provider": "passed", "colab": "passed"}
UNSIGNED = "--allow-unsigned-live-lane-receipt"


class ReceiptCase(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path = Path(self.tmp.name) / "live-lane.json"

    def receipt(self, age_hours=1, lanes=None, head=HEAD, **options):
        return lane.build_receipt(head, PASSED if lanes is None else lanes,
                                  now=NOW - timedelta(hours=age_hours), **options)

    def save(self, receipt):
        self.path.write_text(json.dumps(receipt), encoding="utf-8")
        return self.path

    def resealed(self, receipt, **changes):
        """An edited receipt whose hash was recomputed, as its writer could have produced it."""
        receipt = {**receipt, **changes}
        receipt["receipt_sha256"] = hashlib.sha256(lane.canonical_body(receipt)).hexdigest()
        return receipt

    def check(self, receipt=None, **options):
        if receipt is not None:
            self.save(receipt)
        options.setdefault("expect_head", HEAD)
        options.setdefault("now", NOW)
        return lane.check_live_lane_receipt(self.path, **options)

    def reason(self, receipt=None, **options):
        result = self.check(receipt, **options)
        self.assertFalse(result["ok"])
        return result["reason"]


class FreshReceipt(ReceiptCase):
    def test_fresh_receipt_passes(self):
        receipt = self.receipt()
        result = self.check(receipt)
        self.assertEqual(result, {
            "ok": True, "reason": None, "head_sha": HEAD, "timestamp_utc": "2026-12-15T11:00:00Z",
            "age_hours": 1.0, "max_age_hours": 36, "lanes": {"colab": "passed", "provider": "passed"},
            "signed": False, "receipt_sha256": receipt["receipt_sha256"]})

    def test_receipt_shape_matches_the_documented_format(self):
        receipt = self.receipt()
        self.assertEqual(sorted(receipt), sorted((*lane.BODY_KEYS, "receipt_sha256")))
        self.assertEqual((receipt["schema_version"], receipt["kind"], receipt["max_age_hours"]),
                         (1, "live_lane_receipt", 36))
        self.assertEqual(receipt["lanes"], {"colab": {"status": "passed"}, "provider": {"status": "passed"}})

    def test_written_receipt_round_trips(self):
        written = lane.write_receipt(self.path, self.receipt())
        self.assertEqual(written, self.path)
        self.assertEqual(os.listdir(self.tmp.name), ["live-lane.json"])
        self.assertTrue(self.check()["ok"])

    def test_a_taken_temporary_name_is_left_alone(self):
        taken = self.path.with_name(self.path.name + ".tmp-%d" % os.getpid())
        taken.write_bytes(b"someone else's file")
        with self.assertRaises(FileExistsError):
            lane.write_receipt(self.path, self.receipt())
        self.assertEqual(taken.read_bytes(), b"someone else's file")
        self.assertFalse(self.path.exists())

    def test_a_failed_write_removes_only_its_own_temporary_file(self):
        with patch.object(lane.os, "replace", side_effect=OSError("disk")), self.assertRaises(OSError):
            lane.write_receipt(self.path, self.receipt())
        self.assertEqual(os.listdir(self.tmp.name), [])

    def test_exactly_at_the_limit_passes_and_one_second_over_is_stale(self):
        receipt = self.receipt(age_hours=36)
        self.assertTrue(self.check(receipt)["ok"])
        self.assertEqual(self.reason(now=NOW + timedelta(seconds=1)), "receipt_stale")

    def test_extra_lanes_and_lane_details_are_allowed(self):
        lanes = {"provider": {"status": "passed", "duration_s": 41.5, "run_id": "nightly-1", "detail": "3 models"},
                 "colab": "passed", "mesh": "skipped"}
        result = self.check(self.receipt(lanes=lanes))
        self.assertTrue(result["ok"])
        self.assertEqual(result["lanes"]["mesh"], "skipped")

    def test_uppercase_expected_head_matches(self):
        self.assertTrue(self.check(self.receipt(), expect_head=HEAD.upper())["ok"])

    def test_sha256_heads_are_supported(self):
        head = "c" * 64
        self.assertTrue(self.check(self.receipt(head=head), expect_head=head)["ok"])


class FailClosed(ReceiptCase):
    def test_missing_receipt(self):
        self.assertEqual(self.reason(), "receipt_missing")
        for absent in (None, ""):
            with self.subTest(absent=absent):
                result = lane.check_live_lane_receipt(absent, expect_head=HEAD, now=NOW)
                self.assertEqual((result["ok"], result["reason"]), (False, "receipt_missing"))

    def test_missing_folder(self):
        result = lane.check_live_lane_receipt(Path(self.tmp.name) / "absent" / "r.json", expect_head=HEAD, now=NOW)
        self.assertEqual(result["reason"], "receipt_missing")

    def test_directory_instead_of_file(self):
        result = lane.check_live_lane_receipt(self.tmp.name, expect_head=HEAD, now=NOW)
        self.assertFalse(result["ok"])
        self.assertIn(result["reason"], ("unsafe_file", "receipt_unreadable"))

    def test_stale_receipt(self):
        result = self.check(self.receipt(age_hours=37))
        self.assertEqual((result["ok"], result["reason"]), (False, "receipt_stale"))
        self.assertEqual((result["age_hours"], result["max_age_hours"]), (37.0, 36))

    def test_caller_may_shorten_the_window(self):
        self.assertEqual(self.reason(self.receipt(age_hours=13), max_age_hours=12), "receipt_stale")
        self.assertTrue(self.check(max_age_hours=14)["ok"])

    def test_receipt_may_shorten_but_not_lengthen_the_window(self):
        self.assertEqual(self.reason(self.receipt(age_hours=7, max_age_hours=6)), "receipt_stale")
        long_lived = self.resealed(self.receipt(), max_age_hours=720)
        self.assertEqual(self.reason(long_lived), "invalid_max_age_hours")
        for value in (0, -1, 36.0, True, "36", None):
            with self.subTest(value=value):
                self.assertEqual(self.reason(self.resealed(self.receipt(), max_age_hours=value)),
                                 "invalid_max_age_hours")

    def test_caller_window_is_bounded(self):
        self.save(self.receipt())
        for value in (0, 37, 36.0, True, None, float("nan")):
            with self.subTest(value=value):
                self.assertEqual(self.reason(max_age_hours=value), "invalid_max_age_hours")

    def test_future_receipt(self):
        self.assertTrue(self.check(self.receipt(age_hours=-0.05))["ok"])
        self.assertEqual(self.reason(self.receipt(age_hours=-1)), "receipt_from_future")

    def test_head_mismatch(self):
        result = self.check(self.receipt(), expect_head=OTHER)
        self.assertEqual((result["ok"], result["reason"], result["head_sha"]), (False, "head_mismatch", HEAD))

    def test_abbreviated_or_invalid_expected_head(self):
        self.save(self.receipt())
        for head in (HEAD[:12], "", None, "g" * 40, 5):
            with self.subTest(head=head):
                self.assertEqual(self.reason(expect_head=head), "invalid_expected_head")

    def test_edited_fields_break_the_hash(self):
        receipt = self.receipt(age_hours=40)
        fresh = (NOW - timedelta(hours=1)).strftime("%Y-%m-%dT%H:%M:%SZ")
        for changes in ({"timestamp_utc": fresh}, {"head_sha": OTHER},
                        {"lanes": {"provider": {"status": "passed"}, "colab": {"status": "passed"},
                                   "extra": {"status": "passed"}}}):
            with self.subTest(changes=changes):
                self.assertEqual(self.reason({**receipt, **changes}, expect_head=changes.get("head_sha", HEAD)),
                                 "receipt_hash_mismatch")

    def test_failed_lane_edited_to_passed_breaks_the_hash(self):
        receipt = self.receipt(lanes={"provider": "failed", "colab": "passed"})
        receipt["lanes"]["provider"]["status"] = "passed"
        self.assertEqual(self.reason(receipt), "receipt_hash_mismatch")

    def test_required_lane_missing_or_not_passed(self):
        self.assertEqual(self.reason(self.receipt(lanes={"provider": "passed"})), "lane_missing:colab")
        self.assertEqual(self.reason(self.receipt(lanes={"colab": "passed"})), "lane_missing:provider")
        for status in ("failed", "skipped"):
            with self.subTest(status=status):
                self.assertEqual(self.reason(self.receipt(lanes={"provider": "passed", "colab": status})),
                                 "lane_not_passed:colab")

    def test_custom_required_lanes(self):
        self.save(self.receipt())
        self.assertTrue(self.check(required_lanes=("provider",))["ok"])
        self.assertEqual(self.reason(required_lanes=("provider", "mesh")), "lane_missing:mesh")
        for lanes in ((), ("Provider",), (7,)):
            with self.subTest(lanes=lanes):
                self.assertEqual(self.reason(required_lanes=lanes), "invalid_required_lanes")

    def test_malformed_files(self):
        for text in ("", "{", "[]", "null", '"receipt"', "{}", '{"schema_version": NaN}', "￾"):
            with self.subTest(text=text):
                self.path.write_text(text, encoding="utf-8")
                self.assertEqual(self.reason(), "receipt_malformed")
        self.path.write_bytes(b"\xff\xfe\x00")
        self.assertEqual(self.reason(), "receipt_malformed")

    def test_duplicate_keys_are_malformed(self):
        text = json.dumps(self.receipt())
        self.path.write_text(text[:-1] + ', "head_sha": "%s"}' % OTHER, encoding="utf-8")
        self.assertEqual(self.reason(), "receipt_malformed")

    def test_missing_and_unknown_fields(self):
        receipt = self.receipt()
        for key in receipt:
            with self.subTest(missing=key):
                self.assertEqual(self.reason({k: v for k, v in receipt.items() if k != key}), "receipt_malformed")
        self.assertEqual(self.reason({**receipt, "note": "trust me"}), "receipt_malformed")

    def test_wrong_kind_or_version(self):
        for changes in ({"schema_version": 2}, {"schema_version": True}, {"schema_version": 1.0},
                        {"kind": "gate_receipt"}):
            with self.subTest(changes=changes):
                self.assertEqual(self.reason(self.resealed(self.receipt(), **changes)), "unsupported_receipt")

    def test_bad_timestamps(self):
        for value in ("2026-12-15T11:00:00+00:00", "2026-12-15 11:00:00Z", "2026-12-15T11:00:00.5Z",
                      "2026-13-15T11:00:00Z", "2026-12-15T25:00:00Z", 1800000000, None, ""):
            with self.subTest(value=value):
                self.assertEqual(self.reason(self.resealed(self.receipt(), timestamp_utc=value)),
                                 "invalid_timestamp")

    def test_bad_head_in_receipt(self):
        for value in (HEAD[:12], HEAD.upper(), "z" * 40, 7, None):
            with self.subTest(value=value):
                self.assertEqual(self.reason(self.resealed(self.receipt(), head_sha=value)), "invalid_head_sha")

    def test_bad_lanes(self):
        for lanes in ({}, [], None, {"provider": "passed"}, {"provider": {}}, {"provider": {"status": "green"}},
                      {"Provider": {"status": "passed"}}, {"provider": {"status": "passed", "secret": "x"}},
                      {"provider": {"status": "passed", "duration_s": -1}},
                      {"provider": {"status": "passed", "duration_s": True}},
                      {"provider": {"status": "passed", "detail": "x" * 501}}):
            with self.subTest(lanes=lanes):
                self.assertEqual(self.reason(self.resealed(self.receipt(), lanes=lanes)), "invalid_lanes")

    def test_bad_digest_field(self):
        for value in ("", "abc", "A" * 64, 5, None):
            with self.subTest(value=value):
                self.assertEqual(self.reason({**self.receipt(), "receipt_sha256": value}), "receipt_malformed")

    def test_oversized_receipt(self):
        self.path.write_text(" " * (lane.MAX_RECEIPT_BYTES + 1), encoding="utf-8")
        self.assertEqual(self.reason(), "receipt_too_large")

    def test_naive_or_invalid_clock(self):
        self.save(self.receipt())
        for now in (NOW.replace(tzinfo=None), "2026-12-15", 1800000000):
            with self.subTest(now=now):
                self.assertEqual(self.reason(now=now), "invalid_clock")

    def test_default_clock_is_the_real_utc_time(self):
        self.save(lane.build_receipt(HEAD, PASSED))
        self.assertTrue(lane.check_live_lane_receipt(self.path, expect_head=HEAD)["ok"])
        self.save(lane.build_receipt(HEAD, PASSED, now=datetime.now(timezone.utc) - timedelta(hours=37)))
        self.assertEqual(lane.check_live_lane_receipt(self.path, expect_head=HEAD)["reason"], "receipt_stale")

    def test_other_timezones_compare_as_utc(self):
        receipt = self.receipt(age_hours=35)
        tokyo = NOW.astimezone(timezone(timedelta(hours=9)))
        self.assertTrue(self.check(receipt, now=tokyo)["ok"])

    @unittest.skipUnless(hasattr(os, "symlink"), "needs symlinks")
    def test_linked_receipt_is_refused(self):
        target = Path(self.tmp.name) / "real.json"
        target.write_text(json.dumps(self.receipt()), encoding="utf-8")
        try:
            os.symlink(target, self.path)
        except OSError:
            self.skipTest("symlinks are not permitted here")
        self.assertEqual(self.reason(), "unsafe_file")

    def test_build_rejects_bad_input(self):
        for args, kwargs, code in (((HEAD[:10], PASSED), {}, "invalid_head_sha"),
                                   ((HEAD, {}), {}, "invalid_lanes"),
                                   ((HEAD, ["provider"]), {}, "invalid_lanes"),
                                   ((HEAD, {"provider": "green"}), {}, "invalid_lanes"),
                                   ((HEAD, PASSED), {"max_age_hours": 48}, "invalid_max_age_hours"),
                                   ((HEAD, PASSED), {"now": datetime(2026, 1, 1)}, "invalid_clock")):
            with self.subTest(code=code, args=args):
                with self.assertRaises(lane.InputError) as caught:
                    lane.build_receipt(*args, **kwargs)
                self.assertEqual(caught.exception.args[0], code)


class SignedReceipt(ReceiptCase):
    def setUp(self):
        super().setUp()
        self.pub = lane.ED.public_key(SEED)

    def test_signed_receipt_verifies(self):
        result = self.check(self.receipt(seed=SEED), public_key=self.pub)
        self.assertEqual((result["ok"], result["signed"]), (True, True))

    def test_signature_is_not_trusted_without_a_key(self):
        result = self.check(self.receipt(seed=SEED))
        self.assertEqual((result["ok"], result["signed"]), (True, False))

    def test_unsigned_receipt_is_refused_when_a_key_is_required(self):
        self.assertEqual(self.reason(self.receipt(), public_key=self.pub), "receipt_unsigned")

    def test_wrong_key_is_refused(self):
        other = lane.ED.public_key(bytes(range(1, 33)))
        self.assertEqual(self.reason(self.receipt(seed=SEED), public_key=other), "invalid_signature")

    def test_resealed_edit_keeps_its_hash_but_loses_its_signature(self):
        stale = self.receipt(age_hours=40, seed=SEED)
        fresh = (NOW - timedelta(hours=1)).strftime("%Y-%m-%dT%H:%M:%SZ")
        forged = self.resealed(stale, timestamp_utc=fresh)
        self.assertTrue(self.check(forged)["ok"])
        self.assertEqual(self.reason(public_key=self.pub), "invalid_signature")

    def test_malformed_signature_or_key(self):
        receipt = self.receipt(seed=SEED)
        for value in ("", "zz", receipt["signature"].upper(), 5, None):
            with self.subTest(value=value):
                self.assertEqual(self.reason({**receipt, "signature": value}), "invalid_signature")
        self.save(receipt)
        for key in (b"short", "a" * 32, 7):
            with self.subTest(key=key):
                self.assertEqual(self.reason(public_key=key), "invalid_public_key")


class ReleaseGate(ReceiptCase):
    def test_problem_is_none_for_a_fresh_receipt(self):
        self.save(self.receipt())
        self.assertIsNone(lane.live_lane_problem(self.path, HEAD, now=NOW))

    def test_problem_names_the_reason(self):
        missing = lane.live_lane_problem(self.path, HEAD, now=NOW)
        self.assertIn("receipt_missing", missing)
        self.assertIn(HEAD[:12], missing)
        self.save(self.receipt(age_hours=50))
        self.assertIn("receipt_stale (50.0 h old, limit 36 h)", lane.live_lane_problem(self.path, HEAD, now=NOW))
        self.assertIn("head_mismatch (receipt is for %s)" % HEAD[:12],
                      lane.live_lane_problem(self.path, OTHER, now=NOW))
        self.assertIn("invalid_expected_head", lane.live_lane_problem(self.path, None, now=NOW))

    def build(self, *extra):
        stdout, stderr = io.StringIO(), io.StringIO()
        marker = release.Stop("reached the signing key")
        with patch.object(release, "check_release"), \
                patch.object(release, "read_seed", side_effect=marker), \
                contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            code = release.main(["build", "--version", "1.0.0", "--key", "unused.seed", "--artifacts",
                                 self.tmp.name, "--commit", HEAD, "--out", self.tmp.name, *extra])
        return code, stdout.getvalue() + stderr.getvalue()

    def refused(self, reason, *extra):
        code, log = self.build(*extra)
        self.assertEqual(code, 1)
        self.assertIn("live-lane receipt refused: " + reason, log)
        self.assertNotIn("reached the signing key", log)

    def passed(self, *extra):
        code, log = self.build(*extra)
        self.assertEqual(code, 1)
        self.assertNotIn("live-lane", log)
        self.assertIn("reached the signing key", log)

    def key_file(self, seed=SEED, name="lane.pub"):
        path = Path(self.tmp.name) / name
        path.write_text(lane.ED.public_key(seed).hex() + "\n", encoding="ascii")
        return str(path)

    def test_release_build_stops_on_a_missing_receipt(self):
        self.refused("receipt_missing", "--live-lane-receipt", str(self.path), UNSIGNED)
        self.refused("receipt_missing", "--live-lane-receipt", str(self.path), "--live-lane-pubkey", self.key_file())

    def test_release_build_treats_an_empty_receipt_path_as_missing(self):
        self.refused("receipt_missing", "--live-lane-receipt", "", UNSIGNED)
        self.refused("receipt_missing", "--live-lane-receipt=", "--live-lane-pubkey", self.key_file())
        self.refused("no public key", "--live-lane-receipt", "")

    def test_release_build_stops_on_a_stale_or_wrong_head_receipt(self):
        self.save(lane.build_receipt(HEAD, PASSED, now=datetime.now(timezone.utc) - timedelta(hours=37)))
        self.refused("receipt_stale", "--live-lane-receipt", str(self.path), UNSIGNED)
        self.save(lane.build_receipt(OTHER, PASSED))
        self.refused("head_mismatch", "--live-lane-receipt", str(self.path), UNSIGNED)

    def test_release_build_continues_past_a_fresh_receipt(self):
        self.save(lane.build_receipt(HEAD, PASSED))
        self.passed("--live-lane-receipt", str(self.path), UNSIGNED)

    def test_release_build_refuses_an_unverified_receipt_unless_told_to_accept_it(self):
        self.save(lane.build_receipt(HEAD, PASSED, seed=SEED))
        self.refused("no public key to verify its signature", "--live-lane-receipt", str(self.path))

    def test_release_build_verifies_the_signature_with_the_given_key(self):
        receipt, key = ["--live-lane-receipt", str(self.path)], ["--live-lane-pubkey", self.key_file()]
        stale = lane.build_receipt(HEAD, PASSED, now=datetime.now(timezone.utc) - timedelta(hours=40), seed=SEED)
        self.save(lane.build_receipt(HEAD, PASSED, seed=SEED))
        self.passed(*receipt, *key)
        self.refused("invalid_signature", *receipt, "--live-lane-pubkey", self.key_file(bytes(range(1, 33)), "b.pub"))
        self.refused("--allow-unsigned-live-lane-receipt cannot be used with the public key", *receipt, *key, UNSIGNED)
        self.save(lane.build_receipt(HEAD, PASSED))
        self.refused("receipt_unsigned", *receipt, *key)
        # A stale receipt re-dated by someone without the seed: the hash is right, the signature is not.
        self.save(self.resealed(stale, timestamp_utc=lane.build_receipt(HEAD, PASSED)["timestamp_utc"]))
        self.passed(*receipt, UNSIGNED)
        self.refused("invalid_signature", *receipt, *key)

    def test_release_build_uses_the_configured_key_by_default(self):
        receipt = ["--live-lane-receipt", str(self.path)]
        with patch.object(release, "LIVE_LANE_PUBKEY_FILE", self.key_file()):
            self.save(lane.build_receipt(HEAD, PASSED))
            self.refused("receipt_unsigned", *receipt)
            self.refused("--allow-unsigned-live-lane-receipt cannot be used with the public key", *receipt, UNSIGNED)
            self.save(lane.build_receipt(HEAD, PASSED, seed=SEED))
            self.passed(*receipt)
            self.refused("invalid_signature", *receipt, "--live-lane-pubkey", self.key_file(bytes(32), "b.pub"))
        self.assertFalse(os.path.lexists(release.LIVE_LANE_PUBKEY_FILE), "no key is configured in this checkout")

    def test_release_build_refuses_an_unusable_key_or_options_without_a_receipt(self):
        self.save(lane.build_receipt(HEAD, PASSED, seed=SEED))
        for key in ("", str(self.path), str(Path(self.tmp.name) / "absent.pub"), self.tmp.name):
            with self.subTest(key=key):
                self.refused("public key", "--live-lane-receipt", str(self.path), "--live-lane-pubkey", key)
        self.refused("--live-lane-pubkey and", "--live-lane-pubkey", self.key_file())
        self.refused("--live-lane-pubkey and", UNSIGNED)

    def test_release_build_without_the_flag_is_unchanged(self):
        code, log = self.build()
        self.assertNotIn("live-lane", log)
        self.assertIn("reached the signing key", log)


class CommandLine(ReceiptCase):
    def run_cli(self, *args):
        return subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", str(SCRIPT), *args],
                              capture_output=True, text=True, encoding="utf-8", timeout=120)

    def test_write_then_check(self):
        seed, pub = Path(self.tmp.name) / "lane.seed", Path(self.tmp.name) / "lane.pub"
        seed.write_text(SEED.hex(), encoding="ascii")
        pub.write_text(lane.ED.public_key(SEED).hex() + "\n", encoding="ascii")
        wrote = self.run_cli("write", "--out", str(self.path), "--head", HEAD, "--lane", "provider=passed",
                             "--lane", "colab=passed", "--key", str(seed))
        self.assertEqual(wrote.returncode, 0, wrote.stderr)
        ok = self.run_cli("check", "--receipt", str(self.path), "--head", HEAD, "--pub", str(pub))
        self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
        self.assertEqual((json.loads(ok.stdout)["ok"], json.loads(ok.stdout)["signed"]), (True, True))
        wrong = self.run_cli("check", "--receipt", str(self.path), "--head", OTHER)
        self.assertEqual(wrong.returncode, 1)
        self.assertEqual(json.loads(wrong.stdout)["reason"], "head_mismatch")
        lanes = self.run_cli("check", "--receipt", str(self.path), "--head", HEAD, "--lane", "mesh")
        self.assertEqual(json.loads(lanes.stdout)["reason"], "lane_missing:mesh")

    def test_bad_arguments(self):
        missing = self.run_cli("check", "--receipt", str(self.path), "--head", HEAD)
        self.assertEqual((missing.returncode, json.loads(missing.stdout)["reason"]), (1, "receipt_missing"))
        bad = self.run_cli("write", "--out", str(self.path), "--head", "short", "--lane", "provider=passed")
        self.assertEqual((bad.returncode, json.loads(bad.stdout)["reason"]), (1, "invalid_head_sha"))
        self.assertFalse(self.path.exists())
        self.assertEqual(self.run_cli("check", "--receipt", str(self.path), "--head", HEAD,
                                      "--pub", str(self.path)).returncode, 2)


if __name__ == "__main__":
    unittest.main()
