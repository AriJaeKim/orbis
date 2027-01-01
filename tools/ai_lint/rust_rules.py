"""Rust rules: Q101/FWL001 (allow/expect ratchet), FWL002 (>200 line fns), FWL003 (unread MAX_*), FWL007 (test-only pub)."""

from __future__ import annotations

from collections import Counter
from pathlib import Path
import re

from tools.ai_lint.common import Diagnostic, LintError, iter_files, line_col_at, normalize_newlines, read_text_lf, rel_posix
from tools.internal_module_rust_strip import (
    _BLOCK_DELIM_RE,
    _RUST_TOKEN_RE,
    _balanced_end,
    _match_attr_at,
    _skip_ws,
    strip_cfg_test,
    strip_rust_comments_and_strings,
)

RUST_DIRS = ("rust/crates", "desktop/src-tauri/src")
MAX_FN_LINES = 200
MAX_FN_GROWTH_LINES = 10

_ALLOW_RE = re.compile(r"\b(allow|expect)\s*\(([^()]*)\)")
_REASON_RE = re.compile(r'\breason\s*=\s*"[^"]*"')
_CFG_ATTR_RE = re.compile(r"cfg_attr\s*\((.*)\)\s*$", re.S)
_FN_DEF_RE = re.compile(r"\b(?:pub(?:\s*\([^)]*\))?\s+)?(?:default\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?(?:extern\s+(?:\"[^\"]*\"\s+)?)?fn\s+([A-Za-z_]\w*)\b")
_ITEM_NAME_RE = re.compile(r"\b(?:fn|struct|enum|union|trait|mod|const|static|type|impl)\s+(?:<[^>]*>\s*)?([A-Za-z_]\w*)")
_CONST_RE = re.compile(r"\b(?:pub(?:\s*\([^)]*\))?\s+)?const\s+(MAX_[A-Z0-9_]+|[A-Z0-9_]*(?:_TIMEOUT|_LIMIT)[A-Z0-9_]*)\s*:")
_PUB_ITEM_RE = re.compile(r"(?m)^\s*pub\s+(?:async\s+|const\s+|unsafe\s+)?(?:fn|struct|enum|type|const|static)\s+([A-Za-z_]\w*)\b")
_WORD_RE = re.compile(r"\b[A-Za-z_]\w*\b")


def check_rust_balanced(text: str, rel: str) -> None:
    """Reject malformed Rust files with unbalanced delimiters or unterminated block comments."""
    pos, n = 0, len(text)
    while pos < n:
        match = _RUST_TOKEN_RE.search(text, pos)
        if not match:
            break
        if match.group(0) == "/*":
            depth, cur = 1, match.end()
            while depth > 0:
                delim = _BLOCK_DELIM_RE.search(text, cur)
                if not delim:
                    line, col = line_col_at(text, match.start())
                    raise LintError(f"unterminated block comment in {rel}:{line}:{col}")
                depth += 1 if delim.group(0) == "/*" else -1
                cur = delim.end()
            pos = cur
        else:
            pos = match.end()
    cleaned = strip_rust_comments_and_strings(text)
    stack: list[str] = []
    pairs = {")": "(", "]": "[", "}": "{"}
    for idx, ch in enumerate(cleaned):
        if ch in "([{":
            stack.append(ch)
        elif ch in ")]}":
            if not stack or stack[-1] != pairs[ch]:
                line, col = line_col_at(cleaned, idx)
                raise LintError(f"unbalanced delimiter {ch!r} in {rel}:{line}:{col}")
            stack.pop()
    if stack:
        raise LintError(f"unclosed delimiter {stack[-1]!r} in {rel}")


def _split_top_level(text: str) -> list[str]:
    parts, buf, depth = [], [], 0
    for ch in text:
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth = max(0, depth - 1)
        if ch == "," and depth == 0:
            item = "".join(buf).strip()
            if item:
                parts.append(item)
            buf = []
        else:
            buf.append(ch)
    tail = "".join(buf).strip()
    if tail:
        parts.append(tail)
    return parts


def _next_item_symbol(cleaned: str, start: int) -> str:
    pos = _skip_ws(cleaned, start)
    while pos < len(cleaned) and cleaned[pos] == "#":
        attr = _match_attr_at(cleaned, pos)
        if attr is None:
            break
        pos = _skip_ws(cleaned, attr[2])
    m = _ITEM_NAME_RE.search(cleaned, pos, min(len(cleaned), pos + 200))
    return m.group(1) if m else "<module>"


def scan_allow_attrs(text: str, rel: str) -> list[dict[str, object]]:
    """Extract all #[allow]/#![allow]/#[cfg_attr(..., allow)]/#[expect] sites."""
    cleaned = strip_rust_comments_and_strings(text, keep_strings=True)
    # Use stripped version without strings for delimiter balancing, raw slice from cleaned.
    bare = strip_rust_comments_and_strings(text)
    items: list[dict[str, object]] = []
    pos, n = 0, len(bare)
    while pos < n:
        if bare[pos] != "#":
            pos += 1
            continue
        attr = _match_attr_at(bare, pos)
        if attr is None:
            pos += 1
            continue
        is_inner, body_bare, end = attr
        raw_body = cleaned[pos + (2 if is_inner else 1):end].strip()
        if raw_body.startswith("[") and raw_body.endswith("]"):
            raw_body = raw_body[1:-1]
        cfg = ""
        target_bodies = [raw_body]
        cfg_m = _CFG_ATTR_RE.match(body_bare.strip())
        if cfg_m:
            parts = _split_top_level(raw_body[raw_body.find("(") + 1:raw_body.rfind(")")])
            if parts:
                cfg = parts[0]
                target_bodies = parts[1:]
        for part in target_bodies:
            m = _ALLOW_RE.search(part)
            if not m:
                continue
            kind = m.group(1)
            has_reason = bool(_REASON_RE.search(part))
            lint_args = [a.strip() for a in _split_top_level(m.group(2)) if a.strip() and not a.strip().startswith("reason")]
            if not lint_args:
                lint_args = ["<unknown>"]
            line, col = line_col_at(text, pos)
            symbol = "<crate/mod>" if is_inner else _next_item_symbol(bare, end)
            for lint in lint_args:
                items.append({
                    "path": rel,
                    "line": line,
                    "column": col,
                    "symbol": symbol,
                    "kind": kind,
                    "lint": lint,
                    "cfg": cfg,
                    "has_reason": has_reason,
                })
        pos = end
    return items


def check_q101(
    files: list[Path],
    root: Path,
    base_texts: dict[str, str] | None = None,
    baseline_keys: set[tuple[str, str, str, str]] | None = None,
) -> list[Diagnostic]:
    """Q101/FWL001: ratchet allow/expect identities and require reason = \"...\" on new/unbaselined sites."""
    diags: list[Diagnostic] = []
    current_items: list[dict[str, object]] = []
    for path in files:
        rel = rel_posix(path, root)
        text = read_text_lf(path)
        check_rust_balanced(text, rel)
        current_items.extend(scan_allow_attrs(text, rel))

    def key_of(item: dict[str, object]) -> tuple[str, str, str, str]:
        return (str(item["path"]), str(item["symbol"]), str(item["lint"]), str(item["cfg"]))

    current_counts = Counter(key_of(i) for i in current_items)
    base_counts: Counter[tuple[str, str, str, str]] | None = None
    if base_texts is not None:
        base_items: list[dict[str, object]] = []
        for rel, btext in base_texts.items():
            base_items.extend(scan_allow_attrs(normalize_newlines(btext), rel))
        base_counts = Counter(key_of(i) for i in base_items)

    for item in current_items:
        key = key_of(item)
        if base_counts is not None:
            is_new = current_counts[key] > base_counts[key]
            in_base = base_counts[key] > 0
        elif baseline_keys is not None:
            is_new = key not in baseline_keys
            in_base = key in baseline_keys
        else:
            is_new = False
            in_base = False
        has_reason = bool(item["has_reason"])
        if is_new:
            msg = f"new #[{item['kind']}({item['lint']})] waiver (relocation/addition blocked)"
            if not has_reason:
                msg += '; add reason = "..."'
            diags.append(Diagnostic(
                rule="Q101",
                severity="error",
                path=str(item["path"]),
                line=int(item["line"]),
                column=int(item["column"]),
                symbol=str(item["symbol"]),
                base=base_counts[key] if base_counts is not None else 0,
                actual=current_counts[key],
                baselined=False,
                fix=msg,
            ))
        elif not has_reason:
            diags.append(Diagnostic(
                rule="Q101",
                severity="report" if in_base else "error",
                path=str(item["path"]),
                line=int(item["line"]),
                column=int(item["column"]),
                symbol=str(item["symbol"]),
                base=1 if in_base else 0,
                actual=1,
                baselined=in_base,
                fix=f'#[{item["kind"]}({item["lint"]})] missing reason = "..."',
            ))
    return diags


def scan_long_rust_functions(text: str, rel: str, threshold: int = MAX_FN_LINES) -> list[tuple[str, int, int, int]]:
    """Return (fn_name, line, col, span_lines) for Rust functions exceeding threshold lines."""
    bare = strip_rust_comments_and_strings(text)
    results: list[tuple[str, int, int, int]] = []
    pos, n = 0, len(bare)
    while pos < n:
        m = _FN_DEF_RE.search(bare, pos)
        if not m:
            break
        name = m.group(1)
        brace = bare.find("{", m.end())
        semi = bare.find(";", m.end())
        if brace < 0 or (0 <= semi < brace):
            pos = (semi + 1) if semi >= 0 else m.end()
            continue
        end = _balanced_end(bare, brace, "{", "}")
        start_line, col = line_col_at(text, m.start())
        end_line = text.count("\n", 0, max(brace, end - 1)) + 1
        span = end_line - start_line + 1
        if span > threshold:
            results.append((name, start_line, col, span))
        pos = m.end()
    return results


def check_fwl002(
    files: list[Path],
    root: Path,
    baseline_fns: dict[str, int] | None = None,
) -> list[Diagnostic]:
    """FWL002/Q401: ratchet Rust functions >200 lines (+0 new, <= +10 growth)."""
    diags: list[Diagnostic] = []
    for path in files:
        rel = rel_posix(path, root)
        if "/tests/" in rel or rel.endswith("_tests.rs"):
            continue
        text = read_text_lf(path)
        for name, line, col, span in scan_long_rust_functions(text, rel):
            fkey = f"{rel}::{name}"
            if baseline_fns is None:
                diags.append(Diagnostic(
                    rule="FWL002", severity="report", path=rel, line=line, column=col,
                    symbol=name, base=MAX_FN_LINES, actual=span, baselined=False,
                    fix=f"split function {name} ({span} lines > {MAX_FN_LINES})",
                ))
            elif fkey not in baseline_fns:
                diags.append(Diagnostic(
                    rule="FWL002", severity="error", path=rel, line=line, column=col,
                    symbol=name, base=0, actual=span, baselined=False,
                    fix=f"new function > {MAX_FN_LINES} lines ({span} lines); split into helpers",
                ))
            elif span > baseline_fns[fkey] + MAX_FN_GROWTH_LINES:
                diags.append(Diagnostic(
                    rule="FWL002", severity="error", path=rel, line=line, column=col,
                    symbol=name, base=baseline_fns[fkey], actual=span, baselined=False,
                    fix=f"function grew by +{span - baseline_fns[fkey]} lines (> +{MAX_FN_GROWTH_LINES} cap)",
                ))
            else:
                diags.append(Diagnostic(
                    rule="FWL002", severity="report", path=rel, line=line, column=col,
                    symbol=name, base=baseline_fns[fkey], actual=span, baselined=True,
                    fix=f"baselined long function ({span} lines)",
                ))
    return diags


def _is_test_path(rel: str) -> bool:
    return "/tests/" in rel or rel.startswith("tests/") or rel.endswith("_tests.rs") or rel.endswith("/tests.rs")


def scan_unread_constants(files: list[Path], root: Path) -> list[tuple[str, int, int, str]]:
    """Find const MAX_* / *_TIMEOUT* / *_LIMIT* declared in production Rust code with no other reference."""
    prod_texts: dict[str, str] = {}
    all_word_counts: Counter[str] = Counter()
    reexport_names: set[str] = set()
    decls: list[tuple[str, int, int, str]] = []
    for path in files:
        rel = rel_posix(path, root)
        raw = read_text_lf(path)
        stripped_with_strings = strip_rust_comments_and_strings(raw, keep_strings=True)
        for m in _WORD_RE.finditer(stripped_with_strings):
            all_word_counts[m.group(0)] += 1
        if _is_test_path(rel):
            continue
        prod = strip_cfg_test(strip_rust_comments_and_strings(raw))
        prod_texts[rel] = prod
        for m in re.finditer(r"\bpub\s+use\s+[^;]*\b(MAX_[A-Z0-9_]+|[A-Z0-9_]*(?:_TIMEOUT|_LIMIT)[A-Z0-9_]*)\b", prod):
            reexport_names.add(m.group(1))
        for m in re.finditer(r"\buse\s+[^;]*\b(MAX_[A-Z0-9_]+|[A-Z0-9_]*(?:_TIMEOUT|_LIMIT)[A-Z0-9_]*)\s+as\s+[A-Za-z_]\w*", prod):
            reexport_names.add(m.group(1))
        for m in _CONST_RE.finditer(prod):
            name = m.group(1)
            if name in reexport_names:
                continue
            # Match back to raw line for accurate reporting.
            line_m = re.search(rf"\bconst\s+{re.escape(name)}\s*:", raw)
            line, col = line_col_at(raw, line_m.start()) if line_m else (1, 1)
            decls.append((rel, line, col, name))
    unread: list[tuple[str, int, int, str]] = []
    for rel, line, col, name in decls:
        if name in reexport_names:
            continue
        # serde(default = "NAME") or serde(with = "NAME") count as string mentions counted above.
        if all_word_counts[name] <= 1:
            unread.append((rel, line, col, name))
    return unread


def check_fwl003(files: list[Path], root: Path, baseline: set[str] | None = None) -> list[Diagnostic]:
    """FWL003: unread MAX_* / *_TIMEOUT* / *_LIMIT* Rust constant ratchet."""
    diags: list[Diagnostic] = []
    for rel, line, col, name in scan_unread_constants(files, root):
        key = f"{rel}::{name}"
        in_base = baseline is not None and key in baseline
        diags.append(Diagnostic(
            rule="FWL003",
            severity="report" if in_base else "error",
            path=rel, line=line, column=col, symbol=name,
            base=1 if in_base else 0, actual=1, baselined=in_base,
            fix=f"constant {name} is unread outside its declaration; wire or delete",
        ))
    return diags


def check_fwl007(files: list[Path], root: Path) -> list[Diagnostic]:
    """FWL007: report internal Rust pub items referenced only in tests (candidate pub(crate))."""
    prod_words: Counter[str] = Counter()
    test_words: Counter[str] = Counter()
    candidates: list[tuple[str, int, int, str]] = []
    for path in files:
        rel = rel_posix(path, root)
        raw = read_text_lf(path)
        bare = strip_rust_comments_and_strings(raw)
        if _is_test_path(rel):
            test_words.update(_WORD_RE.findall(bare))
            continue
        prod = strip_cfg_test(bare)
        prod_words.update(_WORD_RE.findall(prod))
        if rel.endswith("/lib.rs") or rel.endswith("/main.rs"):
            continue
        for m in _PUB_ITEM_RE.finditer(prod):
            name = m.group(1)
            raw_m = re.search(rf"\bpub\s+(?:async\s+|const\s+|unsafe\s+)?(?:fn|struct|enum|type|const|static)\s+{re.escape(name)}\b", raw)
            line, col = line_col_at(raw, raw_m.start()) if raw_m else (1, 1)
            candidates.append((rel, line, col, name))
    diags: list[Diagnostic] = []
    for rel, line, col, name in candidates:
        if prod_words[name] <= 1 and test_words[name] >= 1:
            diags.append(Diagnostic(
                rule="FWL007", severity="report", path=rel, line=line, column=col,
                symbol=name, base=1, actual=1, baselined=True,
                fix=f"pub item {name} is only used in tests; consider pub(crate) or #[cfg(test)]",
            ))
    return diags
