"""Run the daemon dependency guard and Cargo as one supervised CORE check."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
SCC_TIMEOUT_S = 120
CARGO_TEST_TIMEOUT_S = 1800
VERIFIER_HELPERS = {
    "tools/signed_junit_receipt.py", "tools/protected_path_overlay.py",
    "tools/mutation_checks.py", "tools/checkout_imports.py", "tools/run_smoke_shard.py",
}


def add_impact_flags(parser):
    parser.add_argument("--changed-only", action="store_true",
                        help="focus on changes since origin/dev plus staged, unstaged and untracked files")
    parser.add_argument("--base-sha", help="enable change selection against this commit or ref")
    parser.add_argument("--full", action="store_true", help="override filtering and run the full workspace")


def changed_paths(root, base):
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=root, stderr=subprocess.PIPE, timeout=20)

    commit = git("rev-parse", "--verify", "--end-of-options", base + "^{commit}").decode("utf-8", errors="replace").strip()
    # Include both sides of moves, even across suite boundaries. Keep index
    # changes when the working tree happens to restore HEAD's contents.
    paths = set()
    for args in ((commit + "...HEAD",), ("--cached", "HEAD"), ()):
        paths.update(git("diff", "--name-only", "--no-renames", "-z", *args, "--").split(b"\0"))
    paths.update(git("ls-files", "--others", "--exclude-standard", "-z").split(b"\0"))
    return {p.decode("utf-8", errors="replace") for p in paths if p}


def workspace(root):
    raw = subprocess.check_output(["cargo", "metadata", "--no-deps", "--format-version", "1"],
                                  cwd=root / "rust", stderr=subprocess.PIPE, timeout=30)
    data = json.loads(raw)
    packages = data["packages"]
    if not packages or {p["id"] for p in packages} != set(data["workspace_members"]):
        raise ValueError("incomplete workspace")
    owners = {Path(p["manifest_path"]).parent.relative_to(root).as_posix() + "/": p["name"]
              for p in packages}
    reverse = {name: set() for name in owners.values()}
    if len(reverse) != len(packages):
        raise ValueError("ambiguous workspace")
    for package in packages:
        for dep in package["dependencies"]:
            # Cargo retains the original package name for renamed dependencies.
            if dep.get("path") and dep["name"] in reverse:
                reverse[dep["name"]].add(package["name"])
    return owners, reverse


def affected(paths, owners, reverse):
    crates, checks = set(), set()
    core_tests = False
    prefixes = sorted(owners, key=len, reverse=True)
    for path in sorted(paths):
        filename = path.rsplit("/", 1)[-1]
        if (filename in {"Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml"}
                or ".cargo" in path.split("/")):
            raise ValueError(f"workspace configuration {path!r}")
        if path.startswith(("tests/support/", "tests/fixtures/")):
            raise ValueError(f"shared test input {path!r}")
        if path in VERIFIER_HELPERS or (path.startswith(("tools/verify", "tools/scc_"))
                                        and path.endswith(".py")):
            raise ValueError(f"verification harness {path!r}")
        prefix = next((p for p in prefixes if path.startswith(p)), None)
        if prefix:
            crates.add(owners[prefix])
            # fw-core's child_env integration test scans every crate's sources.
            if prefix.startswith("rust/crates/") and path.startswith(prefix + "src/"):
                core_tests = True
        elif (path.startswith("tools/") and path.endswith(".py")) or path.startswith("tools/ai_lint/"):
            checks.update(("python", "docs"))
        elif path == "tools/lint_sources.mjs":
            checks.update(("python", "web_node"))
        elif path.startswith("tests/") and path.endswith(".py"):
            checks.add("python")
        elif path.startswith("tests/") and path.endswith((".test.js", ".test.cjs", ".test.mjs")):
            checks.update(("python", "web_node"))
        elif path.startswith("web/"):
            # The daemon embeds assets and desktop parity tests read them directly.
            crates.add("fw-daemon")
            checks.add("desktop_frontend")
        elif path.startswith("desktop/src-tauri/"):
            # Frontend tests read Tauri configuration and native route definitions.
            checks.update(("desktop_rust", "desktop_frontend", "python", "web_node"))
        elif path.startswith("desktop/src/"):
            checks.update(("desktop_frontend", "python", "web_node"))
        elif path.startswith("docs/") and path.endswith(".md"):
            checks.update(("docs", "python"))
            if path == "docs/custom-core-template.md":
                crates.add("fw-daemon")
            elif path == "docs/FEATURE_CATALOG.md":
                checks.add("web_node")
            elif path == "docs/HOOKS_AUTOCLEAR.md":
                core_tests = True
        else:
            raise ValueError(f"unmapped path {path!r}")
    pending = list(crates)
    while pending:
        new = reverse[pending.pop()] - crates
        crates.update(new)
        pending.extend(new)
    # Test inputs do not change the library used by downstream crates.
    if core_tests:
        crates.add("fw-core")
    if crates:
        checks.update(("rust", "python"))
        # Desktop is a separate workspace. Node contract tests also read Rust source.
        if crates & {"fw-cli", "fw-contract"}:
            checks.update(("desktop_rust", "desktop_frontend"))
        if crates & {"fw-daemon", "fw-http-proto", "fw-contract"}:
            checks.add("web_node")
    return crates, checks


def impact(args, root, available=("rust",), extra=()):
    if not (args.full or args.changed_only or args.base_sha is not None):
        return None
    base = args.base_sha if args.base_sha is not None else "origin/dev"
    paths = reverse = None
    full = True
    try:
        owners, reverse = workspace(root)
        if args.full:
            reason = "--full requested"
        else:
            paths = changed_paths(root, base)
            if not paths:
                reason = "no changed paths"
            else:
                crates, checks = affected(paths, owners, reverse)
                checks.update(extra)
                if "rust" in extra and not crates:
                    crates = set(reverse)
                reason = f"{len(paths)} changed path(s) against {base!r} including local changes"
                if crates:
                    reason += " with reverse dependencies"
                if extra:
                    reason += " plus explicitly requested suites"
                full = False
    except (OSError, subprocess.SubprocessError, KeyError, TypeError, AttributeError, ValueError) as error:
        reason = f"cannot narrow verification ({error})"
    if full:
        crates, checks = set(reverse or ()), set(available)
    summary = dict(full=full, reason=reason, base=None if args.full else base,
                   changed_path_count=len(paths) if paths is not None else None,
                   selected_crates=sorted(crates) if reverse else ["--workspace"],
                   skipped_crates=sorted(set(reverse or ()) - crates),
                   selected_suites=[n for n in available if n in checks],
                   skipped_suites=[n for n in available if n not in checks])
    return summary


def print_impact(summary):
    print("Impact " + json.dumps(summary, sort_keys=True), flush=True)
    print(("Full" if summary["full"] else "Focused") + " verification: " + summary["reason"])
    for kind in ("crates", "suites"):
        for action in ("selected", "skipped"):
            print(f"{action} {kind}: {', '.join(summary[action + '_' + kind]) or 'none'}", flush=True)


def main(argv=()):
    parser = argparse.ArgumentParser(description=__doc__)
    add_impact_flags(parser)
    parser.add_argument("-p", "--package", action="append", help="test a workspace package (repeatable)")
    args = parser.parse_args(argv)
    if args.package and (args.changed_only or args.base_sha is not None or args.full):
        parser.error("--package cannot be combined with --changed-only, --base-sha or --full")
    plan = impact(args, ROOT)
    packages = args.package
    if plan:
        print_impact(plan)
        if not plan["selected_suites"]:
            return 0
        packages = None if plan["full"] else plan["selected_crates"]
    try:
        check = subprocess.run(
            [sys.executable, "-I", "-B", "-X", "utf8", "tools/scc_ratchet.py", "--check"],
            cwd=ROOT, check=False, timeout=SCC_TIMEOUT_S,
        )
        if check.returncode:
            return check.returncode
        # Run from rust/ so that Cargo discovers the workspace linker configuration.
        scope = [arg for name in packages for arg in ("-p", name)] if packages else ["--workspace"]
        # A model configured on this host must not change test outcomes. Tests that
        # need one set it on their own child process.
        os.environ.pop("FW_DECISION_MODEL_DIR", None)
        return subprocess.run(
            ["cargo", "test", *scope, "--locked"],
            cwd=ROOT / "rust", check=False, timeout=CARGO_TEST_TIMEOUT_S,
        ).returncode
    except subprocess.TimeoutExpired as exc:
        print(f"verify_rust timed out: {exc}", file=sys.stderr)
        return 124
    except OSError as exc:
        print(f"verify_rust failed to launch command: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
