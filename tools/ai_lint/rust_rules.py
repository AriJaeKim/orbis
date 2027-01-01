"""Rust rules: Q101/FWL001 (allow/expect ratchet), FWL002 (>200 line fns), FWL003 (unread MAX_*), FWL007 (test-only pub)."""

from __future__ import annotations

from collections import Counter
from pathlib import Path
import re

from tools.ai_lint.common import Diagnostic, LintError, line_col_at, normalize_newlines, read_text_lf, rel_posix
from tools.internal_module_rust_strip import (
    _BLOCK_DELIM_RE,
    _RUST_TOKEN_RE,
    _balanced_end,
    _match_attr_at,
    _skip_ws,
    strip_cfg_test,
)

RUST_DIRS = ("rust/crates", "desktop/src-tauri/src")
MAX_FN_LINES = 200
MAX_FN_GROWTH_LINES = 10

_ALLOW_KW_RE = re.compile(r"\b(allow|expect)\s*\(")
_REASON_RE = re.compile(r'\breason\s*=\s*"(?:\\.|[^"\\])*"')
_CFG_ATTR_RE = re.compile(r"cfg_attr\s*\(")
_FN_DEF_RE = re.compile(
    r"\b(?:pub(?:\s*\([^)]*\))?\s+)?(?:default\s+)?(?:const\s+)?(?:async\s+)?"
    r"(?:unsafe\s+)?(?:extern\s+(?:\"[^\"]*\"\s+)?)?fn\s+([A-Za-z_]\w*)\b"
)
_ITEM_NAME_RE = re.compile(r"\b(?:fn|struct|enum|union|trait|mod|const|static|type|impl)\s+(?:<[^>]*>\s*)?([A-Za-z_]\w*)")
_CONST_RE = re.compile(r"\b(?:pub(?:\s*\([^)]*\))?\s+)?const\s+(MAX_[A-Z0-9_]+|[A-Z0-9_]*(?:_TIMEOUT|_LIMIT)[A-Z0-9_]*)\s*:")
_PUB_ITEM_RE = re.compile(r"(?m)^[ \t]*pub\s+(?:async\s+|const\s+|unsafe\s+)?(?:fn|struct|enum|type|const|static)\s+([A-Za-z_]\w*)\b")
_WORD_RE = re.compile(r"\b[A-Za-z_]\w*\b")


def _mask_slice(segment: str) -> str:
    """Replace non-newline characters with spaces so every char offset and line number stays identical."""
    return "".join("\n" if ch == "\n" else " " for ch in segment)


def mask_rust_exact(text: str, *, keep_strings: bool = False) -> str:
    """Mask Rust comments (and optionally strings/chars) with equal-length spaces preserving exact offsets."""
    out: list[str] = []
    pos, n = 0, len(text)
    while pos < n:
        match = _RUST_TOKEN_RE.search(text, pos)
        if not match:
            out.append(text[pos:])
            break
        out.append(text[pos:match.start()])
        tok = match.group(0)
        if tok == "/*":
            depth, cur = 1, match.end()
            while depth > 0:
                delim = _BLOCK_DELIM_RE.search(text, cur)
                if not delim:
                    cur = n
                    break
                depth += 1 if delim.group(0) == "/*" else -1
                cur = delim.end()
            out.append(_mask_slice(text[match.start():cur]))
            pos = cur
        elif tok.startswith("//"):
            out.append(_mask_slice(tok))
            pos = match.end()
        elif keep_strings:
            out.append(tok)
            pos = match.end()
        else:
            out.append(_mask_slice(tok))
            pos = match.end()
    return "".join(out)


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
    cleaned = mask_rust_exact(text)
    stack: list[str] = []
    pairs = {")": "(", "]": "[", "}": "{"}
    for idx, ch in enumerate(cleaned):
        if ch in "([{":
            stack.append(ch)
        elif ch in ")]}":
            if not stack or stack[-1] != pairs[ch]:
                line, col = line_col_at(text, idx)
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


def _next_item_symbol(masked: str, start: int) -> str:
    pos = _skip_ws(masked, start)
    while pos < len(masked) and masked[pos] == "#":
        attr = _match_attr_at(masked, pos)
        if attr is None:
            break
        pos = _skip_ws(masked, attr[2])
    m = _ITEM_NAME_RE.search(masked, pos, min(len(masked), pos + 200))
    return m.group(1) if m else "<module>"


def _extract_balanced_call_inner(masked: str, raw: str, open_paren_offset: int) -> tuple[str, str, int]:
    """Return (masked_inner, raw_inner, end_offset) using balanced parens on masked text."""
    end = _balanced_end(masked, open_paren_offset, "(", ")")
    return masked[open_paren_offset + 1:end - 1], raw[open_paren_offset + 1:end - 1], end


def scan_allow_attrs(text: str, rel: str) -> list[dict[str, object]]:
    """Extract all #[allow]/#![allow]/#[cfg_attr(..., allow)]/#[expect] sites with exact offsets."""
    masked = mask_rust_exact(text, keep_strings=False)
    with_strings = mask_rust_exact(text, keep_strings=True)
    items: list[dict[str, object]] = []
    pos, n = 0, len(masked)
    while pos < n:
        if masked[pos] != "#":
            pos += 1
            continue
        attr = _match_attr_at(masked, pos)
        if attr is None:
            pos += 1
            continue
        is_inner, body_masked, end = attr
        bracket_open = masked.find("[", pos)
        body_start = bracket_open + 1
        body_raw = with_strings[body_start:end - 1]
        cfg = ""
        targets: list[tuple[str, str]] = [(body_masked, body_raw)]
        cfg_m = _CFG_ATTR_RE.match(body_masked.strip())
        if cfg_m:
            lead = len(body_masked) - len(body_masked.lstrip())
            open_rel = body_masked.find("(", lead)
            if open_rel >= 0:
                m_inner, r_inner, _ = _extract_balanced_call_inner(body_masked, body_raw, open_rel)
                m_parts = _split_top_level(m_inner)
                r_parts = _split_top_level(r_inner)
                if m_parts and r_parts:
                    cfg = r_parts[0].strip()
                    targets = list(zip(m_parts[1:], r_parts[1:]))
        for t_masked, t_raw in targets:
            for km in _ALLOW_KW_RE.finditer(t_masked):
                kind = km.group(1)
                open_idx = km.end() - 1
                m_inner, r_inner, _ = _extract_balanced_call_inner(t_masked, t_raw, open_idx)
                has_reason = bool(_REASON_RE.search(r_inner))
                lint_args = [
                    a.strip() for a in _split_top_level(m_inner)
                    if a.strip() and not a.strip().startswith("reason")
                ]
                if not lint_args:
                    lint_args = ["<unknown>"]
                line, col = line_col_at(text, pos)
                symbol = "<crate/mod>" if is_inner else _next_item_symbol(masked, end)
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


def _read_source(path: Path, rel: str, file_contents: dict[str, str] | None) -> str:
    if file_contents is not None:
        if rel not in file_contents:
            raise LintError(f"missing in-memory source for {rel}")
        return normalize_newlines(file_contents[rel])
    return read_text_lf(path)


def check_q101(
    files: list[Path],
    root: Path,
    base_texts: dict[str, str] | None = None,
    baseline_keys: set[tuple[str, str, str, str]] | None = None,
    file_contents: dict[str, str] | None = None,
) -> list[Diagnostic]:
    """Q101/FWL001: ratchet allow/expect identities and require reason = \"...\" on new/unbaselined sites."""
    diags: list[Diagnostic] = []
    current_items: list[dict[str, object]] = []
    for path in files:
        rel = rel_posix(path, root)
        text = _read_source(path, rel, file_contents)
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
                rule="Q101", severity="error",
                path=str(item["path"]), line=int(item["line"]), column=int(item["column"]),
                symbol=str(item["symbol"]),
                base=base_counts[key] if base_counts is not None else 0,
                actual=current_counts[key], baselined=False, fix=msg,
            ))
        elif not has_reason:
            diags.append(Diagnostic(
                rule="Q101", severity="report" if in_base else "error",
                path=str(item["path"]), line=int(item["line"]), column=int(item["column"]),
                symbol=str(item["symbol"]),
                base=1 if in_base else 0, actual=1, baselined=in_base,
                fix=f'#[{item["kind"]}({item["lint"]})] missing reason = "..."',
            ))
    return diags


def scan_long_rust_functions(text: str, rel: str, threshold: int = MAX_FN_LINES) -> list[tuple[str, int, int, int]]:
    """Return (fn_name, line, col, span_lines) for Rust functions exceeding threshold lines."""
    masked = mask_rust_exact(text)
    results: list[tuple[str, int, int, int]] = []
    pos, n = 0, len(masked)
    while pos < n:
        m = _FN_DEF_RE.search(masked, pos)
        if not m:
            break
        name = m.group(1)
        brace = masked.find("{", m.end())
        semi = masked.find(";", m.end())
        if brace < 0 or (0 <= semi < brace):
            pos = (semi + 1) if semi >= 0 else m.end()
            continue
        end = _balanced_end(masked, brace, "{", "}")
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
    file_contents: dict[str, str] | None = None,
) -> list[Diagnostic]:
    """FWL002/Q401: ratchet Rust functions >200 lines (+0 new, <= +10 growth)."""
    diags: list[Diagnostic] = []
    for path in files:
        rel = rel_posix(path, root)
        if "/tests/" in rel or rel.endswith("_tests.rs"):
            continue
        text = _read_source(path, rel, file_contents)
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


def scan_unread_constants(
    files: list[Path],
    root: Path,
    file_contents: dict[str, str] | None = None,
) -> list[tuple[str, int, int, str]]:
    """Find const MAX_* / *_TIMEOUT* / *_LIMIT* declared in production Rust code with no other reference."""
    all_word_counts: Counter[str] = Counter()
    reexport_names: set[str] = set()
    decls: list[tuple[str, int, int, str]] = []
    for path in files:
        rel = rel_posix(path, root)
        raw = _read_source(path, rel, file_contents)
        with_strings = mask_rust_exact(raw, keep_strings=True)
        for m in _WORD_RE.finditer(with_strings):
            all_word_counts[m.group(0)] += 1
        if _is_test_path(rel):
            continue
        prod = strip_cfg_test(mask_rust_exact(raw), preserve_offsets=True)
        for m in re.finditer(r"\bpub\s+use\s+[^;]*\b(MAX_[A-Z0-9_]+|[A-Z0-9_]*(?:_TIMEOUT|_LIMIT)[A-Z0-9_]*)\b", prod):
            reexport_names.add(m.group(1))
        for m in re.finditer(r"\buse\s+[^;]*\b(MAX_[A-Z0-9_]+|[A-Z0-9_]*(?:_TIMEOUT|_LIMIT)[A-Z0-9_]*)\s+as\s+[A-Za-z_]\w*", prod):
            reexport_names.add(m.group(1))
        for m in _CONST_RE.finditer(prod):
            name = m.group(1)
            if name in reexport_names:
                continue
            line, col = line_col_at(raw, m.start())
            decls.append((rel, line, col, name))
    return [
        (rel, line, col, name)
        for rel, line, col, name in decls
        if name not in reexport_names and all_word_counts[name] <= 1
    ]


def check_fwl003(
    files: list[Path],
    root: Path,
    baseline: set[str] | None = None,
    file_contents: dict[str, str] | None = None,
) -> list[Diagnostic]:
    """FWL003: unread MAX_* / *_TIMEOUT* / *_LIMIT* Rust constant ratchet."""
    diags: list[Diagnostic] = []
    for rel, line, col, name in scan_unread_constants(files, root, file_contents=file_contents):
        key = f"{rel}::{name}"
        in_base = baseline is not None and key in baseline
        diags.append(Diagnostic(
            rule="FWL003", severity="report" if in_base else "error",
            path=rel, line=line, column=col, symbol=name,
            base=1 if in_base else 0, actual=1, baselined=in_base,
            fix=f"constant {name} is unread outside its declaration; wire or delete",
        ))
    return diags


def check_fwl007(
    files: list[Path],
    root: Path,
    file_contents: dict[str, str] | None = None,
) -> list[Diagnostic]:
    """FWL007: report internal Rust pub items referenced only in tests (candidate pub(crate))."""
    prod_words: Counter[str] = Counter()
    test_words: Counter[str] = Counter()
    candidates: list[tuple[str, int, int, str]] = []
    for path in files:
        rel = rel_posix(path, root)
        raw = _read_source(path, rel, file_contents)
        bare = mask_rust_exact(raw)
        if _is_test_path(rel):
            test_words.update(_WORD_RE.findall(bare))
            continue
        prod = strip_cfg_test(bare, preserve_offsets=True)
        prod_words.update(_WORD_RE.findall(prod))
        if rel.endswith("/lib.rs") or rel.endswith("/main.rs"):
            continue
        for m in _PUB_ITEM_RE.finditer(prod):
            name = m.group(1)
            line, col = line_col_at(raw, m.start())
            candidates.append((rel, line, col, name))
    return [
        Diagnostic(
            rule="FWL007", severity="report", path=rel, line=line, column=col,
            symbol=name, base=1, actual=1, baselined=True,
            fix=f"pub item {name} is only used in tests; consider pub(crate) or #[cfg(test)]",
        )
        for rel, line, col, name in candidates
        if prod_words[name] <= 1 and test_words[name] >= 1
    ]
