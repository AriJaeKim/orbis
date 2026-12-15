"""Check docs/wiring_waivers.json: every wiring waiver names an owner and an issue, and expires.

A waiver lets one unwired surface ship for a bounded time. The file fails closed when it is missing or
malformed, when a waiver lacks a required field, when it expires today or earlier (UTC), or when it expires
more than max_waiver_days from today. A waiver within warn_before_days of expiry passes with a structured
warning, which report() prints and warn_expiring() raises as a WaiverExpiringWarning so a test run shows it.
max_waiver_days in the file may lower the term but never raise it above MAX_WAIVER_DAYS.

    python -I -X utf8 -m tools.check_wiring_waivers [--file PATH] [--today YYYY-MM-DD] [--json]

Exit 0 when every waiver is valid, 1 otherwise. Warnings and errors are one JSON object per line on stderr.
"""
import sys

sys.dont_write_bytecode = True

import argparse
from datetime import date, datetime, timezone
import json
from pathlib import Path
import re
import warnings

SCHEMA_VERSION = 1
MAX_WAIVER_DAYS = 60
DEFAULT_WARN_BEFORE_DAYS = 7
MAX_FILE_BYTES = 256 * 1024
MAX_WAIVERS = 200
MAX_TEXT = 500
DEFAULT_FILE = Path(__file__).resolve().parents[1] / "docs" / "wiring_waivers.json"
TOP_KEYS = ("schema_version", "max_waiver_days", "warn_before_days", "waivers")
WAIVER_KEYS = ("id", "surface", "owner", "issue", "reason", "expires_at")
ID = re.compile(r"[a-z0-9][a-z0-9._-]{0,79}", re.ASCII)
DATE = re.compile(r"\d{4}-\d{2}-\d{2}", re.ASCII)
# An issue is a tracker reference someone can open: #12, owner/repo#12 or an https link.
ISSUE = re.compile(r"(?:[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)?#[1-9]\d{0,8}|https://[^\s]{4,300}", re.ASCII)


class WaiverExpiringWarning(UserWarning):
    """A wiring waiver is within warn_before_days of its expiry."""


def _unique(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate key")
        result[key] = value
    return result


def _reject(_value):
    raise ValueError("nonfinite number")


def _finding(code, waiver_id=None, **details):
    row = {"code": code}
    if waiver_id is not None:
        row["id"] = waiver_id
    row.update(details)
    return row


def _whole(value, low, high):
    return type(value) is int and low <= value <= high


def _text(value):
    return isinstance(value, str) and bool(value.strip()) and value == value.strip() and len(value) <= MAX_TEXT \
        and not any(ord(ch) < 32 or ord(ch) == 127 for ch in value)


def _expiry(value):
    if not isinstance(value, str) or not DATE.fullmatch(value):
        return None
    try:
        return date.fromisoformat(value)
    except ValueError:
        return None


def utc_today():
    return datetime.now(timezone.utc).date()


def check_document(doc, today=None):
    """Validate a parsed waiver document. Returns {"ok", "errors", "warnings", "active"}; never raises."""
    today = utc_today() if today is None else today
    errors, warnings = [], []
    result = {"ok": False, "errors": errors, "warnings": warnings, "active": 0}
    if not isinstance(doc, dict):
        errors.append(_finding("invalid_document"))
        return result
    missing = [key for key in TOP_KEYS if key not in doc]
    unknown = sorted(str(key) for key in doc if key not in TOP_KEYS)
    if missing or unknown:
        errors.append(_finding("invalid_document", missing=missing, unknown=unknown))
        return result
    if type(doc["schema_version"]) is not int or doc["schema_version"] != SCHEMA_VERSION:
        errors.append(_finding("unsupported_schema_version"))
        return result
    max_days = doc["max_waiver_days"]
    if not _whole(max_days, 1, MAX_WAIVER_DAYS):
        errors.append(_finding("invalid_max_waiver_days", limit=MAX_WAIVER_DAYS))
        return result
    warn_days = doc["warn_before_days"]
    if not _whole(warn_days, 0, max_days):
        errors.append(_finding("invalid_warn_before_days"))
        return result
    waivers = doc["waivers"]
    if not isinstance(waivers, list) or len(waivers) > MAX_WAIVERS:
        errors.append(_finding("invalid_waivers"))
        return result
    seen = set()
    for index, waiver in enumerate(waivers):
        if not isinstance(waiver, dict):
            errors.append(_finding("invalid_waiver", index=index))
            continue
        raw_id = waiver.get("id")
        waiver_id = raw_id if isinstance(raw_id, str) and ID.fullmatch(raw_id) else None
        label = waiver_id if waiver_id is not None else "#%d" % index
        before = len(errors)
        unknown = sorted(str(key) for key in waiver if key not in WAIVER_KEYS)
        if unknown:
            errors.append(_finding("unknown_field", label, fields=unknown))
        for key in WAIVER_KEYS:
            if key not in waiver or waiver[key] is None or waiver[key] == "":
                errors.append(_finding("missing_" + key, label))
        if "id" in waiver and raw_id not in (None, "") and waiver_id is None:
            errors.append(_finding("invalid_id", label))
        elif waiver_id is not None and waiver_id in seen:
            errors.append(_finding("duplicate_id", label))
        seen.add(waiver_id)
        for key in ("surface", "owner", "reason"):
            if waiver.get(key) not in (None, "") and not _text(waiver[key]):
                errors.append(_finding("invalid_" + key, label))
        issue = waiver.get("issue")
        if issue not in (None, "") and not (isinstance(issue, str) and ISSUE.fullmatch(issue)):
            errors.append(_finding("invalid_issue", label))
        raw_expiry = waiver.get("expires_at")
        if raw_expiry not in (None, ""):
            expires = _expiry(raw_expiry)
            if expires is None:
                errors.append(_finding("invalid_expires_at", label))
            else:
                days_left = (expires - today).days
                if days_left <= 0:
                    errors.append(_finding("waiver_expired", label, expires_at=raw_expiry, days_left=days_left))
                elif days_left > max_days:
                    errors.append(_finding("waiver_exceeds_max_days", label, expires_at=raw_expiry,
                                           days_left=days_left, max_waiver_days=max_days))
                elif days_left <= warn_days and len(errors) == before:
                    warnings.append(_finding("waiver_expiring", label, expires_at=raw_expiry,
                                             days_left=days_left, owner=waiver.get("owner"),
                                             issue=waiver.get("issue")))
        if len(errors) == before:
            result["active"] += 1
    result["ok"] = not errors
    return result


def check_file(path=None, today=None):
    """Read and validate the waiver file. A missing, oversized or malformed file is an error, not a pass."""
    path = Path(DEFAULT_FILE if path is None else path)
    try:
        with open(path, "rb") as stream:
            data = stream.read(MAX_FILE_BYTES + 1)
    except FileNotFoundError:
        return {"ok": False, "errors": [_finding("waiver_file_missing")], "warnings": [], "active": 0}
    except OSError:
        return {"ok": False, "errors": [_finding("waiver_file_unreadable")], "warnings": [], "active": 0}
    if len(data) > MAX_FILE_BYTES:
        return {"ok": False, "errors": [_finding("waiver_file_too_large")], "warnings": [], "active": 0}
    try:
        doc = json.loads(data.decode("utf-8-sig"), object_pairs_hook=_unique, parse_constant=_reject)
    except (ValueError, RecursionError):
        return {"ok": False, "errors": [_finding("waiver_file_malformed")], "warnings": [], "active": 0}
    return check_document(doc, today)


def report(result, stream=None):
    """Write one JSON line per warning and error."""
    stream = sys.stderr if stream is None else stream
    for level, rows in (("warning", result["warnings"]), ("error", result["errors"])):
        for row in rows:
            print(json.dumps({"level": level, "check": "wiring_waivers", **row}, sort_keys=True), file=stream)


def warn_expiring(result, stacklevel=2):
    """Raise one WaiverExpiringWarning per expiring waiver and return the messages, soonest first."""
    messages = ["wiring waiver %s expires in %d day(s) on %s (owner %s, issue %s)" % (
        row["id"], row["days_left"], row["expires_at"], row["owner"], row["issue"])
        for row in sorted(result["warnings"], key=lambda row: (row["days_left"], row["id"]))]
    for message in messages:
        warnings.warn(message, WaiverExpiringWarning, stacklevel=stacklevel)
    return messages


def main(argv=None):
    ap = argparse.ArgumentParser(description="Check the expiring wiring waivers file.")
    ap.add_argument("--file", help="waiver file (default docs/wiring_waivers.json)")
    ap.add_argument("--today", help="override the UTC date, YYYY-MM-DD")
    ap.add_argument("--json", action="store_true", help="print the whole result as JSON on stdout")
    a = ap.parse_args(argv)
    today = None
    if a.today is not None:
        today = _expiry(a.today)
        if today is None:
            print("check_wiring_waivers: --today must be YYYY-MM-DD", file=sys.stderr)
            return 2
    result = check_file(a.file, today)
    report(result)
    if a.json:
        print(json.dumps(result, sort_keys=True))
    else:
        print("wiring waivers: %s (%d active, %d warning(s), %d error(s))" % (
            "ok" if result["ok"] else "FAILED", result["active"], len(result["warnings"]), len(result["errors"])))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
