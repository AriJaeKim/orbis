"""Static production caller audit and shrink-only ratchet for internal modules.

Inspects top-level non-test modules declared in ``fw-daemon``, ``fw-core``, and
``fw-meters`` ``src/lib.rs``, plus top-level non-test ``.tsx`` components in
``desktop/src/components/``.

Caller resolution semantics (fail-closed, zero host/network state):
- Rust: strips line/nested-block comments, string/raw-string/char literals
  (including escaped-newline strings), `#![cfg(test)]` files/blocks,
  `#[cfg(test)]` / `#[cfg(all(..., test, ...))]` items/fields/arms, and
  `#[test]` / `#[...::test]` functions. Walks only the declared module tree
  from crate entrypoints (`src/lib.rs`, `src/main.rs`, `src/bin/*.rs`, and
  `Cargo.toml` lib/bin paths); undeclared `.rs` files on disk do not count.
  Tracks inline `mod` nesting depth for `super::` resolution and expands
  `pub use` re-exports including `::crate`, `sub::{self, ...}`, and globs `*`.
- Desktop: tokenizes non-test `.ts`/`.tsx`/`.js`/`.jsx` under `desktop/src/`
  (excluding `*.test.*`, `*.spec.*`, `__tests__/`), parses static and dynamic
  imports without crossing statement boundaries, rejects TS type-only imports
  and `import(...)` type queries, avoids JSX apostrophe masking, and excludes
  unimported barrel files (`index.*` or re-export-only files) via transitive
  reachability from non-barrel production files.
"""
import argparse
import hashlib
import json
from pathlib import Path
import sys

if not __package__:
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from tools.internal_module_rust import (
    BUILT,
    RUST_TARGETS,
    rust_internal_modules,
    strip_cfg_test,
    strip_rust,
    strip_rust_comments_and_strings,
)
from tools.internal_module_ts import (
    DESKTOP_SURFACE,
    analyze_ts_file,
    desktop_top_level_components,
)
from tools.wiring_ratchet import (
    LIVE,
    ROOT,
    base_inventory,
    check_shrink_only,
    check_wiring,
    wiring_debt,
)

DEBT_BASELINE = ROOT / "docs/internal_module_wiring_debt.json"
DEBT_LABEL = "docs/internal_module_wiring_debt.json"
INITIAL_DEBT_SHA256 = "25fb4cc332cb69d4bcdaf0ec8991c14453cbe0680f568d1678d1463e5072cf50"

__all__ = [
    "BUILT",
    "DEBT_BASELINE",
    "DEBT_LABEL",
    "DESKTOP_SURFACE",
    "INITIAL_DEBT_SHA256",
    "LIVE",
    "ROOT",
    "RUST_TARGETS",
    "analyze_ts_file",
    "check_base_debt",
    "check_internal_wiring",
    "classify",
    "debt_digest",
    "desktop_top_level_components",
    "main",
    "rust_internal_modules",
    "strip_cfg_test",
    "strip_rust",
    "strip_rust_comments_and_strings",
]


def classify(root=ROOT):
    """Return the combined internal-module and desktop-component wiring matrix."""
    return {**rust_internal_modules(root), DESKTOP_SURFACE: desktop_top_level_components(root)}


def check_base_debt(baseline, *, baseline_path=DEBT_BASELINE, initial_sha256=INITIAL_DEBT_SHA256, require_base=False):
    previous = base_inventory(baseline_path, baseline, initial_sha256, require_base=require_base)
    if previous is not None:
        check_shrink_only(baseline, previous, label=DEBT_LABEL)


def check_internal_wiring(matrix=None, baseline=None, *, root=ROOT, baseline_path=DEBT_BASELINE,
                          initial_sha256=INITIAL_DEBT_SHA256, check_base=True):
    """Enforce exact match + shrink-only ratchet for internal modules and desktop components."""
    current = classify(root) if matrix is None else matrix
    expected = json.loads(Path(baseline_path).read_text(encoding="utf-8")) if baseline is None else baseline
    check_wiring(current, expected, label=DEBT_LABEL)
    if check_base:
        check_base_debt(expected, baseline_path=baseline_path, initial_sha256=initial_sha256)
    return current


def debt_digest(debt):
    return hashlib.sha256(json.dumps(debt, sort_keys=True).encode("utf-8")).hexdigest()


def main(argv=None):
    parser = argparse.ArgumentParser(description="Audit internal Rust modules and desktop components.")
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument("--baseline", type=Path, default=DEBT_BASELINE)
    parser.add_argument("--check", action="store_true", help="Fail if current debt differs from baseline or grew.")
    parser.add_argument("--json", action="store_true", help="Print the computed wiring debt JSON.")
    args = parser.parse_args(argv)
    matrix = classify(args.root)
    if args.json:
        print(json.dumps(wiring_debt(matrix), indent=2))
    if args.check:
        check_internal_wiring(
            matrix,
            baseline_path=args.baseline,
            check_base=(args.baseline.resolve() == DEBT_BASELINE.resolve()),
        )
    elif not args.json:
        for surface, items in matrix.items():
            unwired = [k for k, v in items.items() if v != LIVE]
            print(f"{surface}: {len(items) - len(unwired)}/{len(items)} Live & Wired, {len(unwired)} Built / Unwired")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
