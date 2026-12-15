"""Write and check the nightly live-lane receipt (provider and Colab smoke runs against real services).

The live lanes cannot run on every pull request, so a release instead requires recent evidence that they
passed on the commit being released. The receipt is one JSON object:

    {"schema_version": 1, "kind": "live_lane_receipt", "timestamp_utc": "2026-12-15T02:10:00Z",
     "head_sha": "<40 or 64 hex>", "max_age_hours": 36,
     "lanes": {"provider": {"status": "passed"}, "colab": {"status": "passed"}},
     "receipt_sha256": "<sha256 of the canonical body>", "signature": "<optional Ed25519, hex>"}

receipt_sha256 covers every other field except signature, so an edited timestamp, head or lane no longer
matches. The hash alone shows the file is intact, not who wrote it: pass public_key to also require an
Ed25519 signature over the same bytes. A release build always requires one (release_gate_problem) unless it
is told to accept an unsigned receipt.

check_live_lane_receipt never raises and fails closed: a missing, unreadable, linked, oversized, malformed,
edited, unsigned (when a key is required), wrong-head, future-dated or stale receipt, and one where a required
lane is absent or did not pass, all return ok False with a bounded reason. A receipt may ask for a shorter
life than the caller allows, never a longer one.

    python -I -X utf8 tools/live_lane_receipt.py check --receipt PATH --head SHA [--pub KEYFILE]
    python -I -X utf8 tools/live_lane_receipt.py write --out PATH --head SHA --lane provider=passed --lane colab=passed
"""
import sys

sys.dont_write_bytecode = True

import argparse
from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
from pathlib import Path
import re
from runpy import run_path as _run_path

# Load the guard by filename so it cannot come from another checkout.
_sibling_imports = _run_path(str(Path(__file__).resolve().parent / "checkout_imports.py"))["sibling_imports"]
with _sibling_imports(globals(), 'receipt_input', 'ed25519'):
    from .receipt_input import (InputError, FULL_SHA, DIGEST, _read_file, _strict_loads)
    from . import ed25519 as ED

SCHEMA_VERSION = 1
RECEIPT_KIND = "live_lane_receipt"
MAX_AGE_HOURS = 36
REQUIRED_LANES = ("provider", "colab")
MAX_RECEIPT_BYTES = 64 * 1024
MAX_LANES = 32
MAX_DETAIL = 500
FUTURE_SKEW = timedelta(minutes=5)
BODY_KEYS = ("schema_version", "kind", "timestamp_utc", "head_sha", "max_age_hours", "lanes")
LANE_STATUS = ("passed", "failed", "skipped")
LANE_KEYS = ("status", "detail", "duration_s", "run_id")
LANE_NAME = re.compile(r"[a-z][a-z0-9_-]{0,39}", re.ASCII)
TIMESTAMP = re.compile(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z", re.ASCII)
SIGNATURE = re.compile(r"[0-9a-f]{128}", re.ASCII)


def _timestamp(value):
    if not isinstance(value, str) or not TIMESTAMP.fullmatch(value):
        raise InputError("invalid_timestamp")
    try:
        return datetime.strptime(value, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
    except ValueError:
        raise InputError("invalid_timestamp") from None


def _now(now):
    if now is None:
        return datetime.now(timezone.utc)
    if not isinstance(now, datetime) or now.utcoffset() is None:
        raise InputError("invalid_clock")
    return now.astimezone(timezone.utc)


def _age_limit(value, code):
    if type(value) is not int or not 1 <= value <= MAX_AGE_HOURS:
        raise InputError(code)
    return value


def _head(value, code):
    if not isinstance(value, str) or not FULL_SHA.fullmatch(value.lower()):
        raise InputError(code)
    return value.lower()


def _lanes(value):
    if not isinstance(value, dict) or not value or len(value) > MAX_LANES:
        raise InputError("invalid_lanes")
    for name, lane in value.items():
        if not LANE_NAME.fullmatch(name) or not isinstance(lane, dict) or "status" not in lane \
                or any(key not in LANE_KEYS for key in lane) or lane["status"] not in LANE_STATUS:
            raise InputError("invalid_lanes")
        for key in ("detail", "run_id"):
            if key in lane and not (isinstance(lane[key], str) and len(lane[key]) <= MAX_DETAIL):
                raise InputError("invalid_lanes")
        seconds = lane.get("duration_s", 0)
        if isinstance(seconds, bool) or not isinstance(seconds, (int, float)) or not 0 <= seconds < 1e9:
            raise InputError("invalid_lanes")
    return value


def canonical_body(receipt):
    """The bytes receipt_sha256 and signature cover: the body fields as compact, key-sorted ASCII JSON."""
    return json.dumps({key: receipt[key] for key in BODY_KEYS}, sort_keys=True, separators=(",", ":"),
                      ensure_ascii=True, allow_nan=False).encode("ascii")


def build_receipt(head_sha, lanes, *, now=None, max_age_hours=MAX_AGE_HOURS, seed=None):
    """A receipt for lanes ({name: status or {"status": ...}}) run on head_sha. InputError on bad input."""
    if not isinstance(lanes, dict):
        raise InputError("invalid_lanes")
    receipt = {
        "schema_version": SCHEMA_VERSION, "kind": RECEIPT_KIND,
        "timestamp_utc": _now(now).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "head_sha": _head(head_sha, "invalid_head_sha"),
        "max_age_hours": _age_limit(max_age_hours, "invalid_max_age_hours"),
        "lanes": _lanes({name: {"status": lane} if isinstance(lane, str) else lane
                         for name, lane in sorted(lanes.items())}),
    }
    body = canonical_body(receipt)
    receipt["receipt_sha256"] = hashlib.sha256(body).hexdigest()
    if seed is not None:
        receipt["signature"] = ED.sign(seed, body).hex()
    return receipt


def write_receipt(path, receipt):
    """Write the receipt next to its final name, then rename it, so a reader never sees half a file."""
    path = Path(path)
    data = (json.dumps(receipt, indent=2, sort_keys=True) + "\n").encode("ascii")
    partial = path.with_name(path.name + ".tmp-%d" % os.getpid())
    # Only a file this call created is removed: when the name is already taken, that file is someone else's.
    created_tmp = False
    try:
        with open(partial, "xb") as stream:
            created_tmp = True
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(partial, path)
        created_tmp = False
    finally:
        if created_tmp and partial.exists():
            partial.unlink()
    return path


def _result(reason=None, **fields):
    result = {"ok": reason is None, "reason": reason, "head_sha": None, "timestamp_utc": None,
              "age_hours": None, "max_age_hours": None, "lanes": None, "signed": False, "receipt_sha256": None}
    result.update(fields)
    return result


def check_live_lane_receipt(receipt_file, *, expect_head, now=None, max_age_hours=MAX_AGE_HOURS,
                            required_lanes=REQUIRED_LANES, public_key=None):
    """Classify one live-lane receipt for expect_head (the full commit being released). Returns a dict whose
    ok is True only for an intact, fresh receipt on that commit with every required lane passed."""
    seen = {}
    try:
        expected = _head(expect_head, "invalid_expected_head")
        limit = _age_limit(max_age_hours, "invalid_max_age_hours")
        clock = _now(now)
        required = tuple(required_lanes)
        if not required or any(not isinstance(name, str) or not LANE_NAME.fullmatch(name) for name in required):
            raise InputError("invalid_required_lanes")
        if public_key is not None and (not isinstance(public_key, (bytes, bytearray))
                                       or len(public_key) != ED.PUBLIC_KEY_LEN):
            raise InputError("invalid_public_key")
        if receipt_file is None or receipt_file == "":
            raise InputError("receipt_missing")
        try:
            data = _read_file(receipt_file, MAX_RECEIPT_BYTES)
        except FileNotFoundError:
            raise InputError("receipt_missing") from None
        except (OSError, ValueError):
            raise InputError("receipt_unreadable") from None
        try:
            doc = _strict_loads(data)
        except (ValueError, RecursionError):
            raise InputError("receipt_malformed") from None
        allowed = (*BODY_KEYS, "receipt_sha256", "signature")
        if not isinstance(doc, dict) or any(key not in allowed for key in doc) \
                or any(key not in doc for key in (*BODY_KEYS, "receipt_sha256")):
            raise InputError("receipt_malformed")
        if type(doc["schema_version"]) is not int or doc["schema_version"] != SCHEMA_VERSION \
                or doc["kind"] != RECEIPT_KIND:
            raise InputError("unsupported_receipt")
        stamp = _timestamp(doc["timestamp_utc"])
        head = _head(doc["head_sha"], "invalid_head_sha")
        if head != doc["head_sha"]:
            raise InputError("invalid_head_sha")
        own_limit = _age_limit(doc["max_age_hours"], "invalid_max_age_hours")
        lanes = _lanes(doc["lanes"])
        digest = doc["receipt_sha256"]
        if not isinstance(digest, str) or not DIGEST.fullmatch(digest):
            raise InputError("receipt_malformed")
        body = canonical_body(doc)
        if hashlib.sha256(body).hexdigest() != digest:
            raise InputError("receipt_hash_mismatch")
        seen.update(head_sha=head, timestamp_utc=doc["timestamp_utc"], receipt_sha256=digest,
                    lanes={name: lane["status"] for name, lane in lanes.items()})
        signature = doc.get("signature")
        if "signature" in doc and not (isinstance(signature, str) and SIGNATURE.fullmatch(signature)):
            raise InputError("invalid_signature")
        if public_key is not None:
            if signature is None:
                raise InputError("receipt_unsigned")
            if not ED.verify(bytes(public_key), body, bytes.fromhex(signature)):
                raise InputError("invalid_signature")
            seen["signed"] = True
        if head != expected:
            raise InputError("head_mismatch")
        age = clock - stamp
        effective = min(limit, own_limit)
        seen.update(age_hours=round(age.total_seconds() / 3600, 3), max_age_hours=effective)
        if age < -FUTURE_SKEW:
            raise InputError("receipt_from_future")
        if age > timedelta(hours=effective):
            raise InputError("receipt_stale")
        for name in required:
            if name not in lanes:
                raise InputError("lane_missing:" + name)
            if lanes[name]["status"] != "passed":
                raise InputError("lane_not_passed:" + name)
    except InputError as error:
        return _result(error.args[0], **seen)
    return _result(**seen)


def live_lane_problem(receipt_file, expect_head, **options):
    """None when the receipt allows a release of expect_head, otherwise one line saying why not."""
    result = check_live_lane_receipt(receipt_file, expect_head=expect_head, **options)
    if result["ok"]:
        return None
    detail = ""
    if result["age_hours"] is not None and result["reason"] == "receipt_stale":
        detail = " (%.1f h old, limit %d h)" % (result["age_hours"], result["max_age_hours"])
    elif result["reason"] == "head_mismatch":
        detail = " (receipt is for %s)" % result["head_sha"][:12]
    return "live-lane receipt refused: %s%s; rerun the nightly provider/Colab lanes on %s" % (
        result["reason"], detail, str(expect_head)[:12])


def _read_public_key(path):
    return ED.from_hex(_read_file(path, 4096).decode("ascii"), ED.PUBLIC_KEY_LEN)


def release_gate_problem(receipt_file, expect_head, *, pubkey_file=None, trusted_pubkey_file=None,
                         allow_unsigned=False, **options):
    """What stops a release build of expect_head, or None. receipt_file None means the build did not ask for
    the gate; an empty path is a missing receipt. The signature is checked against pubkey_file, or against
    trusted_pubkey_file when that file exists. With neither, only allow_unsigned lets a receipt through, since
    anyone can recompute the hash of an edited one; allow_unsigned never overrides a key."""
    refused = "live-lane receipt refused: "
    if receipt_file is None:
        if pubkey_file is not None or allow_unsigned:
            return refused + "--live-lane-pubkey and --allow-unsigned-live-lane-receipt need --live-lane-receipt"
        return None
    key_file = pubkey_file
    if key_file is None and trusted_pubkey_file is not None and os.path.lexists(trusted_pubkey_file):
        key_file = trusted_pubkey_file
    if key_file is None:
        if not allow_unsigned:
            return refused + ("no public key to verify its signature; pass --live-lane-pubkey KEYFILE, or "
                              "--allow-unsigned-live-lane-receipt to accept a receipt nobody signed")
        return live_lane_problem(receipt_file, expect_head, **options)
    if allow_unsigned:
        return refused + "--allow-unsigned-live-lane-receipt cannot be used with the public key %s" % key_file
    try:
        key = _read_public_key(key_file)
    except (InputError, OSError, ValueError):
        return refused + "public key %s is missing, linked or not a hex Ed25519 key" % key_file
    return live_lane_problem(receipt_file, expect_head, public_key=key, **options)


def main(argv=None):
    ap = argparse.ArgumentParser(description="Write or check the nightly live-lane receipt.")
    sub = ap.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("check", help="exit 0 only for a fresh, intact receipt on --head")
    c.add_argument("--receipt", required=True)
    c.add_argument("--head", required=True, help="full commit SHA being released")
    c.add_argument("--max-age-hours", type=int, default=MAX_AGE_HOURS)
    c.add_argument("--lane", action="append", help="required lane (repeatable; default provider and colab)")
    c.add_argument("--pub", help="hex Ed25519 public key file; when given the receipt must be signed by it")
    w = sub.add_parser("write", help="write a receipt for lanes that just ran")
    w.add_argument("--out", required=True)
    w.add_argument("--head", required=True)
    w.add_argument("--lane", action="append", required=True, metavar="NAME=STATUS")
    w.add_argument("--max-age-hours", type=int, default=MAX_AGE_HOURS)
    w.add_argument("--key", help="hex Ed25519 seed file to sign with")
    a = ap.parse_args(argv)
    try:
        if a.cmd == "write":
            lanes = dict(item.partition("=")[::2] for item in a.lane)
            seed = None
            if a.key:
                with open(a.key, encoding="ascii") as stream:
                    seed = ED.from_hex(stream.read(4096), ED.SEED_LEN)
            receipt = build_receipt(a.head, lanes, max_age_hours=a.max_age_hours, seed=seed)
            write_receipt(a.out, receipt)
            print(json.dumps({"ok": True, "receipt_sha256": receipt["receipt_sha256"]}, sort_keys=True))
            return 0
        key = _read_public_key(a.pub) if a.pub else None
    except InputError as error:
        print(json.dumps({"ok": False, "reason": error.args[0]}, sort_keys=True))
        return 1
    except (OSError, ValueError) as error:
        print("live_lane_receipt: %s" % error, file=sys.stderr)
        return 2
    result = check_live_lane_receipt(a.receipt, expect_head=a.head, max_age_hours=a.max_age_hours,
                                     required_lanes=tuple(a.lane or REQUIRED_LANES), public_key=key)
    print(json.dumps(result, sort_keys=True))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
