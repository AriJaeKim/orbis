"""Run a trusted JUnit command in a disposable checkout and attest its result.

Use an independent verifier with trusted tools, command, repository slug,
expected refs, runner identity and key. The child must run in the runner's
isolation boundary. This helper is not a sandbox. Use a fresh receipt path
outside the checkout and pass the literal {junit} in one argv element, e.g.
["python", "-m", "pytest", "--junitxml={junit}"]. Keep secrets out of argv.

receipt_identity() builds the expected bindings for run_and_sign() and
verify_receipt(). Pin the algorithm and command on both calls. HMAC uses a
shared key, Ed25519 uses a private seed to sign and a public key to verify.
A disabled runner returns None and never emits a passing receipt.
Set timeout_s to override the 30-second child timeout.
"""

import hmac
import json
import math
import os
from pathlib import Path
import re
from runpy import run_path
import subprocess
import tempfile
import xml.etree.ElementTree as ET

_siblings = run_path(str(Path(__file__).resolve().parent / "checkout_imports.py"))["sibling_imports"]
with _siblings(globals(), "gate_receipt", "ed25519", "protected_path_overlay", "rust_live_cutover_smoke"):
    from . import ed25519, gate_receipt as gate, protected_path_overlay as guard
    from . import rust_live_cutover_smoke as runner
    from .file_size.constants import require

TOGGLE_KEY = "safety.anti_sabotage.signed_merge_receipts"
HMAC = "hmac-sha256"
ED25519 = "ed25519"
SIGNATURE_HEX = {HMAC: gate.DIGEST, ED25519: re.compile(r"[0-9a-f]{128}")}
SCHEMA = "orbis.signed-junit.v1"
MAX_JUNIT_BYTES = 32 * 1024 * 1024
COUNTS = ("collected", "passed", "failed", "errored", "skipped")
BINDINGS = {"repo", "base_sha", "head_sha", "tree_sha", "protected_paths_sha256", "runner_id"}
XML_COUNTS = {"tests": "collected", "failures": "failed", "errors": "errored", "skipped": "skipped"}
OUTCOMES = {"failure": "failed", "error": "errored", "skipped": "skipped"}
METADATA = {"properties", "system-out", "system-err"}


def _case(node):
    results = []
    for child in node:
        if child.tag in OUTCOMES:
            results.append(OUTCOMES[child.tag])
        else:
            require(child.tag in METADATA, "unknown JUnit result")
    require(len(results) <= 1, "ambiguous JUnit outcome")
    if not results and (node.get("status", "run") not in {"run", "passed", "success"}
                        or node.get("result", "completed") not in {"completed", "passed", "success"}):
        raise ValueError("unconfirmed JUnit outcome")
    return results[0] if results else "passed"


def _suite(node):
    """Recount cases once, checking each declared subtotal including wrappers."""
    counts = dict.fromkeys(COUNTS, 0)
    for child in node:
        if child.tag in {"testsuite", "testsuites"}:
            for key, count in _suite(child).items():
                counts[key] += count
        elif child.tag == "testcase":
            # Node's JUnit reporter writes top-level tests directly under testsuites.
            counts["collected"] += 1
            counts[_case(child)] += 1
        else:
            require(child.tag in METADATA, "unexpected JUnit element")
    for attr, key in XML_COUNTS.items():
        if node.tag == "testsuite" or attr in node.attrib:
            require(node.get(attr) == str(counts[key]), f"missing or inconsistent JUnit {attr}")
    return counts


class _JUnitTreeBuilder(ET.TreeBuilder):
    # The accelerated XMLParser exposes the doctype event through its target.
    def doctype(self, name, pubid, system):
        raise ValueError("unsafe JUnit XML")


def parse_junit(data):
    """Parse the exact UTF-8 bytes to be hashed. Refuse DTDs and empty reports."""
    require(isinstance(data, bytes) and 0 < len(data) <= MAX_JUNIT_BYTES, "invalid JUnit size")
    text = data.decode("utf-8-sig")
    require("\0" not in text, "unsafe JUnit XML")
    try:
        root = ET.fromstring(text, parser=ET.XMLParser(target=_JUnitTreeBuilder()))
        for node in root.iter():
            node.tag = node.tag.rsplit("}", 1)[-1]
        require(root.tag in {"testsuite", "testsuites"}, "invalid JUnit root")
        counts = _suite(root)
    except (ET.ParseError, RecursionError) as exc:
        raise ValueError("invalid JUnit XML") from exc
    require(counts["collected"] > 0, "zero collected tests")
    return counts


def _passing(counts):
    require(isinstance(counts, dict) and counts.keys() == set(COUNTS), "invalid JUnit counts")
    require(all(type(n) is int and n >= 0 for n in counts.values()), "invalid JUnit count")
    require(counts["failed"] == counts["errored"] == 0 and counts["passed"] > 0
            and counts["collected"] == counts["passed"] + counts["skipped"],
            "no passing tests or failed JUnit checks")


def _identity(value):
    require(isinstance(value, dict) and value.keys() == BINDINGS, "incomplete receipt identity")
    require(gate._valid_repo(value["repo"]) and gate.clean_text(value["runner_id"])
            and value["runner_id"].strip(), "invalid repo or runner")
    for field in ("base_sha", "head_sha", "tree_sha"):
        guard.check_sha(value[field])
    digest = value["protected_paths_sha256"]
    require(isinstance(digest, str) and gate.DIGEST.fullmatch(digest), "invalid path digest")


def receipt_identity(worktree, *, repo, base_sha, head_sha, runner_id, overlay_paths=()):
    """Compute expected bindings from Git objects, independent of the receipt."""
    guard.check_sha(base_sha)
    guard.check_sha(head_sha)
    guard.git_bytes(worktree, "cat-file", "-e", base_sha + "^{commit}")
    tree = guard.git_bytes(worktree, "rev-parse", "--verify", head_sha + "^{tree}").decode().strip()
    digest = guard.protected_paths_sha256(worktree, base_sha, head_sha, overlay_paths)
    result = dict(repo=repo, base_sha=base_sha, head_sha=head_sha, tree_sha=tree,
                  protected_paths_sha256=digest, runner_id=runner_id)
    _identity(result)
    return result


def _check_checkout(root, identity, overlays, entries, blobs):
    head = guard.git_bytes(root, "rev-parse", "--verify", "HEAD").decode().strip()
    require(head == identity["head_sha"], "checkout head mismatch")
    tracked = guard.git_bytes(root, "ls-files", "-v", "-z").split(b"\0")[:-1]
    require(all(row.startswith(b"H ") for row in tracked), "hidden or unmerged index entries")
    status = guard.git_bytes(root, "-c", "core.fsmonitor=false", "status", "--porcelain=v1",
                             "-z", "--no-renames", "--untracked-files=all", "--ignore-submodules=none")
    for row in status.decode().split("\0")[:-1]:
        require(row[3:] in overlays and row[:2] in {" M", "??"}, "dirty verifier checkout")
    # Git status can miss same-size edits with restored mtimes. Check the exact
    # protected bytes against the same immutable snapshot on both sides of the run.
    for name, (mode, oid) in entries.items():
        path = guard._target(root, name)
        try:
            data = gate._read_file(path, len(blobs[oid]))
        except (gate.InputError, OSError) as exc:
            raise ValueError(f"missing or invalid protected file: {name}") from exc
        require(data == blobs[oid], f"protected content mismatch: {name}")
        if os.name != "nt":
            require(bool(path.stat().st_mode & 0o111) == (mode == "100755"), "protected mode mismatch")


def _arguments(command):
    require(isinstance(command, (list, tuple)) and command
            and all(isinstance(s, str) and "\0" not in s for s in command)
            and command[0].strip() and "{junit}" not in command[0]
            and sum(s.count("{junit}") for s in command) == 1, "expected a JUnit command argv")
    return list(command)


def _key(key, algorithm):
    require(isinstance(key, bytes) and (
        algorithm == HMAC and len(key) >= 32 or algorithm == ED25519 and len(key) == 32
    ), "invalid algorithm or key")


def _canonical(data):
    return json.dumps(data, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()


def _run(root, command, timeout_s):
    """Use the offline runner's disposable home, minimal environment and closed stdin."""
    with tempfile.TemporaryDirectory(prefix="orbis-junit-") as tmp:
        env = runner.child_env(tmp)
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        xml = Path(tmp) / "result.xml"
        argv = [arg.replace("{junit}", str(xml)) for arg in command]
        try:
            if (active := guard.runner.get()) is None:
                code, stdout = runner._run(argv, b"", env, root, timeout_s=timeout_s)
            else:
                proc = active.run(argv, env=env, cwd=root, timeout_s=timeout_s)
                code, stdout = proc.returncode, proc.stdout
        except subprocess.TimeoutExpired as exc:
            raise ValueError(f"verification timed out after {timeout_s} seconds") from exc
        require(code == 0, f"verification exited {code}")
        try:
            raw = gate._read_file(xml, MAX_JUNIT_BYTES)
        except (OSError, gate.InputError) as exc:
            raise ValueError("missing or unsafe JUnit output") from exc
        counts = parse_junit(raw)
        _passing(counts)
        return dict(argv=command, exit_code=code, counts=counts,
                    stdout_sha256=gate.receipt_digest(stdout), junit_sha256=gate.receipt_digest(raw))


def run_and_sign(worktree, command, receipt_file, *, identity, key, algorithm=HMAC,
                 overlay_paths=(), toggles=None, timeout_s=runner.CHILD_TIMEOUT_S):
    """Return the signed document or raise. Never sign supplied results or reuse output."""
    if not guard.enabled(toggles, TOGGLE_KEY):
        return None
    _identity(identity)
    _key(key, algorithm)
    require(type(timeout_s) in (float, int) and timeout_s > 0 and math.isfinite(timeout_s),
            "expected a positive finite child timeout in seconds")
    argv = _arguments(command)
    root = guard.checkout_root(worktree)
    target = Path(receipt_file).absolute()
    require(gate.safe_path(target) and not os.path.lexists(target)
            and not target.resolve().is_relative_to(root.resolve()), "expected a fresh external receipt path")
    gate._directory_chain(target)
    overlays = frozenset(overlay_paths)
    expected = receipt_identity(root, repo=identity["repo"], base_sha=identity["base_sha"],
                                head_sha=identity["head_sha"], runner_id=identity["runner_id"],
                                overlay_paths=overlays)
    require(identity == expected, "incorrect receipt bindings")
    entries = guard.expected_entries(root, expected["base_sha"], expected["head_sha"], overlays)
    require(all(mode in guard.REGULAR for mode, _ in entries.values()), "non-regular protected file")
    blobs = guard.read_blobs(root, (oid for _, oid in entries.values()))
    _check_checkout(root, expected, overlays, entries, blobs)
    check = _run(root, argv, timeout_s)
    _check_checkout(root, expected, overlays, entries, blobs)
    doc = dict(schema=SCHEMA, algorithm=algorithm, identity=expected, checks=[check])
    message = _canonical(doc)
    signature = hmac.digest(key, message, "sha256") if algorithm == HMAC else ed25519.sign(key, message)
    doc["signature"] = signature.hex()
    encoded = _canonical(doc) + b"\n"
    require(len(encoded) <= gate.MAX_SIDECAR_BYTES, "oversized receipt")
    gate._directory_chain(target)
    if (active := guard.runner.get()) is not None:
        active.check()
    with target.open("xb") as stream:
        stream.write(encoded)
    return doc


def verify_receipt(receipt_file, *, expected, command, key, algorithm=HMAC, toggles=None):
    """Only a trusted binding, exact command and valid signature can authorize a pass."""
    if not guard.enabled(toggles, TOGGLE_KEY):
        return True
    try:
        _identity(expected)
        _key(key, algorithm)
        argv = _arguments(command)
        raw = gate._read_file(receipt_file, gate.MAX_SIDECAR_BYTES)
        doc = gate._strict_loads(raw)
        require(raw == _canonical(doc) + b"\n", "noncanonical receipt")
        require(isinstance(doc, dict) and doc.keys() == {
            "schema", "algorithm", "identity", "checks", "signature"
        }, "invalid receipt")
        require(doc["schema"] == SCHEMA and doc["algorithm"] == algorithm
                and doc["identity"] == expected, "wrong receipt")
        encoded = doc.pop("signature")
        require(isinstance(encoded, str) and SIGNATURE_HEX[algorithm].fullmatch(encoded),
                "noncanonical signature")
        signature = bytes.fromhex(encoded)
        message = _canonical(doc)
        if algorithm == HMAC:
            if not hmac.compare_digest(hmac.digest(key, message, "sha256"), signature):
                return False
        elif not ed25519.verify(key, message, signature):
            return False
        require(isinstance(doc["checks"], list) and len(doc["checks"]) == 1, "invalid checks")
        check = doc["checks"][0]
        require(isinstance(check, dict) and check.keys() == {
            "argv", "exit_code", "counts", "stdout_sha256", "junit_sha256"
        }, "invalid check")
        require(check["argv"] == argv and type(check["exit_code"]) is int
                and check["exit_code"] == 0, "wrong command or exit status")
        _passing(check["counts"])
        return all(gate.DIGEST.fullmatch(check[k]) for k in ("stdout_sha256", "junit_sha256"))
    except (OSError, ValueError, TypeError, RecursionError, gate.InputError):
        return False
