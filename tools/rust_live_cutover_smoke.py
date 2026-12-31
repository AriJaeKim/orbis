"""Headless, offline smoke check for an opt-in Rust Fleet Watch install, with a rollback snapshot first.

    python -I -B -X utf8 tools/rust_live_cutover_smoke.py [--rust-bin-dir DIR] [--skill-dir DIR]
        [--config-dir DIR] [--backup-root DIR] [--dry-run] [--now EPOCH]

Three steps, one deterministic JSON receipt on stdout (sorted keys, strict JSON, no timings, no temp paths):

  rollback  SHA-256 of the live install.json (<skill>/daemon/install.json), settings.json (<config>/settings.json)
            and .claude.json (beside the default ~/.claude, or inside a custom config folder). Without --dry-run each present file is copied into <backup-root>/<UTC stamp>/ with a manifest.json
            and the copy's hash is checked against the original. The live files are only read, never written.
  binaries  fleet-watch, fw-hooks (fw-hook-shim is accepted as its build name), fw-mcp and fw-daemon in
            --rust-bin-dir: "ok" when present and executable, "failed" when the folder was given but the binary is
            missing or not executable, "skipped" when no folder was given. Never a 0 or an empty "ok".
  smoke     in a throwaway skill folder (synthetic usage readings):
            fleet-watch status --json --check-health --compact (retried without --compact, reported as
            "unsupported", when the binary rejects it as an invalid argument), fw-hooks --module usage_hook hook
            dispatch, and fw-mcp stdio initialize + tools/list. Children get the temp folder as HOME, config and
            skill dir, a closed-off stdin pipe, and on Windows CREATE_NO_WINDOW, so no window opens and no live
            file is touched. A step whose binary is not "ok" is "skipped", never passed.

Verdict: "pass" when every smoke step passed, "skipped" when none ran, else "fail" (exit 1). Strictly offline.
"""
import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time

EXE = ".exe" if os.name == "nt" else ""
# Logical binary -> accepted file stems, first match wins (fw-hook-shim is the cargo [[bin]] name of fw-hooks).
BINARIES = {
    "fleet-watch": ("fleet-watch",),
    "fw-hooks": ("fw-hooks", "fw-hook-shim"),
    "fw-mcp": ("fw-mcp",),
    "fw-daemon": ("fw-daemon",),
}
ROLLBACK_FILES = ("install.json", "settings.json", ".claude.json")
CLAUDE_DIR = ".claude"
MANIFEST = "manifest.json"
STAMP_FORMAT = "%Y%m%dT%H%M%SZ"
CHILD_TIMEOUT_S = 30
EXIT_INVALID_ARGS = 2  # fleet-watch's EXIT_INVALID_ARGS (rust/crates/fw-cli/src/lib.rs)
HEALTH_EXIT_CODES = (0, 1)  # status --check-health exits 1 on an unhealthy snapshot; both are well-formed answers
STATUS_ARGS = ("status", "--json", "--check-health")
COMPACT_FLAG = "--compact"
MCP_LIST_ID = 2
CREATE_NO_WINDOW = 0x08000000
TEMP_TOKEN = "<tmp>"
SCHEMA = "rust-live-cutover-smoke/1"


MCP_PROTOCOL = "2025-06-18"
QUEUE_ITEMS = 12
READING_ROWS = 48
READING_STEP_S = 1800


def _iso(epoch):
    return time.strftime("%Y-%m-%dT%H:%M:%S+00:00", time.gmtime(epoch))


def build_fixture(folder, now):
    """Write the synthetic skill folder under folder; the same now always gives byte-identical files.

    Returns {"skill": folder, "queue": path of work-queue.md}.
    """
    now = int(now)
    daemon = os.path.join(folder, "daemon")
    os.makedirs(daemon, exist_ok=True)
    window = {"pct": 40.0, "resets_at_epoch": now + 3 * 86400}
    status = {
        "updated_at": _iso(now), "interval_s": 120, "error": None,
        "pace_line": "USAGE PACE | weekly ~40.0% (even-pace ceiling 45.0%) | session ~12.5% | OK: on pace",
        "meters": {name: {"ok": True, "stale": False, "as_of": _iso(now), "checked_at": _iso(now),
                          "five_hour": {"pct": 12.5, "resets_at_epoch": now + 3600}, "seven_day": dict(window)}
                   for name in ("claude", "codex")},
    }
    config = {"timezone": "UTC", "weekly_reset": "Fri 13:00"}
    readings = ["# synthetic readings for the cutover benchmark"]
    for i in range(READING_ROWS):
        at = now - (READING_ROWS - i) * READING_STEP_S
        readings.append(f"{_iso(at)},weekly,{round(10 + i * 0.6, 1)},five_hour,{(i * 7) % 100}")
    queue = ["# To-Do", "## FW"]
    for i in range(QUEUE_ITEMS):
        state = ("ready", "in progress", "blocked")[i % 3]
        queue.append(f"- **Synthetic task {i}** | owner: Dev | state: {state} | next: Run checks "
                     f"| updated: {_iso(now - i * 600)[:16].replace('T', ' ')} UTC")
    files = {
        os.path.join(daemon, "status.json"): json.dumps(status, indent=1, sort_keys=True) + "\n",
        os.path.join(folder, "config.json"): json.dumps(config, indent=1, sort_keys=True) + "\n",
        os.path.join(folder, "readings.csv"): "\n".join(readings) + "\n",
        os.path.join(folder, "work-queue.md"): "\n".join(queue) + "\n",
    }
    for path, text in files.items():
        with open(path, "w", encoding="utf-8", newline="\n") as fh:
            fh.write(text)
        os.utime(path, (now, now))
    return {"skill": folder, "queue": os.path.join(folder, "work-queue.md")}


def _has_prompt_context(out):
    """The synthetic usage fixture must produce context for this prompt."""
    if not out.strip():
        return False
    doc = json.loads(out.decode("utf-8"))
    envelope = doc.get("hookSpecificOutput") if isinstance(doc, dict) else None
    if not isinstance(envelope, dict) or envelope.get("hookEventName") != "UserPromptSubmit":
        return False
    context = envelope.get("additionalContext")
    return isinstance(context, str) and bool(context.strip())


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 16), b""):
            digest.update(chunk)
    return digest.hexdigest()


def default_config_dir():
    return os.path.abspath(os.environ.get("CLAUDE_CONFIG_DIR") or os.path.join(os.path.expanduser("~"), CLAUDE_DIR))


def default_skill_dir(config_dir):
    return os.path.join(config_dir, "skills", "usage-ledger")


def rollback_targets(skill_dir, config_dir):
    """{name: live path}, placed the way install.py places them (claude_json_path)."""
    default_cfg = os.path.normcase(os.path.abspath(os.path.join(os.path.expanduser("~"), CLAUDE_DIR)))
    custom = os.path.normcase(os.path.abspath(config_dir)) != default_cfg
    claude_json = os.path.join(config_dir if custom else os.path.dirname(os.path.abspath(config_dir)), ".claude.json")
    return {"install.json": os.path.join(skill_dir, "daemon", "install.json"),
            "settings.json": os.path.join(config_dir, "settings.json"),
            ".claude.json": claude_json}


def snapshot(targets, backup_root, stamp, dry_run):
    """Hash each target; unless dry_run, copy the present ones into backup_root/stamp and verify each copy."""
    files = {}
    for name in ROLLBACK_FILES:
        path = targets[name]
        if not os.path.isfile(path):
            files[name] = {"status": "missing", "sha256": None, "bytes": None}
            continue
        try:
            files[name] = {"status": "present", "sha256": sha256_file(path), "bytes": os.path.getsize(path)}
        except OSError as exc:
            files[name] = {"status": "unreadable", "sha256": None, "bytes": None, "reason": type(exc).__name__}
    result = {"dry_run": bool(dry_run), "stamp": stamp, "files": files, "backup": None}
    if dry_run:
        return result
    folder = os.path.join(backup_root, stamp)
    os.makedirs(folder, exist_ok=False)  # never merge into an earlier snapshot
    verified = True
    for name, row in files.items():
        if row["status"] != "present":
            continue
        dest = os.path.join(folder, name)
        try:
            shutil.copy2(targets[name], dest)
            row["backup_ok"] = sha256_file(dest) == row["sha256"]
        except OSError as exc:
            row["backup_ok"] = False
            row["backup_error"] = type(exc).__name__
        verified = verified and row["backup_ok"]
    manifest = {"schema": SCHEMA, "stamp": stamp,
                "files": {n: {"source": targets[n], "sha256": r["sha256"]} for n, r in files.items()}}
    try:
        with open(os.path.join(folder, MANIFEST), "w", encoding="utf-8", newline="\n") as fh:
            fh.write(json.dumps(manifest, indent=1, sort_keys=True) + "\n")
    except OSError as exc:
        verified = False
        result["backup_error"] = type(exc).__name__
    result["backup"] = {"folder": stamp, "verified": verified}
    return result


def _executable(path):
    if not os.path.isfile(path):
        return False
    if os.name == "nt":
        return path.lower().endswith(EXE)
    return os.access(path, os.X_OK)


def check_binaries(bin_dir):
    """{logical name: row}; row status ok / failed / skipped, path the file found (or null)."""
    rows = {}
    for name, stems in BINARIES.items():
        if not bin_dir:
            rows[name] = {"status": "skipped", "reason": "no --rust-bin-dir given", "file": None, "path": None}
            continue
        found = next((os.path.join(bin_dir, s + EXE) for s in stems if os.path.isfile(os.path.join(bin_dir, s + EXE))),
                     None)
        if found is None:
            rows[name] = {"status": "failed", "reason": "binary not found", "file": None, "path": None}
        elif not _executable(found):
            rows[name] = {"status": "failed", "reason": "not executable", "file": os.path.basename(found), "path": None}
        else:
            rows[name] = {"status": "ok", "reason": None, "file": os.path.basename(found), "path": found}
    return rows


def child_env(tmp):
    """A minimal environment that points every home/config/skill lookup at tmp."""
    env = {k: os.environ[k] for k in ("SYSTEMROOT", "SystemRoot", "WINDIR", "PATH", "TEMP", "TMP", "PATHEXT")
           if k in os.environ}
    skill = os.path.join(tmp, "skill")
    env.update({"HOME": tmp, "USERPROFILE": tmp, "APPDATA": tmp, "LOCALAPPDATA": tmp,
                "CLAUDE_CONFIG_DIR": os.path.join(tmp, CLAUDE_DIR),
                "FW_SKILL_DIR": skill, "FLEET_WATCH_SKILL_DIR": skill, "NO_COLOR": "1"})
    return env


def _run(cmd, stdin_bytes, env, cwd, *, timeout_s=CHILD_TIMEOUT_S, stderr=subprocess.PIPE):
    kwargs = {"creationflags": CREATE_NO_WINDOW} if os.name == "nt" else {}
    proc = subprocess.run(cmd, input=stdin_bytes, stdout=subprocess.PIPE, stderr=stderr, env=env, cwd=cwd,
                          timeout=timeout_s, check=False, **kwargs)
    return proc.returncode, proc.stdout


def _step(status, reason=None, **extra):
    row = {"status": status, "reason": reason}
    row.update(extra)
    return row


def _guard(fn):
    try:
        return fn()
    except subprocess.TimeoutExpired:
        return _step("fail", "timeout")
    except (OSError, subprocess.SubprocessError, ValueError, UnicodeDecodeError) as exc:
        return _step("fail", type(exc).__name__)


def smoke_status(cmd, skill, now_iso, env, cwd):
    tail = ["--skill-dir", skill, "--now", now_iso]

    def go():
        compact = "supported"
        code, out = _run(list(cmd) + list(STATUS_ARGS) + [COMPACT_FLAG] + tail, b"", env, cwd)
        if code == EXIT_INVALID_ARGS:
            compact = "unsupported"
            code, out = _run(list(cmd) + list(STATUS_ARGS) + tail, b"", env, cwd)
        if code not in HEALTH_EXIT_CODES:
            return _step("fail", f"exit code {code}", compact=compact, exit_code=code)
        doc = json.loads(out.decode("utf-8"))
        if not isinstance(doc, dict):
            return _step("fail", "status output is not a JSON object", compact=compact, exit_code=code)
        return _step("pass", compact=compact, exit_code=code, healthy=code == 0, keys=sorted(doc))
    return _guard(go)


def smoke_hook(cmd, skill, env, cwd):
    payload = json.dumps({"hook_event_name": "UserPromptSubmit", "session_id": "cutover-smoke"}).encode("utf-8")

    def go():
        code, out = _run(list(cmd) + ["--module", "usage_hook", "--skill-dir", skill], payload, env, cwd)
        if code != 0:
            return _step("fail", f"exit code {code}", exit_code=code)
        if not _has_prompt_context(out):
            return _step("fail", "missing UserPromptSubmit context", exit_code=code, answered=False)
        return _step("pass", exit_code=code, answered=True)
    return _guard(go)


def mcp_list_request():
    msgs = [{"jsonrpc": "2.0", "id": 1, "method": "initialize",
             "params": {"protocolVersion": MCP_PROTOCOL, "capabilities": {},
                        "clientInfo": {"name": "rust-live-cutover-smoke", "version": "0"}}},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": MCP_LIST_ID, "method": "tools/list", "params": {}}]
    return "".join(json.dumps(m) + "\n" for m in msgs).encode("utf-8")


def smoke_mcp(cmd, skill, queue, env, cwd):
    def go():
        code, out = _run(list(cmd) + ["--skill-dir", skill, "--queue-file", queue], mcp_list_request(), env, cwd)
        replies = {}
        for line in out.splitlines():
            if line.strip():
                msg = json.loads(line.decode("utf-8"))
                if isinstance(msg, dict) and msg.get("id") in (1, MCP_LIST_ID):
                    replies[msg["id"]] = msg
        init, listed = replies.get(1), replies.get(MCP_LIST_ID)
        if not init or "result" not in init:
            return _step("fail", "no initialize result", exit_code=code)
        if not listed or "result" not in listed:
            return _step("fail", "no tools/list result", exit_code=code)
        tools = listed["result"].get("tools") if isinstance(listed["result"], dict) else None
        if not isinstance(tools, list) or not tools:
            return _step("fail", "tools/list is empty", exit_code=code)
        names = sorted(str(t.get("name")) for t in tools if isinstance(t, dict))
        return _step("pass", exit_code=code, server=init["result"].get("serverInfo"), tools=names)
    return _guard(go)


def run_smoke(binaries, now, commands=None):
    """The smoke rows. commands ({logical name: command list}, tests) wins over a binary row's path."""
    commands = commands or {}

    def cmd_for(name):
        if name in commands:
            return commands[name]
        row = binaries.get(name) or {}
        return [row["path"]] if row.get("status") == "ok" else None

    steps = {}
    with tempfile.TemporaryDirectory(prefix="fw-live-smoke-") as tmp:
        skill = os.path.join(tmp, "skill")
        os.makedirs(os.path.join(tmp, CLAUDE_DIR))
        fixture = build_fixture(skill, now)
        env, now_iso = child_env(tmp), _iso(now)
        plan = (("status", "fleet-watch", lambda c: smoke_status(c, skill, now_iso, env, tmp)),
                ("hook", "fw-hooks", lambda c: smoke_hook(c, skill, env, tmp)),
                ("mcp", "fw-mcp", lambda c: smoke_mcp(c, skill, fixture["queue"], env, tmp)))
        for step, name, fn in plan:
            cmd = cmd_for(name)
            steps[step] = fn(cmd) if cmd else _step("skipped", f"{name} not ok")
        steps = json.loads(json.dumps(steps).replace(json.dumps(tmp)[1:-1], TEMP_TOKEN))
    return steps


def verdict(steps, binaries=None, rollback=None):
    if rollback and isinstance(rollback.get("backup"), dict) and rollback["backup"].get("verified") is False:
        return "fail"
    if binaries and any(r.get("status") == "failed" for r in binaries.values()):
        return "fail"
    states = [s["status"] for s in steps.values()]
    if any(s == "fail" for s in states):
        return "fail"
    if all(s == "skipped" for s in states):
        return "skipped"
    return "pass" if all(s == "pass" for s in states) else "partial"


def receipt(rollback, binaries, steps, now):
    """The deterministic receipt; receipt_sha256 is over the canonical JSON of everything else."""
    body = {"schema": SCHEMA, "now": _iso(now), "headless": True,
            "child_window_flag": "CREATE_NO_WINDOW" if os.name == "nt" else None,
            "network": "none", "rollback": rollback,
            "binaries": {n: {k: v for k, v in r.items() if k != "path"} for n, r in binaries.items()},
            "smoke": steps, "verdict": verdict(steps, binaries, rollback)}
    body["receipt_sha256"] = hashlib.sha256(canonical(body).encode("utf-8")).hexdigest()
    return body


def canonical(doc):
    return json.dumps(doc, sort_keys=True, separators=(",", ":"), allow_nan=False)


def run(skill_dir, config_dir, rust_bin_dir=None, backup_root=None, dry_run=False, now=None, commands=None):
    now = int(time.time()) if now is None else int(now)
    stamp = time.strftime(STAMP_FORMAT, time.gmtime(now))
    backup_root = backup_root or os.path.join(skill_dir, "daemon", "cutover-backups")
    rollback = snapshot(rollback_targets(skill_dir, config_dir), backup_root, stamp, dry_run)
    binaries = check_binaries(rust_bin_dir)
    return receipt(rollback, binaries, run_smoke(binaries, now, commands), now)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--skill-dir", metavar="DIR", help="live skill folder (default <config>/skills/usage-ledger)")
    parser.add_argument("--config-dir", metavar="DIR", help="Claude config folder (default CLAUDE_CONFIG_DIR or ~/.claude)")
    parser.add_argument("--rust-bin-dir", metavar="DIR", help="folder holding the Rust binaries (default: skipped)")
    parser.add_argument("--backup-root", metavar="DIR", help="snapshot root (default <skill>/daemon/cutover-backups)")
    parser.add_argument("--dry-run", action="store_true", help="hash the rollback files but copy nothing")
    parser.add_argument("--now", type=int, metavar="EPOCH", help="clock for the stamp and fixture (default: now)")
    args = parser.parse_args(argv)
    config_dir = os.path.abspath(args.config_dir) if args.config_dir else default_config_dir()
    skill_dir = os.path.abspath(args.skill_dir) if args.skill_dir else default_skill_dir(config_dir)
    try:
        report = run(skill_dir, config_dir, args.rust_bin_dir, args.backup_root, args.dry_run, args.now)
    except FileExistsError:
        parser.exit(2, "rust_live_cutover_smoke: a snapshot with this stamp already exists\n")
    sys.stdout.write(json.dumps(report, sort_keys=True, indent=1, allow_nan=False) + "\n")
    return 1 if report["verdict"] in ("fail", "partial") else 0


if __name__ == "__main__":
    raise SystemExit(main())
