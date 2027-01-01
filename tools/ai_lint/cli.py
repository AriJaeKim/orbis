"""Unified CLI for tools/ai_lint (Q101-Q402 / FWL001-FWL008).

Exit codes:
  0: clean (no policy violations)
  1: policy violation(s)
  2: malformed syntax, missing git base, or inventory error
"""

from __future__ import annotations

import argparse
from pathlib import Path
import sys
import traceback

if __package__ is None or __package__ == "":
    sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from tools.ai_lint.common import (
    BASELINE_PATH,
    Diagnostic,
    LintError,
    REPO_ROOT,
    RULE_ALIASES,
    SUPPORTED_RULES,
    format_jsonl,
    git_changed_files,
    git_list_files,
    git_show_many,
    git_show_text,
    iter_files,
    load_baseline,
    load_baseline_text,
    read_text_lf,
    rel_posix,
    resolve_commit,
    save_baseline,
)
from tools.ai_lint.contract_rules import check_q301, parse_catalog_entries
from tools.ai_lint.duplication_rules import check_fwl008, check_q402
from tools.ai_lint.python_rules import PYTHON_DIRS, check_python_file
from tools.ai_lint.rust_rules import (
    RUST_DIRS,
    check_fwl002,
    check_fwl003,
    check_fwl007,
    check_q101,
    scan_allow_attrs,
    scan_long_rust_functions,
    scan_unread_constants,
)
from tools.ai_lint.web_eslint_rules import check_q102, scan_web_inner_html


def _expand_rules(raw_rules: list[str] | None) -> set[str] | None:
    if not raw_rules:
        return None
    expanded: set[str] = set()
    for r in raw_rules:
        key = r.strip().upper()
        if key not in SUPPORTED_RULES:
            raise LintError(f"unknown rule {r!r}; supported: {', '.join(sorted(SUPPORTED_RULES))}")
        expanded.add(key)
        if key in RULE_ALIASES:
            expanded.add(RULE_ALIASES[key])
    return expanded


def _build_baseline(root: Path) -> dict[str, object]:
    rust_files = iter_files(root, RUST_DIRS, (".rs",))
    allow_keys: set[str] = set()
    long_fns: dict[str, int] = {}
    unread_consts: set[str] = set()
    for path in rust_files:
        rel = path.resolve().relative_to(root.resolve()).as_posix()
        text = read_text_lf(path)
        for item in scan_allow_attrs(text, rel):
            allow_keys.add(f"{item['path']}|{item['symbol']}|{item['lint']}|{item['cfg']}")
        if "/tests/" not in rel and not rel.endswith("_tests.rs"):
            for name, _, _, span in scan_long_rust_functions(text, rel):
                long_fns[f"{rel}::{name}"] = span
    for rel, _, _, name in scan_unread_constants(rust_files, root):
        unread_consts.add(f"{rel}::{name}")
    inner_html = {rel: len(sites) for rel, sites in scan_web_inner_html(root).items()}
    catalog_path = root / "docs/FEATURE_CATALOG.md"
    catalog = {}
    if catalog_path.is_file():
        for (domain, feat), rank in parse_catalog_entries(read_text_lf(catalog_path)).items():
            catalog[f"{domain}::{feat}"] = rank
    return {
        "schema_version": 1,
        "allow_keys": sorted(allow_keys),
        "long_rust_functions": dict(sorted(long_fns.items())),
        "unread_constants": sorted(unread_consts),
        "web_inner_html": dict(sorted(inner_html.items())),
        "catalog_ranks": dict(sorted(catalog.items())),
    }


def _load_effective_baseline(root: Path, resolved_base: str | None, baseline_path: Path, explicit_baseline: bool) -> dict[str, object]:
    # Never trust a PR's own working-tree baseline when comparing against --base-sha.
    if resolved_base and not explicit_baseline:
        base_raw = git_show_text(root, resolved_base, "tools/ai_lint/baseline.json")
        if base_raw is not None:
            return load_baseline_text(base_raw, f"{resolved_base}:tools/ai_lint/baseline.json")
        return {}
    return load_baseline(baseline_path, required=explicit_baseline)


def _list_repo_files(root: Path, resolved_rev: str | None, subdirs: tuple[str, ...], suffixes: tuple[str, ...]) -> list[Path]:
    if resolved_rev:
        return [root / rel for rel in git_list_files(root, resolved_rev, subdirs, suffixes)]
    return iter_files(root, subdirs, suffixes)


def _load_rev_contents(root: Path, resolved_rev: str | None, files: list[Path], *, strict: bool = False) -> dict[str, str] | None:
    if not resolved_rev:
        return None
    return git_show_many(root, resolved_rev, [rel_posix(p, root) for p in files], strict=strict)


def _collect_diagnostics(
    root: Path,
    *,
    base_sha: str | None,
    head_sha: str | None,
    run_all: bool,
    rules: set[str] | None,
    baseline_path: Path,
    explicit_baseline: bool,
) -> list[Diagnostic]:
    if not root.is_dir():
        raise LintError(f"repository root not found: {root}")
    want = lambda r: rules is None or r in rules or RULE_ALIASES.get(r, "") in rules
    resolved_base = resolve_commit(root, base_sha) if base_sha else None
    resolved_head = resolve_commit(root, head_sha) if head_sha else None
    baseline = _load_effective_baseline(root, resolved_base, baseline_path, explicit_baseline)
    diags: list[Diagnostic] = []

    changed: set[str] | None = None
    if resolved_base and not run_all:
        changed = set(git_changed_files(root, resolved_base, resolved_head))

    rust_files = _list_repo_files(root, resolved_head, RUST_DIRS, (".rs",))
    if changed is not None:
        scoped_rust = [p for p in rust_files if rel_posix(p, root) in changed]
    else:
        scoped_rust = rust_files
    all_head_rust = _load_rev_contents(root, resolved_head, rust_files, strict=True)
    head_rust = (
        {rel: all_head_rust[rel] for rel in (rel_posix(p, root) for p in scoped_rust)}
        if all_head_rust is not None
        else None
    )

    if scoped_rust and (want("Q101") or want("FWL001")):
        base_texts: dict[str, str] | None = None
        if resolved_base:
            base_texts = git_show_many(root, resolved_base, [rel_posix(p, root) for p in scoped_rust], strict=False)
        raw_keys = baseline.get("allow_keys", [])
        bkeys = {tuple(str(x).split("|", 3)) for x in raw_keys if isinstance(x, str) and x.count("|") == 3}
        diags.extend(check_q101(
            scoped_rust, root,
            base_texts=base_texts,
            baseline_keys=bkeys if base_texts is None else None,
            file_contents=head_rust,
        ))

    if scoped_rust and want("FWL002"):
        bfns = baseline.get("long_rust_functions")
        diags.extend(check_fwl002(scoped_rust, root, bfns if isinstance(bfns, dict) else None, file_contents=head_rust))

    if rust_files and want("FWL003"):
        bconsts: set[str] | None = None
        if isinstance(baseline.get("unread_constants"), list):
            bconsts = set(baseline.get("unread_constants", []))
        elif resolved_base:
            base_rust_files = _list_repo_files(root, resolved_base, RUST_DIRS, (".rs",))
            base_rust_all = _load_rev_contents(root, resolved_base, base_rust_files, strict=True)
            bconsts = {f"{rel}::{name}" for rel, _, _, name in scan_unread_constants(base_rust_files, root, file_contents=base_rust_all)}
        diags.extend(check_fwl003(rust_files, root, bconsts, file_contents=all_head_rust))

    if rust_files and want("FWL007"):
        diags.extend(check_fwl007(rust_files, root, file_contents=all_head_rust))

    py_files = _list_repo_files(root, resolved_head, PYTHON_DIRS, (".py",))
    if changed is not None:
        py_files = [p for p in py_files if rel_posix(p, root) in changed]
    if any(want(r) for r in ("Q201", "FWL004", "FWL005", "FWL006", "Q401")):
        head_py = _load_rev_contents(root, resolved_head, py_files, strict=True)
        for p in py_files:
            rel = rel_posix(p, root)
            override = head_py[rel] if head_py is not None else None
            diags.extend(check_python_file(p, root, rules, text_override=override))

    if want("Q102"):
        base_eslint = git_show_text(root, resolved_base, "desktop/eslint.config.js") if resolved_base else None
        base_inner = baseline.get("web_inner_html") if isinstance(baseline.get("web_inner_html"), dict) else None
        diags.extend(check_q102(root, base_eslint_text=base_eslint, base_inner_html=base_inner, head_sha=resolved_head))

    if want("Q301"):
        bcat = baseline.get("catalog_ranks") if isinstance(baseline.get("catalog_ranks"), dict) else None
        diags.extend(check_q301(root, base_sha=resolved_base, head_sha=resolved_head, baseline_catalog=None if resolved_base else bcat))

    if want("FWL008") or want("Q402"):
        dup_files = _list_repo_files(root, resolved_head, ("tools", "desktop/src", "mobile/src", "web/assets", "rust/crates"), (".py", ".rs", ".js", ".mjs", ".cjs", ".ts", ".tsx"))
        dup_head = _load_rev_contents(root, resolved_head, dup_files, strict=True)
        if want("FWL008"):
            diags.extend(check_fwl008(dup_files, root, file_contents=dup_head))
        if want("Q402"):
            diags.extend(check_q402(dup_files, root, file_contents=dup_head))

    return sorted(diags, key=lambda d: d.sort_key())


def main(argv: list[str] | None = None) -> int:
    """Exit 0 when clean, 1 on policy violations and 2 when the lint could not run."""
    try:
        return _run(argv)
    except Exception:  # an uncaught error would exit 1 and read as a violation
        traceback.print_exc()
        return 2


def _run(argv: list[str] | None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-sha", default=None, help="Base git commit/ref to compare against.")
    parser.add_argument("--head", default=None, help="Optional head git commit/ref.")
    parser.add_argument("--all", action="store_true", dest="run_all", help="Scan all repository files.")
    parser.add_argument("--jsonl", nargs="?", const="-", default=None, metavar="OUT",
                        help="Emit sorted JSONL to stdout (or OUT file path).")
    parser.add_argument("--rule", action="append", default=None, help="Filter to rule ID(s).")
    parser.add_argument("--update-baseline", action="store_true", help="Write baseline JSON from current repo.")
    parser.add_argument("--baseline", default=None, help="Explicit path to baseline.json.")
    parser.add_argument("--repo-root", default=str(REPO_ROOT), help="Repository root directory.")
    args = parser.parse_args(argv)

    root = Path(args.repo_root).resolve()
    explicit_baseline = args.baseline is not None
    baseline_path = Path(args.baseline) if explicit_baseline else BASELINE_PATH
    try:
        if args.update_baseline:
            if not root.is_dir():
                raise LintError(f"repository root not found: {root}")
            save_baseline(_build_baseline(root), baseline_path)
            return 0
        if not args.run_all and not args.base_sha:
            raise LintError("pass either --all or --base-sha <SHA>")
        rules = _expand_rules(args.rule)
        diags = _collect_diagnostics(
            root,
            base_sha=args.base_sha,
            head_sha=args.head,
            run_all=args.run_all,
            rules=rules,
            baseline_path=baseline_path,
            explicit_baseline=explicit_baseline,
        )
    except LintError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    errors = [d for d in diags if d.severity == "error"]
    if args.jsonl is not None:
        payload = format_jsonl(diags)
        if args.jsonl == "-":
            sys.stdout.write(payload)
        else:
            try:
                Path(args.jsonl).write_text(payload, encoding="utf-8", newline="\n")
            except OSError as exc:
                print(f"error: cannot write --jsonl output {args.jsonl}: {exc}", file=sys.stderr)
                return 2
        for d in errors[:20]:
            print(d.format_text(), file=sys.stderr)
    else:
        for d in diags:
            stream = sys.stderr if d.severity == "error" else sys.stdout
            print(d.format_text(), file=stream)
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
