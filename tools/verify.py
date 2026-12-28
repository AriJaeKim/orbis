"""Run the Rust-native CORE gate and publish an atomic gate_queue receipt."""
import argparse
import json
import os
from pathlib import Path
from runpy import run_path
import re
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
sys.dont_write_bytecode = True
_sibling_imports = run_path(str(ROOT / "tools" / "checkout_imports.py"))["sibling_imports"]
with _sibling_imports(globals(), "verify_suites", "verify_rust", "signed_junit_receipt", "protected_path_overlay"):
    from . import verify_rust
    from . import protected_path_overlay as overlay_guard
    from . import signed_junit_receipt as junit_receipt
    from . import verify_suites as suites
    from .verify_suites import bytecode_snapshot, web_node_tests

PYTHON = [sys.executable, "-I", "-B", "-X", "utf8"]
SAFETY_GUARDRAIL_KEYS = (
    "protected_path_overlay_and_diff_gate", "signed_junit_merge_receipts", "claude_ml_context_isolation",
    "commit_reveal_blind_review_receipts", "mutation_and_drift_canaries",
)
GUARDRAILS_ENV_PREFIX = "ORBIS_SAFETY_GUARDRAILS_"
DEFAULT_SIGNING_KEY_ENV = "ORBIS_SIGNED_JUNIT_KEY"
_ENV_NAME_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
_TRUE_STRINGS = frozenset({"1", "true", "yes", "on"})
_FALSE_STRINGS = frozenset({"0", "false", "no", "off"})
_BAD_TOOL_STATUSES = frozenset({"INVALID", "BLOCKED", "FAIL", "FAILED", "ERROR", "NO_CHANGE",
                                "MUTANT_SURVIVED", "BEFORE_DID_NOT_FAIL", "AFTER_FAILED"})


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, env=_child_env_without((DEFAULT_SIGNING_KEY_ENV,)))


def run_web_node(root=ROOT, *, env=None, emit=suites.safe_print, deadline=None, abort=None):
    """Run all discovered node:test files under root/tests/, failing closed if none exist."""
    files = web_node_tests(root)
    node = shutil.which("node") or "node"
    argv = [node, "--test", "--test-reporter=spec", *files]
    if not files:
        emit("web_node: no tests/**/*.test.* files discovered\n")
        return dict(name="web_node", argv=argv, returncode=1, seconds=0.0,
                    ran=0, skipped=0, failed=1, executed=False)
    return run("web_node", argv, cwd=root, env=env, emit=emit, deadline=deadline, abort=abort)


def _launch(argv, cwd, env, stdin, stderr, *, text=False):
    return subprocess.Popen(argv, cwd=cwd, env=env, stdin=stdin, stdout=subprocess.PIPE,
                            stderr=stderr, start_new_session=os.name != "nt", text=text,
                            encoding="utf-8" if text else None, errors="replace" if text else None)


def run(name, argv, cwd=ROOT, *, env=None, emit=suites.safe_print, deadline=None, abort=None):
    def launch():
        return _launch(argv, cwd, env, subprocess.DEVNULL, subprocess.STDOUT, text=True)

    return suites.run(name, argv, launch, emit=emit, deadline=deadline, abort=abort)


def parse_bool_env(raw, name):
    value = str(raw).strip().lower()
    if value in _TRUE_STRINGS or value in _FALSE_STRINGS:
        return value in _TRUE_STRINGS
    raise ValueError(f"invalid boolean for {name}: {raw!r}")


def _env_key(name):
    return name.upper() if os.name == "nt" else name


def _validate_env_name(name):
    if not isinstance(name, str) or not _ENV_NAME_RE.fullmatch(name):
        raise ValueError(f"invalid signing key env var name: {name!r}")
    return name


def _pop_signing_keys(names):
    """Remove signing key env vars from os.environ into in-memory bytes before spawning any child."""
    popped = {}
    for name in dict.fromkeys(n for n in names if n):
        want = _env_key(name)
        for k, v in [(k, v) for k, v in os.environ.items() if _env_key(k) == want]:
            del os.environ[k]
            popped.setdefault(name, v.encode("utf-8"))
    return popped


def _child_env_without(strip_keys, base=None):
    targets = {_env_key(k) for k in strip_keys if k}
    env = os.environ.copy() if base is None else dict(base)
    for k in [k for k in env if _env_key(k) in targets]:
        del env[k]
    return env


def _read_guardrail_env(signing_key_env=DEFAULT_SIGNING_KEY_ENV, *, signing_keys=None):
    """Read allowlisted guardrail env vars plus pre-popped in-memory signing key bytes."""
    key_name = _validate_env_name(signing_key_env)
    read = lambda n: next((v for k, v in os.environ.items() if _env_key(k) == _env_key(n)), None)
    keys = ("ORBIS_TOGGLES_FILE", GUARDRAILS_ENV_PREFIX + "ENABLED",
            *(GUARDRAILS_ENV_PREFIX + k.upper() for k in SAFETY_GUARDRAIL_KEYS))
    out = {k: read(k) for k in keys}
    for k in dict.fromkeys((DEFAULT_SIGNING_KEY_ENV, key_name)):
        out[k] = signing_keys.get(k) if signing_keys is not None else read(k)
    return out


def load_safety_guardrails(toggles_file=None, env=None, overrides=None):
    """Resolve the 5 safety_guardrails booleans from toggles.json, env, and overrides."""
    env_map = _read_guardrail_env() if env is None else env
    state = dict.fromkeys(SAFETY_GUARDRAIL_KEYS, True)
    path = toggles_file or env_map.get("ORBIS_TOGGLES_FILE")
    if path:
        raw = junit_receipt.gate._strict_loads(
            junit_receipt.gate._read_file(Path(path), junit_receipt.gate.MAX_RECEIPT_BYTES))
        if not isinstance(raw, dict):
            raise ValueError("toggles file must contain a JSON object")
        section = (raw.get("toggles") if isinstance(raw.get("toggles"), dict) else raw).get("safety_guardrails")
        if section is not None:
            if not isinstance(section, dict):
                raise ValueError("safety_guardrails must be a JSON object")
            for key in SAFETY_GUARDRAIL_KEYS:
                if key in section:
                    if type(section[key]) is not bool:
                        raise ValueError(f"invalid boolean for safety_guardrails.{key}")
                    state[key] = section[key]
    for key in SAFETY_GUARDRAIL_KEYS:
        env_key = GUARDRAILS_ENV_PREFIX + key.upper()
        raw_val = env_map.get(env_key)
        if raw_val is not None and str(raw_val).strip() != "":
            state[key] = parse_bool_env(raw_val, env_key)
    for key, val in (overrides or {}).items():
        if key not in state or type(val) is not bool:
            raise ValueError(f"invalid safety guardrail override: {key}")
        state[key] = val
    return state


def _run_json_tool(name, argv, cwd, *, env=None, expect_enabled=True, expected_status=None, expected_diff=None):
    start = time.monotonic()
    try:
        if (active := overlay_guard.runner.get()) is None:
            proc = subprocess.run(argv, cwd=cwd, env=env, capture_output=True, text=True,
                                  encoding="utf-8", errors="replace", check=False)
            output = proc.stdout.encode("utf-8")
        else:
            proc = active.run(argv, cwd=cwd, env=None if env is None else env.copy())
            output = proc.stdout
        code = proc.returncode
        parsed = junit_receipt.gate._strict_loads(output.strip())
        if not isinstance(parsed, dict):
            raise ValueError("JSON output must be an object")
    except (OSError, ValueError, json.JSONDecodeError) as error:
        return dict(name=name, argv=argv, returncode=1, seconds=round(time.monotonic() - start, 3),
                    ran=1, skipped=0, failed=1, status="error", error=str(error))
    ok_flag, disabled_mismatch = parsed.get("ok") is True, expect_enabled and parsed.get("enabled") is not True
    raw_status = parsed.get("status")
    norm_status = raw_status.strip().upper() if isinstance(raw_status, str) else None
    want_status = "MUTANT_KILLED" if expected_status is None and name == "mutation_spot_check" else expected_status
    bad_status = (want_status is not None and norm_status != want_status) or (raw_status is not None and (
        norm_status is None or norm_status in _BAD_TOOL_STATUSES or (expect_enabled and norm_status == "DISABLED")))
    bad_exit = "exit_code" in parsed and (type(parsed["exit_code"]) is not int or parsed["exit_code"] != 0)
    bad_diff = parsed.get("violations", []) != []
    if name == "sabotage_diff_gate":
        commits = (parsed.get("base_sha"), parsed.get("head_sha"))
        bad_diff = (parsed.get("violations") != [] or commits != expected_diff
                    or not all(isinstance(s, str) and overlay_guard.inputs.FULL_SHA.fullmatch(s) for s in commits))
    is_mut = (want_status == "MUTANT_KILLED" or norm_status == "MUTANT_KILLED"
              or any(k in parsed for k in ("mutant_exit_code", "baseline_exit_code", "mutation")))
    exits = {"exit_code": 0, "mutant_exit_code": 1, "baseline_exit_code": 0}
    bad_mut = is_mut and (norm_status != "MUTANT_KILLED" or any(
        type(parsed.get(k)) is not int or parsed[k] != v for k, v in exits.items()))
    contradiction = ok_flag and (bad_status or bad_exit or bad_diff or bad_mut or bool(parsed.get("error"))
                                 or parsed.get("blocked") is True or parsed.get("no_change") is True)
    passed = code == 0 and ok_flag and not disabled_mismatch and not contradiction
    status = ("passed" if passed else ("error" if (disabled_mismatch or contradiction) and code == 0
              else str(parsed.get("status") or ("failed" if code != 0 else "error"))))
    out = dict(name=name, argv=argv, returncode=0 if passed else (code or 1), seconds=round(time.monotonic() - start, 3),
               ran=1, skipped=0, failed=int(not passed), status=status, report=parsed)
    if not passed and code == 0:
        out["error"] = ("tool reported enabled!=true" if disabled_mismatch
                        else ("contradictory tool report" if contradiction else "tool reported ok!=true"))
    return out


def _disabled_check(name, argv):
    return dict(name=name, argv=list(argv), returncode=0, seconds=0.0, ran=0, skipped=1, failed=0, status="disabled")


def _tool_script(name):
    return str(Path(__file__).resolve().parent / name)


def run_sabotage_diff_gate(root, base_sha, head_sha, *, enabled=True, waivers=None, env=None):
    argv = [*PYTHON, _tool_script("sabotage_diff_check.py"), "--repo", str(root),
            "--base-sha", base_sha, "--head-sha", head_sha, "--json"]
    if waivers:
        argv.extend(["--waivers", str(waivers)])
    return _disabled_check("sabotage_diff_gate", argv) if not enabled else _run_json_tool(
        "sabotage_diff_gate", argv, ROOT, env=env, expected_diff=(base_sha, head_sha))


def run_protected_path_gate(root, base_sha, head_sha, *, enabled=True, waivers=None):
    start = time.monotonic()
    argv = ["protected_path_overlay.check_protected_paths", str(root), base_sha, head_sha]
    if not enabled:
        return _disabled_check("protected_path_gate", argv)
    try:
        manifest = None
        if waivers:
            waiver_path = Path(waivers)
            if waiver_path.resolve().is_relative_to(overlay_guard.checkout_root(root).resolve()):
                raise ValueError("reviewer manifest must be outside the proposed checkout")
            manifest = overlay_guard.inputs._strict_loads(
                overlay_guard.inputs._read_file(waiver_path, overlay_guard.inputs.MAX_RECEIPT_BYTES))
            if not isinstance(manifest, (dict, list)):
                raise ValueError("invalid waiver manifest")
        violations = overlay_guard.check_protected_paths(
            root, base_sha, head_sha, manifest, toggles={overlay_guard.TOGGLE_KEY: True})
        ok = not violations
        return dict(name="protected_path_gate", argv=argv, returncode=int(not ok),
                    seconds=round(time.monotonic() - start, 3), ran=1, skipped=0, failed=int(not ok),
                    status="passed" if ok else "failed", report={"ok": ok, "enabled": True, "violations": violations})
    except (OSError, ValueError, overlay_guard.inputs.InputError) as error:
        return dict(name="protected_path_gate", argv=argv, returncode=1, seconds=round(time.monotonic() - start, 3),
                    ran=1, skipped=0, failed=1, status="error", error=str(error))


def _decode_signing_key(raw_key, algorithm):
    text = (raw_key.decode("utf-8") if isinstance(raw_key, bytes) else raw_key).strip()
    data = (bytes.fromhex(text) if re.fullmatch(r"[0-9a-fA-F]{64,}", text) and len(text) % 2 == 0
            else text.encode("utf-8"))
    if algorithm == junit_receipt.ED25519 and len(data) != 32:
        raise ValueError("ed25519 signing key must decode to 32 bytes")
    if algorithm == junit_receipt.HMAC and len(data) < 32:
        raise ValueError("hmac-sha256 signing key must be at least 32 bytes")
    return data


def run_signed_junit_gate(root, *, base_sha, head_sha, repo_slug, receipt_path, command, key,
                          runner_id="orbis-verify", algorithm=junit_receipt.HMAC, overlay_paths=(), enabled=True):
    start = time.monotonic()
    if not enabled:
        return _disabled_check("signed_junit_receipt", command)
    toggles = {junit_receipt.TOGGLE_KEY: True}
    try:
        identity = junit_receipt.receipt_identity(root, repo=repo_slug, base_sha=base_sha, head_sha=head_sha,
                                                  runner_id=runner_id, overlay_paths=overlay_paths)
        doc = junit_receipt.run_and_sign(root, command, receipt_path, identity=identity, key=key,
                                         algorithm=algorithm, overlay_paths=overlay_paths, toggles=toggles)
        vkey = junit_receipt.ed25519.public_key(key) if algorithm == junit_receipt.ED25519 else key
        ok = bool(doc) and junit_receipt.verify_receipt(receipt_path, expected=identity, command=command,
                                                        key=vkey, algorithm=algorithm, toggles=toggles)
        return dict(name="signed_junit_receipt", argv=list(command), returncode=int(not ok),
                    seconds=round(time.monotonic() - start, 3), ran=1, skipped=0, failed=int(not ok),
                    status="passed" if ok else "failed", receipt=str(receipt_path))
    except (OSError, ValueError, TypeError) as error:
        return dict(name="signed_junit_receipt", argv=list(command), returncode=1,
                    seconds=round(time.monotonic() - start, 3), ran=1, skipped=0, failed=1,
                    status="failed", error=str(error))


def run_mutation_gate(root, target, command, *, subroot=None, enabled=True, timeout_s=30.0, env=None):
    target_path = Path(target) if Path(target).is_absolute() else Path(root) / target
    root_path = (Path(subroot) if Path(subroot).is_absolute() else Path(root) / subroot) if subroot else Path(root)
    argv = [*PYTHON, _tool_script("mutation_spot_check.py"), "mutate", "--target", str(target_path),
            "--root", str(root_path), "--timeout", str(timeout_s), "--json", "--", *command]
    return _disabled_check("mutation_spot_check", argv) if not enabled else _run_json_tool(
        "mutation_spot_check", argv, ROOT, env=env, expect_enabled=True, expected_status="MUTANT_KILLED")


def _validate_guardrail_args(args, actual_head):
    if args.head_sha is not None and args.head_sha.strip() != actual_head:
        raise ValueError(f"--head-sha ({args.head_sha!r}) does not match checkout HEAD ({actual_head})")
    mut_requested = (args.mutation_target is not None or args.mutation_cmd_json is not None
                     or args.mutation_root is not None)
    mut_cmd = None
    if mut_requested:
        if not (args.mutation_target and str(args.mutation_target).strip()
                and args.mutation_cmd_json and str(args.mutation_cmd_json).strip()):
            raise ValueError("--mutation-target and --mutation-cmd-json must both be provided and non-empty")
        mut_cmd = json.loads(args.mutation_cmd_json)
        if not isinstance(mut_cmd, list) or not mut_cmd or not all(isinstance(s, str) for s in mut_cmd):
            raise ValueError("--mutation-cmd-json must be a non-empty JSON string array")
    return mut_requested, mut_cmd


def run_guardrail_checks(args, *, root=ROOT, head_sha=None, env=None, child_env=None,
                         deadline=None, abort=None, prerequisites_ok=True):
    active = suites.GuardrailRunner(deadline, abort, _launch) if deadline is not None or abort is not None else None
    token = overlay_guard.runner.set(active)
    try:
        return _guardrails(args, root, head_sha, env, child_env, prerequisites_ok)
    except (TimeoutError, InterruptedError) as error:
        return [dict(name="guardrails", argv=[], returncode=124, failed=1, ran=0, skipped=0,
                     seconds=0.0, executed=False, status="error", error=str(error))], {}
    finally:
        overlay_guard.runner.reset(token)


def _guardrails(args, root, head_sha, env, child_env, prerequisites_ok):
    key_env_name = _validate_env_name(getattr(args, "signed_junit_key_env", DEFAULT_SIGNING_KEY_ENV))
    popped_bytes = _pop_signing_keys((DEFAULT_SIGNING_KEY_ENV, key_env_name))
    env_map = _read_guardrail_env(key_env_name, signing_keys=popped_bytes) if env is None else env
    sub_env = _child_env_without((DEFAULT_SIGNING_KEY_ENV, key_env_name), base=child_env)
    env_master = (env_map.get(GUARDRAILS_ENV_PREFIX + "ENABLED") or "").strip()
    master_on = parse_bool_env(env_master, GUARDRAILS_ENV_PREFIX + "ENABLED") if env_master else False
    explicit_guardrails = bool(args.guardrails or args.guardrails_only or master_on)

    def checkout_head():
        if (active := overlay_guard.runner.get()) is not None:
            proc = active.run(["git", "rev-parse", "HEAD"], cwd=root, env=sub_env.copy())
            if proc.returncode:
                raise ValueError("git rev-parse HEAD failed")
            return proc.stdout.decode().strip()
        return subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, env=sub_env).decode().strip()

    actual_head = None
    if args.head_sha is not None or explicit_guardrails or args.sabotage_diff_base or args.signed_junit_receipt:
        actual_head = head_sha or checkout_head()
    mut_requested, mut_cmd = _validate_guardrail_args(args, actual_head)
    if not (explicit_guardrails or args.sabotage_diff_base or args.signed_junit_receipt or mut_requested):
        return [], None
    actual_head = actual_head or head_sha or checkout_head()
    guardrails = load_safety_guardrails(args.toggles_file, env=env_map)
    if explicit_guardrails and guardrails["protected_path_overlay_and_diff_gate"] and not args.sabotage_diff_base:
        raise ValueError("--guardrails requires --sabotage-diff-base while protected_path_overlay_and_diff_gate is enabled")
    out = []
    if args.sabotage_diff_base:
        on = guardrails["protected_path_overlay_and_diff_gate"]
        out.append(run_sabotage_diff_gate(root, args.sabotage_diff_base, actual_head, enabled=on, waivers=args.sabotage_waivers, env=sub_env))
        out.append(run_protected_path_gate(root, args.sabotage_diff_base, actual_head, enabled=on, waivers=args.sabotage_waivers))
    if mut_requested:
        out.append(run_mutation_gate(root, args.mutation_target, mut_cmd, subroot=args.mutation_root,
                                     enabled=guardrails["mutation_and_drift_canaries"], env=sub_env))
    if args.signed_junit_receipt:
        cmd = json.loads(args.signed_junit_cmd_json) if args.signed_junit_cmd_json else [*PYTHON, "-m", "pytest", "--junitxml={junit}", "tests/test_sabotage_guards.py"]
        if not guardrails["signed_junit_merge_receipts"]:
            out.append(_disabled_check("signed_junit_receipt", cmd))
        elif not args.sabotage_diff_base:
            raise ValueError("--signed-junit-receipt requires --sabotage-diff-base")
        elif not prerequisites_ok or any(
                check["returncode"] or check["failed"] or not check["ran"]
                or not check.get("executed", True) for check in out):
            out.append(dict(name="signed_junit_receipt", argv=cmd, returncode=1, seconds=0.0,
                            ran=0, skipped=1, failed=1, status="blocked", executed=False,
                            error="signing requires successful prerequisite checks"))
        else:
            raw_key = env_map.get(key_env_name)
            if not raw_key:
                raise ValueError(f"missing signing key env var {key_env_name}")
            with overlay_guard.signing_checkout(root, args.sabotage_diff_base, actual_head) as (checkout, paths):
                out.append(run_signed_junit_gate(
                    checkout, overlay_paths=paths, base_sha=args.sabotage_diff_base,
                    head_sha=actual_head, repo_slug=args.signed_junit_repo,
                    receipt_path=args.signed_junit_receipt, command=cmd,
                    key=_decode_signing_key(raw_key, args.signed_junit_algorithm),
                    runner_id=args.signed_junit_runner_id, algorithm=args.signed_junit_algorithm, enabled=True))
    if explicit_guardrails and not out:
        raise ValueError("guardrails requested but no guardrail checks were configured")
    return out, guardrails


def _build_parser():
    parser = argparse.ArgumentParser(description=__doc__)
    verify_rust.add_impact_flags(parser)
    add = parser.add_argument
    add("--suite", action="append", help="comma-separated or repeatable (focused suites add to changed paths): "
        + ", ".join(suites.SUITES) + " (default: core)")
    add("--json", type=Path)
    add("--serial", action="store_true", help="stream each command sequentially")
    add("--max-workers", type=suites.positive_int, default=2,
        help="maximum concurrent checks (default: 2)")
    add("--core-timeout", type=suites.positive_int,
        help="shared time limit in seconds, including desktop setup")
    for flag in ("--guardrails", "--guardrails-only"):
        add(flag, action="store_true")
    for flag in ("--toggles-file", "--sabotage-waivers", "--signed-junit-receipt"):
        add(flag, type=Path, default=None)
    for flag, default in (("--sabotage-diff-base", None), ("--head-sha", None), ("--signed-junit-repo", "AriJaeKim/orbis"),
                          ("--signed-junit-runner-id", "orbis-verify"), ("--signed-junit-key-env", DEFAULT_SIGNING_KEY_ENV),
                          ("--signed-junit-cmd-json", None), ("--mutation-target", None), ("--mutation-root", None),
                          ("--mutation-cmd-json", None)):
        add(flag, default=default)
    add("--signed-junit-algorithm", choices=[junit_receipt.HMAC, junit_receipt.ED25519], default=junit_receipt.HMAC)
    return parser


def main(argv=None):
    parser = _build_parser()
    args = parser.parse_args(argv)
    selected = suites.select_suites(parser, args.suite)
    if args.guardrails_only:
        selected = []
    try:
        key_env_name = _validate_env_name(args.signed_junit_key_env)
        signing_keys = _pop_signing_keys((DEFAULT_SIGNING_KEY_ENV, key_env_name))
        guardrail_env = _read_guardrail_env(key_env_name, signing_keys=signing_keys)
        core_env = _child_env_without((DEFAULT_SIGNING_KEY_ENV, key_env_name))
        head = git("rev-parse", "HEAD").decode().strip()
        _validate_guardrail_args(args, head)
    except (ValueError, json.JSONDecodeError) as error:
        print(f"safety guardrails error: {error}", file=sys.stderr)
        return 2
    initial = git("status", "--porcelain", "-z")
    caches, files = bytecode_snapshot(ROOT)
    start = time.monotonic()
    deadline = start + args.core_timeout if args.core_timeout else None
    extra = [n for s in selected for n in suites.SUITES[s]] if selected != ["core"] else []
    plan = verify_rust.impact(args, ROOT, suites.CORE, extra) if not args.guardrails_only else None
    if plan:
        selected = suites.impact_suites(plan)
        verify_rust.print_impact(plan)
    names = [name for suite in selected for name in suites.SUITES[suite]]
    desktop = ROOT / "desktop"
    npm = shutil.which("npm.cmd" if os.name == "nt" else "npm") or "npm"
    commands = {
        "rust": [*PYTHON, "tools/verify_rust.py"],
        "desktop_rust": ["cargo", "test", "--manifest-path", "desktop/src-tauri/Cargo.toml"],
        "desktop_frontend": [npm, "test"],
        "docs": [*PYTHON, "tools/check_docs_links.py"],
        "python": [*PYTHON, "-m", "unittest", "discover", "-s", "tests", "-p", "test_*.py", "-v"],
    }

    if plan and not plan["full"]:
        for package in plan["selected_crates"]:
            commands["rust"].extend(["-p", package])

    def launch(name, emit, abort):
        if name == "web_node":
            return run_web_node(ROOT, env=core_env, emit=emit, deadline=deadline, abort=abort)
        cwd = desktop if name == "desktop_frontend" else ROOT
        return run(name, commands[name], cwd, env=core_env, emit=emit, deadline=deadline, abort=abort)

    abort = suites.Abort()
    preflight = None
    # Web tests import jsdom via desktop/package.json. Python's generated-client
    # test uses the same installation for tsc and otherwise may silently skip.
    dependencies = desktop / "node_modules"
    if (("desktop_frontend" in names and not (dependencies / ".bin" / "vitest").exists())
            or ("web_node" in names and not (dependencies / "jsdom" / "package.json").is_file())
            or ("python" in names and not (dependencies / "typescript" / "bin" / "tsc").is_file())):
        preflight = run("desktop_npm_ci", [npm, "ci", "--no-audit", "--no-fund"], desktop,
                        env=core_env, deadline=deadline, abort=abort)
    if preflight and preflight["returncode"]:
        print("desktop npm ci failed", file=sys.stderr)
        checks = []
    else:
        checks = suites.execute(names, launch, 1 if args.serial else args.max_workers, abort=abort) if names else []
    try:
        guardrail_checks, guardrails = run_guardrail_checks(
            args, root=ROOT, head_sha=head, env=guardrail_env, child_env=core_env,
            deadline=deadline, abort=abort,
            prerequisites_ok=(not (preflight and preflight["returncode"]) and len(checks) == len(names)
                              and all(not c["returncode"] and not c["failed"] and c.get("executed", True)
                                      for c in checks)))
    except (OSError, ValueError, json.JSONDecodeError, junit_receipt.gate.InputError) as error:
        print(f"safety guardrails error: {error}", file=sys.stderr)
        return 2
    seconds = round(time.monotonic() - start, 3)
    final_caches, final_files = bytecode_snapshot(ROOT)
    added = sorted(final_caches - caches)
    changed = sorted(k for k, v in final_files.items() if files.get(k) != v)
    drift = head != git("rev-parse", "HEAD").decode().strip() or initial != git("status", "--porcelain", "-z")
    report = suites.receipt(selected, checks, head=head, initial=initial, drift=drift, added=added,
                            changed=changed, preflight=preflight, seconds=seconds,
                            guardrail_checks=guardrail_checks if guardrails is not None else None)
    if plan:
        report["impact"] = plan
        if not plan["full"]:
            report.update(changed_base=plan["base"], changed_path_count=plan["changed_path_count"])
    if guardrails is not None:
        report["safety_guardrails"] = guardrails
    destination = args.json
    with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", suffix=".json",
                                     dir=destination.parent if destination else None, delete=False) as f:
        json.dump(report, f, indent=2)
        f.write("\n")
    if destination:
        os.replace(f.name, destination)
    label = "CORE" if report["core_lane"] == "full_core" else "Focused"
    if args.guardrails_only:
        label = "GUARDRAILS"
    print(f"{label} {report['status']} at {head}. {suites.totals(report['checks'])}. Receipt: {destination or f.name}")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    raise SystemExit(main())
