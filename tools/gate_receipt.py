"""Read Fleet Watch verification receipts and progress without changing either.

An accepted receipt is terminal, including a failed gate. An exact-head
mismatch wins over a dirty receipt. The suite scope is full only for a
receipt declaring all suites without a GUI change filter. With no receipt,
the latest complete runner line and file modification time indicate
freshness, not liveness.

gate_queue binds each passing receipt to what it tested with a versioned
<receipt>.gate.json sidecar: repo, PR, full PR head, tested base and merge,
slot, the suite scope that slot requires, and the SHA-256 of the receipt bytes
it inspected. check_bound_receipt (and --bound) re-reads both and rejects
stale, copied, edited, zero-test and wrong-scope evidence. A sidecar without
schema_version predates the binding: it stays readable as historical evidence
with legacy (limited) provenance. It corroborates only while
gate_queue.receipt_binding.accept_legacy is on (off by default) and a passed
queue run record for that receipt names the merge the receipt tested.
"""

import sys

sys.dont_write_bytecode = True

import argparse
from codecs import BOM_UTF8, BOM_UTF16_LE
import hashlib
import json
import math
import ntpath
import os
from pathlib import Path, PureWindowsPath
import re
import stat
import time

# Standalone scripts and bare file imports need a checkout-local package.
if not (__package__ and getattr(__spec__, "parent", None)):
    from importlib.util import spec_from_file_location as _file_spec
    from types import ModuleType as _ModuleType
    _folder = Path(__file__).resolve().parent
    __package__ = "_orbis_tools_" + os.fsencode(_folder).hex()
    __spec__ = _file_spec(f"{__package__}.{Path(__file__).stem}", __file__)
    _package = _ModuleType(__package__)
    _package.__path__ = [str(_folder)]
    sys.modules.setdefault(__package__, _package)

from .receipt_input import (MAX_RECEIPT_BYTES, MAX_PROGRESS_TAIL_BYTES, DEFAULT_MAX_STALE_S, SHA,
    SUITES, COUNT_KEYS, FIXED_MODULES, FULL_CORE, CORE_UNITTEST, PRIVACY_CHECK,
    TAURI_COMMERCIAL_CHECK, ANDROID_STATIC_CHECK, FAST_CORE_TESTS, FAST_CORE_COMMANDS,
    CORE_LANE_FIELDS, GUI_MODULE, MODULE_STATUS, TEST_ID, RUNNER_LINE, SIDECAR_SUFFIX,
    SIDECAR_SCHEMA_VERSION, MAX_SIDECAR_BYTES, FULL_SHA, HEX, DIGEST, MIN_HEAD_PREFIX,
    IDENTITY_KEYS, BINDING_DEFAULTS, InputError, clean_text, positive_decimal, safe_path,
    _windows_reserved, _valid_repo, _valid_slot, _valid_sha_prefix, _is_link, _plain_file,
    _directory_chain, _check_path, _read_file, _reject_constant, _finite_float, _unique_object,
    _strict_loads, _positive)
from .receipt_scope import (_receipt_row, _validated_receipt, _receipt, _bytecode_failed, _counts,
    _module_counts, _valid_seconds, _suite_scope, _receipt_last_test, _last_test,
    required_suite_scope, _valid_required_scope, executed, passed_scenarios, scope_problem)
from .receipt_binding import (receipt_digest, binding_options, build_sidecar, _identity, sha_matches,
    _bound)


def read_failed_receipt(receipt_file, *, expect_merge=None):
    """Return checked bytes for negative evidence from a sidecar-less failed run, if available."""
    try:
        data = _read_file(receipt_file, MAX_RECEIPT_BYTES)
        path = Path(receipt_file)
        sidecar = path.with_name(path.name + SIDECAR_SUFFIX)
        row = _receipt_row(data)
        if row["status"] != "failed" or row["dirty"]:
            return None
        if expect_merge is not None and not sha_matches(row["head"].lower(), expect_merge):
            return None
        _suite_scope(row)
        _bytecode_failed(row)
        # lstat also detects dangling links and reparse points. Any sidecar precludes this fallback.
        try:
            sidecar.lstat()
        except FileNotFoundError:
            return data
    except (InputError, OSError, ValueError):
        return None
    return None


def _progress(path, now_ns):
    data, mtime, mid_line = _read_file(path, MAX_PROGRESS_TAIL_BYTES, tail=True)
    now = time.time_ns() if now_ns is None else now_ns
    if mtime < 0 or mtime > now:
        raise InputError("invalid_progress_mtime")
    return _last_test(data, mid_line), (now - mtime) / 1_000_000_000


def _result(status, *, last_test=None, progress_age_s=None, receipt_status=None,
            head=None, dirty=None, suite_scope=None, error=None):
    return dict(status=status, last_test=last_test, progress_age_s=progress_age_s,
                receipt_status=receipt_status, head=head, dirty=dirty, suite_scope=suite_scope, error=error)


def inspect_gate(*, progress_file=None, receipt_file=None, max_stale_s=DEFAULT_MAX_STALE_S,
                 expect_head=None, now_ns=None, include_suite_totals=False, include_digest=False):
    """Classify the supplied file snapshots, optionally including, for a complete receipt, suite totals and the
    SHA-256 of the exact receipt bytes classified (receipt_sha256).

    A staleness threshold that is not a positive finite number, or a clock (now_ns) that is not a non-negative
    whole number, is invalid_receipt (invalid_staleness_threshold / invalid_clock): a NaN threshold would
    otherwise make a stalled run read as running forever."""
    if not _positive(max_stale_s):
        return _result("invalid_receipt", error="invalid_staleness_threshold")
    if now_ns is not None and (type(now_ns) is not int or not 0 <= now_ns <= (1 << 63) - 1):
        return _result("invalid_receipt", error="invalid_clock")
    if expect_head is not None and (not isinstance(expect_head, str) or not SHA.fullmatch(expect_head)):
        return _result("invalid_receipt", error="invalid_expected_head")
    last_test, age, progress_error = None, None, None
    if progress_file is not None:
        try:
            last_test, age = _progress(progress_file, now_ns)
        except FileNotFoundError:
            progress_error = "progress_missing"
        except InputError as error:
            progress_error = error.args[0]
        except (OSError, ValueError):
            progress_error = "progress_unreadable"
    details = {"last_test": last_test, "progress_age_s": age}

    if receipt_file is not None:
        try:
            data = _read_file(receipt_file, MAX_RECEIPT_BYTES)
            head, dirty, receipt_status, scope, receipt_test, totals = _receipt(data, include_suite_totals=True)
        except FileNotFoundError:
            pass
        except InputError as error:
            return _result("invalid_receipt", **details, error=error.args[0])
        except (OSError, ValueError):
            return _result("invalid_receipt", **details, error="receipt_unreadable")
        else:
            details.update(head=head, dirty=dirty, receipt_status=receipt_status,
                           suite_scope=scope, last_test=receipt_test or last_test)
            if expect_head is not None and head != expect_head.lower():
                return _result("head_mismatch", **details, error="unexpected_head")
            if dirty:
                return _result("invalid_receipt", **details, error="dirty_receipt")
            result = _result("complete", **details)
            if include_suite_totals:
                result["suite_totals"] = totals
            if include_digest:
                result["receipt_sha256"] = receipt_digest(data)
            return result

    if progress_error and progress_error != "progress_missing":
        return _result("invalid_receipt", **details, error=progress_error)
    if last_test is None:
        return _result("missing_receipt", **details,
                       error="no_complete_progress" if age is not None else "receipt_missing")
    return _result("stalled" if age >= max_stale_s else "running", **details)


def _sidecar(path, input_digests=None):
    data = _read_file(path, MAX_SIDECAR_BYTES)
    if input_digests is not None:
        input_digests.append(receipt_digest(data))
    try:
        doc = _strict_loads(data)
    except (ValueError, RecursionError):
        raise InputError("invalid_sidecar") from None
    if not isinstance(doc, dict):
        raise InputError("invalid_sidecar")
    return doc


def check_bound_receipt(receipt_file, *, sidecar_file=None, expect_repo=None, expect_pr=None, expect_head=None,
                        expect_base=None, expect_merge=None, expect_slot=None, slots=None, require_bound=False,
                        corroborated=False, binding=None, with_data=False, input_digests=None):
    """Whether a receipt and its gate sidecar are one clean, passing gate run of the expected change.

    The receipt is read once, so its classification and its digest come from the same bytes. ok needs a complete,
    clean, passed receipt and a sidecar that agrees (complete, passed, clean, no error, the same tested head). A
    versioned sidecar must also hold a valid identity whose receipt_sha256 matches, whose tested_merge is the
    receipt's head, whose required scope the receipt satisfies, and which matches every expect_* given (a moved PR
    head is head_moved, a moved base base_moved, another tested merge merge_moved). `slots` is the trusted slot ->
    suite mapping (rules["slots"]): when given, the scope a sidecar declares is not trusted on its own; the
    sidecar's slot must be a configured one (unknown_slot), its declared scope must be the one that slot requires
    (scope_mismatch), and the receipt is checked against that trusted scope. provenance is "bound" for a checked
    versioned sidecar and "legacy" for one written before the binding, or for any sidecar while binding
    (gate_queue.receipt_binding) is off. A legacy sidecar binds no merge of its own, so expect_merge is checked
    against the receipt's head (merge_moved). While binding is on, a legacy sidecar is ok only when accept_legacy is
    on (legacy_sidecar) and corroborated says a passed queue run record wrote this receipt and expect_merge carries
    that record's merge (legacy_uncorroborated); one with no schema_version that still carries binding fields is
    invalid_sidecar, never legacy. require_bound (the queue recorded that it wrote a versioned sidecar for this run)
    refuses a legacy sidecar whatever accept_legacy says, so a deleted or downgraded sidecar never passes as history;
    it has no effect while binding is off. reason names
    the first problem. with_data adds an accepted receipt's checked bytes as receipt_data, so a caller derives its
    digest and contents from what was checked without a second read. input_digests, when supplied, receives
    the SHA-256 of each successfully read input, in receipt then sidecar order."""
    if ((expect_repo is not None and not _valid_repo(expect_repo))
            or (expect_pr is not None and (type(expect_pr) is not int or expect_pr <= 0))
            or (expect_slot is not None and not _valid_slot(expect_slot))
            or any(sha is not None and not _valid_sha_prefix(sha) for sha in (expect_head, expect_base, expect_merge))
            or type(require_bound) is not bool or type(corroborated) is not bool or type(with_data) is not bool):
        return _bound(False, reason="invalid_expectations")
    try:
        options = binding_options({"receipt_binding": binding} if binding is not None else None)
    except ValueError:
        return _bound(False, reason="invalid_binding")
    if not safe_path(receipt_file) or (sidecar_file is not None and not safe_path(sidecar_file)):
        return _bound(False, reason="unsafe_file")
    receipt_file = Path(receipt_file)
    digest = None
    try:
        data = _read_file(receipt_file, MAX_RECEIPT_BYTES)
        if input_digests is not None:
            digest = receipt_digest(data)
            input_digests.append(digest)
        head, dirty, status, scope, _last, totals = _receipt(data, include_suite_totals=True)
    except FileNotFoundError:
        return _bound(False, reason="receipt_missing")
    except InputError as error:
        return _bound(False, reason=error.args[0])
    except (OSError, ValueError):
        return _bound(False, reason="receipt_unreadable")
    seen = dict(totals=totals, suite_scope=scope)

    def accepted(provenance, identity=None):
        result = _bound(True, provenance, identity=identity, **seen)
        if with_data:  # the exact bytes checked, so a caller never reads the file again (not a CLI output)
            result["receipt_data"] = data
        return result

    if dirty:
        return _bound(False, reason="dirty_receipt", **seen)
    if status != "passed":
        return _bound(False, reason="receipt_not_passed", **seen)
    sidecar_file = Path(sidecar_file) if sidecar_file is not None else receipt_file.with_name(
        receipt_file.name + SIDECAR_SUFFIX)
    try:
        doc = _sidecar(sidecar_file, input_digests)
    except FileNotFoundError:
        return _bound(False, reason="sidecar_missing", **seen)
    except InputError as error:
        return _bound(False, reason="sidecar_too_large" if error.args[0] == "receipt_too_large" else error.args[0],
                      **seen)
    except (OSError, ValueError):
        return _bound(False, reason="sidecar_unreadable", **seen)
    # The legacy verdict fields every sidecar carries, which older readers rely on.
    if (doc.get("status") != "complete" or doc.get("receipt_status") != "passed" or doc.get("dirty") is not False
            or doc.get("error") is not None or not isinstance(doc.get("head"), str) or doc["head"].lower() != head):
        return _bound(False, reason="sidecar_mismatch", **seen)
    if "schema_version" not in doc or not options["enabled"]:
        if scope["kind"] == "fast_core":
            return _bound(False, "legacy", "focused_scope", **seen)
        if options["enabled"] and any(key in doc for key in IDENTITY_KEYS):
            return _bound(False, reason="invalid_sidecar", **seen)  # binding fields with the version stripped
        if options["enabled"] and (require_bound or not options["accept_legacy"]):
            return _bound(False, "legacy", "legacy_sidecar", **seen)
        if expect_merge is not None and not sha_matches(head, expect_merge):
            return _bound(False, "legacy", "merge_moved", **seen)  # the receipt's head is the merge it tested
        if options["enabled"] and not (corroborated and expect_merge is not None):
            return _bound(False, "legacy", "legacy_uncorroborated", **seen)
        return accepted("legacy")
    try:
        identity = _identity(doc)
    except InputError as error:
        return _bound(False, reason=error.args[0], **seen)

    def refuse(reason):
        return _bound(False, "bound", reason, identity, **seen)

    if digest is None:
        digest = receipt_digest(data)
    if identity["receipt_sha256"] != digest:
        return refuse("receipt_digest_mismatch")
    if identity["tested_merge"] != head:
        return refuse("merge_mismatch")
    required = identity["required_suite_scope"]
    if slots is not None:
        suite = slots.get(identity["slot"]) if isinstance(slots, dict) else None
        if suite not in SUITES:
            return refuse("unknown_slot")
        required = required_suite_scope(suite)
        if identity["required_suite_scope"] != required:
            return refuse("scope_mismatch")
    if expect_slot is not None and identity["slot"] != expect_slot:
        return refuse("slot_mismatch")
    fast_core = scope["kind"] == "fast_core"
    if fast_core and (doc.get("suite_scope") != scope or scope["core_pr_base"] != identity["tested_base"]
                      or scope["core_pr_head"] != identity["pr_head"]):
        return refuse("scope_mismatch")
    problem = scope_problem(scope, totals, required, allow_fast_core=fast_core)
    if problem:
        return refuse(problem)
    if expect_repo is not None and identity["repo"].casefold() != expect_repo.casefold():
        return refuse("repo_mismatch")
    if expect_pr is not None and identity["pr"] != expect_pr:
        return refuse("pr_mismatch")
    if expect_head is not None and not sha_matches(identity["pr_head"], expect_head):
        return refuse("head_moved")
    if expect_base is not None and not sha_matches(identity["tested_base"], expect_base):
        return refuse("base_moved")
    if expect_merge is not None and not sha_matches(identity["tested_merge"], expect_merge):
        return refuse("merge_moved")
    return accepted("bound", identity)


def _print_result(result):
    print(json.dumps(result, separators=(",", ":"), allow_nan=False))


class _Parser(argparse.ArgumentParser):
    def error(self, _message):
        _print_result(_result("invalid_receipt", error="invalid_cli_args"))
        raise SystemExit(2)


def main(argv=None):
    parser = _Parser(
        description=__doc__, allow_abbrev=False,
        epilog='Exit 0 means running or complete. Exit 1 covers other statuses. '
               'Exit 2 means invalid arguments. For complete results, receipt_status is '
               '"passed" or "failed". Inspect receipt_status to tell whether the gate passed.',
    )
    parser.add_argument("--progress-file")
    parser.add_argument("--receipt-file")
    parser.add_argument("--max-stale-s")
    parser.add_argument("--expect-head", metavar="SHA")
    bound = parser.add_argument_group(
        "binding", "--bound checks --receipt-file against its versioned gate sidecar instead and prints "
                   "{ok, provenance, reason, identity, ...}; exit 0 only when ok.")
    bound.add_argument("--bound", action="store_true")
    bound.add_argument("--sidecar-file")
    bound.add_argument("--expect-repo")
    bound.add_argument("--expect-pr", type=positive_decimal)
    bound.add_argument("--expect-pr-head", metavar="SHA")
    bound.add_argument("--expect-base", metavar="SHA")
    bound.add_argument("--expect-merge", metavar="SHA", help="the merge commit the run tested")
    bound.add_argument("--expect-slot")
    bound.add_argument("--expect-suite", choices=SUITES,
                       help="with --expect-slot: the suite that slot runs (rules slots); the sidecar's declared scope "
                            "must be that suite's and the receipt is checked against it")
    bound.add_argument("--no-legacy", action="store_true",
                       help="a sidecar from before the binding is legacy_sidecar (without this flag it is "
                            "legacy_uncorroborated: --bound has no queue run record to corroborate it)")
    args = parser.parse_args(argv)
    if any(path is not None and not safe_path(path) for path in
           (args.progress_file, args.receipt_file, args.sidecar_file)):
        parser.error("unsafe file path")
    binding_args = ("sidecar_file", "expect_repo", "expect_pr", "expect_pr_head", "expect_base", "expect_merge",
                    "expect_slot", "expect_suite", "no_legacy")
    if args.bound:
        if (args.receipt_file is None or args.progress_file is not None or args.expect_head is not None
                or args.max_stale_s is not None):
            parser.error("--bound takes --receipt-file and no progress or --expect-head")
        for sha in (args.expect_pr_head, args.expect_base, args.expect_merge):
            if sha is not None and not _valid_sha_prefix(sha):
                parser.error("expected a SHA")
        if ((args.expect_repo is not None and not _valid_repo(args.expect_repo))
                or (args.expect_slot is not None and not _valid_slot(args.expect_slot))):
            parser.error("invalid repository or slot")
        if args.expect_suite is not None and args.expect_slot is None:
            parser.error("--expect-suite needs --expect-slot")
        result = check_bound_receipt(
            args.receipt_file, sidecar_file=args.sidecar_file, expect_repo=args.expect_repo,
            expect_pr=args.expect_pr, expect_head=args.expect_pr_head, expect_base=args.expect_base,
            expect_merge=args.expect_merge, expect_slot=args.expect_slot,
            slots=None if args.expect_suite is None else {args.expect_slot: args.expect_suite},
            binding={"accept_legacy": not args.no_legacy})
        _print_result(result)
        return 0 if result["ok"] else 1
    if any(getattr(args, name) not in (None, False) for name in binding_args):
        parser.error("binding options need --bound")
    for name in ("bound", *binding_args):
        delattr(args, name)
    if args.progress_file is None and args.receipt_file is None:
        parser.error("provide a file")
    if args.max_stale_s is None:
        args.max_stale_s = DEFAULT_MAX_STALE_S
    else:
        try:
            if "_" in args.max_stale_s or not args.max_stale_s.isascii() or not clean_text(args.max_stale_s):
                raise ValueError
            args.max_stale_s = float(args.max_stale_s)
        except ValueError:
            parser.error("invalid staleness threshold")
    if not _positive(args.max_stale_s):
        parser.error("invalid staleness threshold")
    if args.expect_head is not None and not SHA.fullmatch(args.expect_head):
        parser.error("expected a full SHA")
    result = inspect_gate(**vars(args))
    _print_result(result)
    return 0 if result["status"] in ("complete", "running") else 1


if __name__ == "__main__":
    raise SystemExit(main())
