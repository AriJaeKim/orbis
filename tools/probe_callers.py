"""AST-based static extractor for Python HTTP probe callers (e.g. tools/doctor_probe.py)."""
import ast
import re

ROUTE = re.compile(r"/(?:api|v1)/[a-z0-9_/-]+")


def _call_name(node):
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        return node.attr
    return None


def _route_literal(node):
    if isinstance(node, ast.Constant) and isinstance(node.value, str) and ROUTE.fullmatch(node.value):
        return node.value
    return None


def _expr_routes(node, fn_routes, var_routes):
    if (lit := _route_literal(node)) is not None:
        return {lit}
    if isinstance(node, ast.Name):
        return set(var_routes.get(node.id, ()))
    if isinstance(node, ast.Call):
        name = _call_name(node.func)
        if name in fn_routes:
            return set(fn_routes[name])
        if name == "urlunsplit" and node.args and isinstance(node.args[0], (ast.Tuple, ast.List)):
            elts = node.args[0].elts
            if len(elts) == 5 and (lit := _route_literal(elts[2])) is not None:
                return {lit}
        if name == "urljoin" and len(node.args) >= 2 and (lit := _route_literal(node.args[1])) is not None:
            return {lit}
    return set()


def _request_routes(node, fn_routes, var_routes):
    if not isinstance(node, ast.Call) or _call_name(node.func) != "Request":
        return set()
    target = node.args[0] if node.args else next((kw.value for kw in node.keywords if kw.arg == "url"), None)
    return _expr_routes(target, fn_routes, var_routes) if target is not None else set()


def _scan_expr_opens(node, fn_routes, var_routes, req_routes, called):
    if node is None:
        return
    for sub in ast.walk(node):
        if not isinstance(sub, ast.Call):
            continue
        is_attr_open = isinstance(sub.func, ast.Attribute) and sub.func.attr == "open"
        is_urlopen = _call_name(sub.func) == "urlopen"
        if not (is_attr_open or is_urlopen):
            continue
        arg = sub.args[0] if sub.args else next(
            (kw.value for kw in sub.keywords if kw.arg in {"fullurl", "url"}), None)
        if arg is None:
            continue
        if isinstance(arg, ast.Name) and arg.id in req_routes:
            called.update(req_routes[arg.id])
        elif (inline := _request_routes(arg, fn_routes, var_routes)):
            called.update(inline)
        elif is_urlopen:
            called.update(_expr_routes(arg, fn_routes, var_routes))


def _walk_probe_stmts(stmts, fn_routes, var_routes, req_routes, called):
    for stmt in stmts:
        if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            continue
        if isinstance(stmt, (ast.Assign, ast.AnnAssign)) and stmt.value is not None:
            targets = stmt.targets if isinstance(stmt, ast.Assign) else [stmt.target]
            _scan_expr_opens(stmt.value, fn_routes, var_routes, req_routes, called)
            r_routes = _request_routes(stmt.value, fn_routes, var_routes)
            u_routes = _expr_routes(stmt.value, fn_routes, var_routes)
            for target in targets:
                if isinstance(target, ast.Name):
                    var_routes.pop(target.id, None)
                    req_routes.pop(target.id, None)
                    if r_routes:
                        req_routes[target.id] = r_routes
                    elif u_routes:
                        var_routes[target.id] = u_routes
            continue
        if isinstance(stmt, (ast.With, ast.AsyncWith)):
            for item in stmt.items:
                _scan_expr_opens(item.context_expr, fn_routes, var_routes, req_routes, called)
        elif isinstance(stmt, (ast.Expr, ast.Return)):
            _scan_expr_opens(stmt.value, fn_routes, var_routes, req_routes, called)
        else:
            for attr in ("test", "iter"):
                _scan_expr_opens(getattr(stmt, attr, None), fn_routes, var_routes, req_routes, called)
        for attr in ("body", "orelse", "finalbody"):
            child = getattr(stmt, attr, None)
            if isinstance(child, list):
                _walk_probe_stmts(child, fn_routes, var_routes, req_routes, called)
        for handler in getattr(stmt, "handlers", ()):
            _walk_probe_stmts(handler.body, fn_routes, var_routes, req_routes, called)


def python_probe_callers(source):
    """Extract verified urllib Request/open routes from a Python probe module via AST."""
    try:
        tree = ast.parse(source)
    except SyntaxError:
        return set()
    fn_routes = {}
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            returned = set()
            for sub in ast.walk(node):
                if isinstance(sub, ast.Return) and sub.value is not None:
                    returned.update(_expr_routes(sub.value, {}, {}))
            if returned:
                fn_routes[node.name] = returned
    called = set()
    _walk_probe_stmts(tree.body, fn_routes, {}, {}, called)
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            _walk_probe_stmts(node.body, fn_routes, {}, {}, called)
    return called
