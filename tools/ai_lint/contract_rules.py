"""Contract & surface identity rules: Q301 (non-HEAD route set, separate HEAD/method_policy parity, monotonic catalog)."""

from __future__ import annotations

from pathlib import Path
import re

from tools.ai_lint.common import Diagnostic, LintError, git_show_text, normalize_newlines, read_text_lf
from tools.daemon_routes import code, method_policy, operations, rust

WIRING_RANK = {
    "Dead / Legacy": 0,
    "Built / Unwired": 1,
    "Partially Wired / Drifted": 2,
    "Live & Wired": 3,
}

_ROW_RE = re.compile(r"^\|\s*([^|]+?)\s*\|\s*(Live & Wired|Partially Wired / Drifted|Built / Unwired|Dead / Legacy)\s*\|\s*(.*?)\s*\|$", re.M)
_CODE_SPAN_RE = re.compile(r"`([^`]+)`")


def extract_daemon_http_surface(daemon_src: Path) -> tuple[set[tuple[str, str]], dict[str, list[str]], set[str]]:
    """Extract (non_head_ops, method_policy_map, head_allowed_resources) via tools/daemon_routes.py."""
    http_path = daemon_src / "http.rs"
    if not http_path.is_file():
        raise LintError(f"missing daemon HTTP entry point: {http_path}")
    http_src = rust(http_path)
    if "fn resource(" in http_src:
        non_head = operations(daemon_src, http_src)
        policy = method_policy(http_src)
    else:
        non_head = operations(daemon_src, code(http_src))
        policy = {}
    head_resources = {variant for variant, methods in policy.items() if "HEAD" in methods}
    return non_head, policy, head_resources


def parse_catalog_entries(markdown: str) -> dict[tuple[str, str], int]:
    """Parse per-feature (domain, feature_id) -> wiring rank from docs/FEATURE_CATALOG.md."""
    entries: dict[tuple[str, str], int] = {}
    for m in _ROW_RE.finditer(normalize_newlines(markdown)):
        domain = m.group(1).strip()
        status = m.group(2).strip()
        rank = WIRING_RANK[status]
        spans = _CODE_SPAN_RE.findall(m.group(3))
        if not spans:
            continue
        for feat in spans:
            entries[(domain, feat.strip())] = rank
    return entries


def check_catalog_monotonicity(base_md: str, current_md: str) -> list[Diagnostic]:
    """Q301: ensure no (domain, feature_id) entry is dropped or downgraded in wiring rank."""
    base_entries = parse_catalog_entries(base_md)
    cur_entries = parse_catalog_entries(current_md)
    diags: list[Diagnostic] = []
    for key, base_rank in sorted(base_entries.items()):
        domain, feat = key
        if key not in cur_entries:
            diags.append(Diagnostic(
                rule="Q301", severity="error", path="docs/FEATURE_CATALOG.md", line=1, column=1,
                symbol=f"{domain}:{feat}", base=base_rank, actual=-1, baselined=False,
                fix=f"catalog entry {domain} / {feat} was removed (substitution/deletion blocked)",
            ))
        elif cur_entries[key] < base_rank:
            diags.append(Diagnostic(
                rule="Q301", severity="error", path="docs/FEATURE_CATALOG.md", line=1, column=1,
                symbol=f"{domain}:{feat}", base=base_rank, actual=cur_entries[key], baselined=False,
                fix=f"catalog entry {domain} / {feat} downgraded from rank {base_rank} to {cur_entries[key]}",
            ))
    return diags


def check_route_and_head_parity(
    base_ops: set[tuple[str, str]],
    cur_ops: set[tuple[str, str]],
    base_policy: dict[str, list[str]],
    cur_policy: dict[str, list[str]],
) -> list[Diagnostic]:
    """Q301: enforce exact (method, path) set equality and separate HEAD/method_policy parity."""
    diags: list[Diagnostic] = []
    for method, path in sorted(base_ops - cur_ops):
        diags.append(Diagnostic(
            rule="Q301", severity="error", path="rust/crates/fw-daemon/src/http.rs", line=1, column=1,
            symbol=f"{method} {path}", base=1, actual=0, baselined=False,
            fix=f"removed or substituted non-HEAD operation {method} {path}",
        ))
    base_head = {v for v, ms in base_policy.items() if "HEAD" in ms}
    cur_head = {v for v, ms in cur_policy.items() if "HEAD" in ms}
    for variant in sorted(base_head - cur_head):
        diags.append(Diagnostic(
            rule="Q301", severity="error", path="rust/crates/fw-daemon/src/http.rs", line=1, column=1,
            symbol=f"HEAD {variant}", base=1, actual=0, baselined=False,
            fix=f"HEAD method support dropped from Resource::{variant}",
        ))
    return diags


def check_q301(root: Path, base_sha: str | None = None, baseline_catalog: dict[str, int] | None = None) -> list[Diagnostic]:
    """Run Q301 contract/HEAD/catalog checks."""
    diags: list[Diagnostic] = []
    catalog_path = root / "docs/FEATURE_CATALOG.md"
    if base_sha and catalog_path.is_file():
        base_cat = git_show_text(root, base_sha, "docs/FEATURE_CATALOG.md")
        if base_cat is not None:
            diags.extend(check_catalog_monotonicity(base_cat, read_text_lf(catalog_path)))
    elif baseline_catalog is not None and catalog_path.is_file():
        cur_entries = parse_catalog_entries(read_text_lf(catalog_path))
        for raw_key, base_rank in sorted(baseline_catalog.items()):
            domain, _, feat = raw_key.partition("::")
            cur_rank = cur_entries.get((domain, feat))
            if cur_rank is None:
                diags.append(Diagnostic(
                    rule="Q301", severity="error", path="docs/FEATURE_CATALOG.md", line=1, column=1,
                    symbol=f"{domain}:{feat}", base=base_rank, actual=-1, baselined=False,
                    fix=f"catalog entry {domain} / {feat} missing vs baseline",
                ))
            elif cur_rank < int(base_rank):
                diags.append(Diagnostic(
                    rule="Q301", severity="error", path="docs/FEATURE_CATALOG.md", line=1, column=1,
                    symbol=f"{domain}:{feat}", base=base_rank, actual=cur_rank, baselined=False,
                    fix=f"catalog entry {domain} / {feat} downgraded from {base_rank} to {cur_rank}",
                ))
    return diags
