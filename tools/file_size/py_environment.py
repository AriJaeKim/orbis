"""Trace only mappings that can affect inherited or explicit child environments."""
import ast
from collections import defaultdict

from .commands import ENV_PRELOAD
from .py_scope import FUNCTIONS, SCOPES, parameters

ENVIRON = {"os.environ", "os.environb", "posix.environ", "nt.environ"}
PUTENV = {"os.putenv", "posix.putenv", "nt.putenv"}
MERGE = {"update", "__ior__"}
MUTATORS = MERGE | {"setdefault", "__setitem__"}


def check_environment(g, tree, owners, calls, resolve, value):
    pending = []
    writes = defaultdict(list)
    aliases = defaultdict(set)
    definitions = defaultdict(list)
    returns = defaultdict(list)
    locals_by_scope = defaultdict(set)
    globals_by_scope = defaultdict(set)
    nonlocals_by_scope = defaultdict(set)

    def check(key):
        if isinstance(key, bytes):
            key = key.decode("ascii", errors="replace")
        if not isinstance(key, str) or key.upper() in ENV_PRELOAD:
            g.dynamic("environment preload")

    def check_expr(expr):
        check(expr.value if isinstance(expr, ast.Constant) else value(expr))

    def reference(expr):
        return isinstance(expr, ast.Name) or not ENVIRON.isdisjoint(resolve(expr))

    def slot(node):
        if ENVIRON.intersection(resolve(node)):
            return None
        scope = owners.get(node)
        while scope:
            if node.id in globals_by_scope[scope]:
                scope = None
                break
            if node.id in locals_by_scope[scope] and node.id not in nonlocals_by_scope[scope]:
                break
            scope = owners.get(scope)
        return scope, node.id

    def record(dest, expr):
        definitions[dest].append(expr)
        if reference(expr):
            source = slot(expr)
            aliases[source].add(dest)
            aliases[dest].add(source)

    def bind(target, expr):
        if isinstance(target, (ast.Tuple, ast.List)) and isinstance(expr, (ast.Tuple, ast.List)):
            for dest, item in zip(target.elts, expr.elts):
                bind(dest, item)
        elif isinstance(target, ast.Name) and expr is not None:
            record(slot(target), expr)

    functions = defaultdict(list)
    for node in ast.walk(tree):
        if isinstance(node, SCOPES):
            locals_by_scope[node].update(parameters(node))
        elif isinstance(node, ast.Global):
            globals_by_scope[owners.get(node)].update(node.names)
        elif isinstance(node, ast.Nonlocal):
            nonlocals_by_scope[owners.get(node)].update(node.names)
        elif isinstance(node, ast.Name) and isinstance(node.ctx, ast.Store):
            locals_by_scope[owners.get(node)].add(node.id)
        elif isinstance(node, ast.Return):
            returns[owners.get(node)].append(node.value)

    for node in ast.walk(tree):
        if isinstance(node, FUNCTIONS):
            functions[node.name].append(node)
            args = node.args
            for param, default in zip(reversed([*args.posonlyargs, *args.args]), reversed(args.defaults)):
                record((node, param.arg), default)
            for param, default in zip(args.kwonlyargs, args.kw_defaults):
                if default is not None:
                    record((node, param.arg), default)
        elif isinstance(node, (ast.Assign, ast.AnnAssign, ast.NamedExpr)):
            for target in node.targets if isinstance(node, ast.Assign) else [node.target]:
                bind(target, node.value)
        elif isinstance(node, ast.Subscript) and isinstance(node.ctx, ast.Store):
            if reference(node.value):
                writes[slot(node.value)].append(node)
        elif isinstance(node, ast.AugAssign) and isinstance(node.op, ast.BitOr):
            if reference(node.target):
                definitions[slot(node.target)].append(node.value)

    def arguments(call):
        pending.extend(call.args)
        for kw in call.keywords:
            if kw.arg is None:
                pending.append(kw.value)
            else:
                check(kw.arg)

    for call in calls:
        targets = resolve(call.func)
        if PUTENV.intersection(targets):
            check_expr(call.args[0] if call.args else None)
        if any(target.startswith("subprocess.") for target in targets):
            pending.extend(kw.value for kw in call.keywords if kw.arg == "env")
        func = call.func
        if isinstance(func, ast.Attribute) and func.attr in MUTATORS and reference(func.value):
            writes[slot(func.value)].append(call)
        if isinstance(func, ast.Name):
            for definition in functions.get(func.id, ()):
                params = [a.arg for a in (*definition.args.posonlyargs, *definition.args.args)]
                for key, arg in zip(params, call.args):
                    record((definition, key), arg)
                for kw in call.keywords:
                    record((definition, kw.arg), kw.value)

    seen = set()

    def follow(root):
        # Aliases share mutations. Copies inherit their source's keys only.
        todo = [root]
        while todo:
            key = todo.pop()
            if key in seen:
                continue
            seen.add(key)
            todo.extend(aliases[key])
            pending.extend(definitions[key])
            for write in writes[key]:
                if isinstance(write, ast.Subscript):
                    check_expr(write.slice)
                elif write.func.attr in MERGE:
                    arguments(write)
                else:
                    check_expr(write.args[0] if write.args else None)

    follow(None)
    visited = set()
    while pending:
        expr = pending.pop()
        if expr in visited:
            continue
        visited.add(expr)
        if reference(expr):
            key = slot(expr)
            if key is not None and key not in definitions:
                g.dynamic("environment preload")
            follow(key)
        elif isinstance(expr, ast.Dict):
            for key, item in zip(expr.keys, expr.values):
                if key is None:
                    pending.append(item)
                else:
                    check_expr(key)
        elif isinstance(expr, ast.DictComp):
            generator = expr.generators[0]
            if (len(expr.generators) == 1 and isinstance(expr.key, ast.Name)
                    and isinstance(generator.target, ast.Name) and expr.key.id == generator.target.id
                    and isinstance(generator.iter, (ast.List, ast.Tuple, ast.Set))):
                for item in generator.iter.elts:
                    check_expr(item)
            else:
                check_expr(expr.key)
        elif isinstance(expr, (ast.Tuple, ast.List)):
            for pair in expr.elts:
                check_expr(pair.elts[0] if isinstance(pair, (ast.Tuple, ast.List)) and pair.elts else None)
        elif isinstance(expr, ast.BinOp) and isinstance(expr.op, ast.BitOr):
            pending.extend((expr.left, expr.right))
        elif isinstance(expr, ast.IfExp):
            pending.extend((expr.body, expr.orelse))
        elif isinstance(expr, ast.Call) and "dict" in resolve(expr.func):
            arguments(expr)
        elif isinstance(expr, ast.Call) and isinstance(expr.func, ast.Attribute) and expr.func.attr == "copy":
            pending.append(expr.func.value)
        elif isinstance(expr, ast.Call) and isinstance(expr.func, ast.Name) and expr.func.id in functions:
            for definition in functions[expr.func.id]:
                pending.extend(returns[definition])
        elif not (isinstance(expr, ast.Constant) and expr.value is None):
            g.dynamic("environment preload")
