"""Duplication rules: FWL008 (>=8 identical function body lines) and Q402 (>=12 AST-equivalent statements, literals retained)."""

from __future__ import annotations

import ast
from collections import defaultdict
import hashlib
from pathlib import Path
import re

from tools.ai_lint.common import Diagnostic, LintError, line_col_at, read_text_lf, rel_posix
from tools.internal_module_rust_strip import _balanced_end, strip_rust_comments_and_strings

FWL008_MIN_LINES = 8
Q402_MIN_STATEMENTS = 12

_JS_LITERAL_RE = re.compile(
    r'"(?:\\.|[^"\\\n])*"'
    r"|'(?:\\.|[^'\\\n])*'"
    r"|`(?:\\.|[^`\\])*`"
    r"|\b\d+(?:\.\d+)?\b"
)

_PY_OR_JS_FN_RE = re.compile(
    r"(?:^|\n)[ \t]*(?:export\s+)?(?:async\s+)?function\s+([A-Za-z_]\w*)\s*\([^)]*\)[^{]*\{"
)
_RS_FN_RE = re.compile(
    r"(?:^|\n)[ \t]*(?:pub(?:\s*\([^)]*\))?\s+)?(?:async\s+|const\s+|unsafe\s+)?fn\s+([A-Za-z_]\w*)\b"
)


def _normalize_body_lines(body: str) -> tuple[str, ...]:
    lines: list[str] = []
    for raw in body.splitlines():
        s = re.sub(r"\s+", " ", raw).strip()
        if s and s not in {"{", "}"}:
            lines.append(s)
    return tuple(lines)


def _extract_brace_functions(text: str, rel: str, regex: re.Pattern[str]) -> list[tuple[str, int, str]]:
    out: list[tuple[str, int, str]] = []
    for m in regex.finditer(text):
        brace = text.find("{", m.end() - 1)
        semi = text.find(";", m.end())
        if brace < 0 or (0 <= semi < brace):
            continue
        end = _balanced_end(text, brace, "{", "}")
        line, _ = line_col_at(text, m.start())
        out.append((m.group(1), line, text[brace + 1:max(brace + 1, end - 1)]))
    return out


def _read_dup_source(path: Path, rel: str, file_contents: dict[str, str] | None) -> str:
    if file_contents is not None:
        if rel not in file_contents:
            raise LintError(f"missing in-memory source for {rel}")
        return file_contents[rel]
    return read_text_lf(path)


def check_fwl008(files: list[Path], root: Path, file_contents: dict[str, str] | None = None) -> list[Diagnostic]:
    """FWL008 (report-only): detect token/line-normalized identical function bodies >=8 lines across files."""
    buckets: dict[str, list[tuple[str, int, str, int]]] = defaultdict(list)
    for path in files:
        rel = rel_posix(path, root)
        raw = _read_dup_source(path, rel, file_contents)
        if path.suffix == ".py":
            try:
                tree = ast.parse(raw, filename=rel)
            except SyntaxError as exc:
                raise LintError(f"Python syntax error in {rel}:{exc.lineno}:{exc.offset}: {exc.msg}") from exc
            lines = raw.splitlines()
            for node in ast.walk(tree):
                if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.end_lineno:
                    body_text = "\n".join(lines[node.lineno:node.end_lineno])
                    norm = _normalize_body_lines(body_text)
                    if len(norm) >= FWL008_MIN_LINES:
                        digest = hashlib.sha256("\n".join(norm).encode("utf-8")).hexdigest()
                        buckets[digest].append((rel, node.lineno, node.name, len(norm)))
        elif path.suffix == ".rs":
            stripped = strip_rust_comments_and_strings(raw, keep_strings=True)
            for name, line, body in _extract_brace_functions(stripped, rel, _RS_FN_RE):
                norm = _normalize_body_lines(body)
                if len(norm) >= FWL008_MIN_LINES:
                    digest = hashlib.sha256("\n".join(norm).encode("utf-8")).hexdigest()
                    buckets[digest].append((rel, line, name, len(norm)))
        elif path.suffix in {".js", ".mjs", ".cjs", ".ts", ".tsx"}:
            for name, line, body in _extract_brace_functions(raw, rel, _PY_OR_JS_FN_RE):
                norm = _normalize_body_lines(body)
                if len(norm) >= FWL008_MIN_LINES:
                    digest = hashlib.sha256("\n".join(norm).encode("utf-8")).hexdigest()
                    buckets[digest].append((rel, line, name, len(norm)))

    diags: list[Diagnostic] = []
    for digest, hits in buckets.items():
        distinct_files = {h[0] for h in hits}
        if len(distinct_files) < 2:
            continue
        first_rel, first_line, first_name, nlines = sorted(hits)[0]
        for rel, line, name, _ in sorted(hits)[1:]:
            diags.append(Diagnostic(
                rule="FWL008",
                severity="report",
                path=rel,
                line=line,
                column=1,
                symbol=name,
                base=FWL008_MIN_LINES,
                actual=nlines,
                baselined=True,
                fix=f"identical {nlines}-line function body matches {first_rel}:{first_line} ({first_name}) [{digest[:8]}]",
            ))
    return diags


def _ast_shape_with_literals(node: ast.AST) -> str:
    """Serialize Python AST structure with variable names normalized and literals retained."""
    if isinstance(node, ast.Name):
        return "NAME"
    if isinstance(node, ast.Constant):
        return f"CONST({type(node.value).__name__}:{node.value!r})"
    if isinstance(node, ast.arg):
        return "ARG"
    parts = [type(node).__name__]
    for field, value in ast.iter_fields(node):
        if field in {"name", "id", "lineno", "col_offset", "end_lineno", "end_col_offset"}:
            continue
        if isinstance(value, ast.AST):
            parts.append(f"{field}={_ast_shape_with_literals(value)}")
        elif isinstance(value, list):
            parts.append(f"{field}=[{','.join(_ast_shape_with_literals(v) if isinstance(v, ast.AST) else repr(v) for v in value)}]")
    return f"({','.join(parts)})"


def _js_normalized_stmts(body: str) -> list[str]:
    """Normalize JS/TS statements while retaining string/numeric literals."""
    stmts: list[str] = []
    for raw in re.split(r"[;\n]+", body):
        s = re.sub(r"//.*", "", raw).strip()
        if not s or s in {"{", "}"}:
            continue
        # Preserve quoted strings and numbers, normalize generic identifiers.
        literals: list[str] = []
        def _keep(m: re.Match[str]) -> str:
            literals.append(m.group(0))
            return f"__LIT{len(literals) - 1}__"
        masked = _JS_LITERAL_RE.sub(_keep, s)
        masked = re.sub(r"\b(?:const|let|var)\s+[A-Za-z_]\w*", "VAR", masked)
        masked = re.sub(r"\s+", " ", masked)
        for i, lit in enumerate(literals):
            masked = masked.replace(f"__LIT{i}__", lit)
        stmts.append(masked)
    return stmts


def check_q402(files: list[Path], root: Path, file_contents: dict[str, str] | None = None) -> list[Diagnostic]:
    """Q402 (advisory, independent of FWL008): detect >=12-statement AST-equivalent pure helpers with literals retained."""
    buckets: dict[str, list[tuple[str, int, str, int]]] = defaultdict(list)
    for path in files:
        rel = rel_posix(path, root)
        raw = _read_dup_source(path, rel, file_contents)
        if path.suffix == ".py":
            try:
                tree = ast.parse(raw, filename=rel)
            except SyntaxError as exc:
                raise LintError(f"Python syntax error in {rel}:{exc.lineno}:{exc.offset}: {exc.msg}") from exc
            for node in ast.walk(tree):
                if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    stmt_count = sum(1 for n in ast.walk(node) if isinstance(n, ast.stmt)) - 1
                    if stmt_count >= Q402_MIN_STATEMENTS:
                        sig = _ast_shape_with_literals(ast.Module(body=node.body, type_ignores=[]))
                        digest = hashlib.sha256(sig.encode("utf-8")).hexdigest()
                        buckets[digest].append((rel, node.lineno, node.name, stmt_count))
        elif path.suffix in {".js", ".mjs", ".cjs", ".ts", ".tsx"}:
            for name, line, body in _extract_brace_functions(raw, rel, _PY_OR_JS_FN_RE):
                stmts = _js_normalized_stmts(body)
                if len(stmts) >= Q402_MIN_STATEMENTS:
                    digest = hashlib.sha256("\n".join(stmts).encode("utf-8")).hexdigest()
                    buckets[digest].append((rel, line, name, len(stmts)))

    diags: list[Diagnostic] = []
    for digest, hits in buckets.items():
        if len({h[0] for h in hits}) < 2:
            continue
        first_rel, first_line, first_name, count = sorted(hits)[0]
        for rel, line, name, _ in sorted(hits)[1:]:
            diags.append(Diagnostic(
                rule="Q402",
                severity="advisory",
                path=rel,
                line=line,
                column=1,
                symbol=name,
                base=Q402_MIN_STATEMENTS,
                actual=count,
                baselined=True,
                fix=f"structurally equivalent {count}-statement helper matches {first_rel}:{first_line} ({first_name}) [{digest[:8]}]",
            ))
    return diags
