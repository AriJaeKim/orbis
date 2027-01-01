"""Python AST rules: Q201 (dupe keys/redefs/mutable defaults), FWL004 (timeout), FWL005 (except pass), FWL006 (unused imports), Q401 (decisions)."""

from __future__ import annotations

import ast
from pathlib import Path

from tools.ai_lint.common import Diagnostic, LintError, read_text_lf, rel_posix

PYTHON_DIRS = ("tools", "android")
DECISION_THRESHOLD = 15


def _parse_python(text: str, rel: str) -> ast.Module:
    try:
        return ast.parse(text, filename=rel)
    except SyntaxError as exc:
        raise LintError(f"Python syntax error in {rel}:{exc.lineno}:{exc.offset}: {exc.msg}") from exc


def _is_overload_or_accessor(node: ast.FunctionDef | ast.AsyncFunctionDef) -> bool:
    for dec in node.decorator_list:
        if isinstance(dec, ast.Name) and dec.id == "overload":
            return True
        if isinstance(dec, ast.Attribute) and dec.attr in {"overload", "setter", "deleter"}:
            return True
    return False


def _literal_key(node: ast.expr | None) -> tuple[type, object] | None:
    if isinstance(node, ast.Constant):
        # Distinguish bool vs int in Python dict keys (True == 1, keep literal type check for exact dupe).
        return (type(node.value), node.value)
    return None


def _is_mutable_default(node: ast.expr) -> bool:
    if isinstance(node, (ast.List, ast.Dict, ast.Set)):
        return True
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id in {"list", "dict", "set"}:
        return not node.args and not node.keywords
    return False


def _check_body_redefs(stmts: list[ast.stmt], rel: str, diags: list[Diagnostic]) -> None:
    seen: dict[str, int] = {}
    for stmt in stmts:
        if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef)):
            if _is_overload_or_accessor(stmt):
                continue
            if stmt.name in seen and not stmt.name.startswith("_"):
                diags.append(Diagnostic(
                    rule="Q201", severity="error", path=rel, line=stmt.lineno, column=stmt.col_offset + 1,
                    symbol=stmt.name,
                    fix=f"duplicate function definition {stmt.name!r} (first at line {seen[stmt.name]})",
                ))
            else:
                seen[stmt.name] = stmt.lineno
        elif isinstance(stmt, ast.ClassDef):
            if stmt.name in seen:
                diags.append(Diagnostic(
                    rule="Q201", severity="error", path=rel, line=stmt.lineno, column=stmt.col_offset + 1,
                    symbol=stmt.name,
                    fix=f"duplicate class definition {stmt.name!r} (first at line {seen[stmt.name]})",
                ))
            else:
                seen[stmt.name] = stmt.lineno
            _check_body_redefs(stmt.body, rel, diags)


def _is_subprocess_call(node: ast.Call) -> str | None:
    if isinstance(node.func, ast.Attribute) and isinstance(node.func.value, ast.Name):
        if node.func.value.id == "subprocess" and node.func.attr in {"run", "check_output", "check_call"}:
            return f"subprocess.{node.func.attr}"
    return None


def _is_broad_pass_handler(handler: ast.ExceptHandler) -> bool:
    if handler.type is not None:
        if not (isinstance(handler.type, ast.Name) and handler.type.id in {"Exception", "BaseException"}):
            return False
    body = [s for s in handler.body if not (isinstance(s, ast.Expr) and isinstance(s.value, ast.Constant) and isinstance(s.value.value, str))]
    if len(body) != 1:
        return False
    stmt = body[0]
    return isinstance(stmt, ast.Pass) or (
        isinstance(stmt, ast.Expr) and isinstance(stmt.value, ast.Constant) and stmt.value.value is Ellipsis
    )


def _collect_all_exports(tree: ast.Module) -> set[str]:
    exports: set[str] = set()
    for stmt in tree.body:
        if isinstance(stmt, ast.Assign):
            if any(isinstance(t, ast.Name) and t.id == "__all__" for t in stmt.targets):
                if isinstance(stmt.value, (ast.List, ast.Tuple, ast.Set)):
                    for elt in stmt.value.elts:
                        if isinstance(elt, ast.Constant) and isinstance(elt.value, str):
                            exports.add(elt.value)
    return exports


def _check_unused_imports(tree: ast.Module, text: str, rel: str, diags: list[Diagnostic]) -> None:
    if rel.endswith("__init__.py"):
        return
    lines = text.splitlines()
    exports = _collect_all_exports(tree)
    imports: list[tuple[str, int, int, str]] = []
    # Skip TYPE_CHECKING-only and __future__ imports.
    skip_nodes: set[int] = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.If) and (
            (isinstance(node.test, ast.Name) and node.test.id == "TYPE_CHECKING")
            or (isinstance(node.test, ast.Attribute) and node.test.attr == "TYPE_CHECKING")
        ):
            for child in ast.walk(node):
                skip_nodes.add(id(child))
    for node in tree.body:
        if id(node) in skip_nodes:
            continue
        if isinstance(node, ast.Import):
            for alias in node.names:
                bound = alias.asname or alias.name.split(".")[0]
                if not bound.startswith("_"):
                    imports.append((bound, node.lineno, node.col_offset + 1, alias.name))
        elif isinstance(node, ast.ImportFrom):
            if node.module == "__future__":
                continue
            for alias in node.names:
                if alias.name == "*":
                    continue
                bound = alias.asname or alias.name
                if not bound.startswith("_"):
                    imports.append((bound, node.lineno, node.col_offset + 1, f"{node.module or ''}.{alias.name}"))
    if not imports:
        return
    used_names: set[str] = set(exports)
    for node in ast.walk(tree):
        if isinstance(node, ast.Name):
            used_names.add(node.id)
        elif isinstance(node, ast.Constant) and isinstance(node.value, str):
            # Conservative check for string forward references / type annotations.
            for bound, _, _, _ in imports:
                if bound in node.value:
                    used_names.add(bound)
    for bound, line, col, orig in imports:
        if bound in used_names:
            continue
        line_text = lines[line - 1] if 1 <= line <= len(lines) else ""
        if "noqa" in line_text:
            continue
        diags.append(Diagnostic(
            rule="FWL006", severity="error", path=rel, line=line, column=col,
            symbol=bound, fix=f"remove unused import {bound} ({orig})",
        ))


def count_python_decisions(func: ast.FunctionDef | ast.AsyncFunctionDef) -> int:
    """Count AST decision branches inside a Python function."""
    count = 1
    for node in ast.walk(func):
        if isinstance(node, (ast.If, ast.For, ast.AsyncFor, ast.While, ast.ExceptHandler, ast.IfExp, ast.With, ast.AsyncWith)):
            count += 1
        elif isinstance(node, ast.BoolOp):
            count += max(0, len(node.values) - 1)
        elif isinstance(node, ast.comprehension):
            count += 1 + len(node.ifs)
    return count


def check_python_file(path: Path, root: Path, rules: set[str] | None = None, *, text_override: str | None = None) -> list[Diagnostic]:
    """Run Python AST rules on a single file."""
    rel = rel_posix(path, root)
    text = text_override if text_override is not None else read_text_lf(path)
    tree = _parse_python(text, rel)
    diags: list[Diagnostic] = []
    want = lambda r: rules is None or r in rules

    if want("Q201"):
        _check_body_redefs(tree.body, rel, diags)
    if want("FWL006"):
        _check_unused_imports(tree, text, rel, diags)

    for node in ast.walk(tree):
        if want("Q201") and isinstance(node, ast.Dict):
            seen_keys: dict[tuple[type, object], int] = {}
            for k in node.keys:
                lk = _literal_key(k)
                if lk is None:
                    continue
                if lk in seen_keys:
                    diags.append(Diagnostic(
                        rule="Q201", severity="error", path=rel, line=k.lineno, column=k.col_offset + 1,
                        symbol=repr(lk[1]),
                        fix=f"duplicate dict literal key {lk[1]!r} (first at line {seen_keys[lk]})",
                    ))
                else:
                    seen_keys[lk] = k.lineno
        elif want("Q201") and isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            for default in list(node.args.defaults) + [d for d in node.args.kw_defaults if d is not None]:
                if _is_mutable_default(default):
                    diags.append(Diagnostic(
                        rule="Q201", severity="error", path=rel, line=default.lineno, column=default.col_offset + 1,
                        symbol=node.name,
                        fix=f"mutable literal default in {node.name}(); default to None and initialize inside body",
                    ))
        if want("FWL004") and isinstance(node, ast.Call):
            callee = _is_subprocess_call(node)
            if callee and not any(kw.arg == "timeout" for kw in node.keywords):
                diags.append(Diagnostic(
                    rule="FWL004", severity="error", path=rel, line=node.lineno, column=node.col_offset + 1,
                    symbol=callee, fix=f"add explicit timeout=<seconds> to {callee}()",
                ))
        if want("FWL005") and isinstance(node, ast.ExceptHandler) and _is_broad_pass_handler(node):
            diags.append(Diagnostic(
                rule="FWL005", severity="error", path=rel, line=node.lineno, column=node.col_offset + 1,
                symbol="except: pass",
                fix="narrow exception type or handle/log error instead of bare/Exception pass",
            ))
        if want("Q401") and isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            decisions = count_python_decisions(node)
            if decisions > DECISION_THRESHOLD:
                diags.append(Diagnostic(
                    rule="Q401", severity="report", path=rel, line=node.lineno, column=node.col_offset + 1,
                    symbol=node.name, base=DECISION_THRESHOLD, actual=decisions, baselined=True,
                    fix=f"function {node.name} has {decisions} decision branches (> {DECISION_THRESHOLD})",
                ))
    return diags
