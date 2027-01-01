"""Web & ESLint ratchets: Q102 (legacyEffectFiles + .innerHTML per-file counts)."""

from __future__ import annotations

from pathlib import Path
import re

from tools.ai_lint.common import (
    Diagnostic,
    LintError,
    git_list_files,
    git_show_many,
    git_show_text,
    line_col_at,
    normalize_newlines,
    read_text_lf,
    rel_posix,
)

_LEGACY_BLOCK_RE = re.compile(r"const\s+legacyEffectFiles\s*=\s*\[(.*?)\];", re.S)
_QUOTED_RE = re.compile(r"""["']([^"']+)["']""")
_INNER_HTML_RE = re.compile(r"\.innerHTML\s*(?:=|\+=)")
_JS_COMMENT_RE = re.compile(r"//[^\n]*|/\*[\s\S]*?\*/")
_BRANCH_RE = re.compile(r"\b(?:if|else\s+if|for|while|case|catch)\b|&&|\|\||\?")


def parse_legacy_effect_files(eslint_text: str) -> list[str]:
    """Extract sorted unique entries from desktop/eslint.config.js legacyEffectFiles."""
    m = _LEGACY_BLOCK_RE.search(normalize_newlines(eslint_text))
    if not m:
        raise LintError("desktop/eslint.config.js missing legacyEffectFiles array")
    body = re.sub(r"//[^\n]*", "", m.group(1))
    return sorted(set(_QUOTED_RE.findall(body)))


def count_inner_html_sites(text: str) -> list[tuple[int, int]]:
    """Return 1-based (line, col) positions of .innerHTML assignments outside comments."""
    norm = normalize_newlines(text)
    stripped = _JS_COMMENT_RE.sub(lambda m: "\n" * m.group(0).count("\n") + " " * (len(m.group(0)) - m.group(0).count("\n")), norm)
    return [line_col_at(norm, m.start()) for m in _INNER_HTML_RE.finditer(stripped)]


def scan_web_inner_html(root: Path, *, rev: str | None = None) -> dict[str, list[tuple[int, int]]]:
    """Map repo-relative web/ file paths to .innerHTML assignment sites."""
    suffixes = (".js", ".mjs", ".cjs", ".html")
    result: dict[str, list[tuple[int, int]]] = {}
    if rev is not None:
        rels = git_list_files(root, rev, ("web",), suffixes)
        contents = git_show_many(root, rev, rels, strict=True)
        for rel in rels:
            sites = count_inner_html_sites(contents[rel])
            if sites:
                result[rel] = sites
        return result
    web_dir = root / "web"
    if not web_dir.is_dir():
        return {}
    for path in sorted(web_dir.rglob("*")):
        if not path.is_file() or path.suffix not in suffixes:
            continue
        sites = count_inner_html_sites(read_text_lf(path))
        if sites:
            result[rel_posix(path, root)] = sites
    return result


def check_q102(
    root: Path,
    base_eslint_text: str | None = None,
    base_inner_html: dict[str, int] | None = None,
    *,
    head_sha: str | None = None,
) -> list[Diagnostic]:
    """Q102: block new/relocated legacyEffectFiles entries and new/relocated web .innerHTML assignments."""
    diags: list[Diagnostic] = []
    if head_sha is not None:
        cur_eslint_text = git_show_text(root, head_sha, "desktop/eslint.config.js")
    else:
        eslint_path = root / "desktop/eslint.config.js"
        cur_eslint_text = read_text_lf(eslint_path) if eslint_path.is_file() else None
    if cur_eslint_text is not None:
        current_effects = set(parse_legacy_effect_files(cur_eslint_text))
        if base_eslint_text is not None:
            base_effects = set(parse_legacy_effect_files(base_eslint_text))
            for added in sorted(current_effects - base_effects):
                diags.append(Diagnostic(
                    rule="Q102",
                    severity="error",
                    path="desktop/eslint.config.js",
                    line=1,
                    column=1,
                    symbol=added,
                    base=0,
                    actual=1,
                    baselined=False,
                    fix=f"new or relocated legacyEffectFiles entry {added!r}; remove useEffect instead",
                ))
    if base_inner_html is not None:
        current_sites = scan_web_inner_html(root, rev=head_sha)
        for rel, sites in sorted(current_sites.items()):
            base_count = int(base_inner_html.get(rel, 0))
            if len(sites) > base_count:
                line, col = sites[-1]
                diags.append(Diagnostic(
                    rule="Q102",
                    severity="error",
                    path=rel,
                    line=line,
                    column=col,
                    symbol=".innerHTML",
                    base=base_count,
                    actual=len(sites),
                    baselined=False,
                    fix=f".innerHTML count rose from {base_count} to {len(sites)} (relocation/addition blocked); use DOM APIs",
                ))
    return diags


def count_js_decisions(body_text: str) -> int:
    """Estimate decision branches in a JS/TS function body."""
    cleaned = _JS_COMMENT_RE.sub(" ", body_text)
    return 1 + len(_BRANCH_RE.findall(cleaned))
