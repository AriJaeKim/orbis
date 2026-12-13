"""Trace only mappings that can affect inherited or explicit child environments."""
import ast
import re
from collections import defaultdict

from .commands import ENV_PRELOAD, GITHUB_ENV
from .py_scope import FUNCTIONS, PROCESS, SCOPES, parameters, rebindings

ENVIRON = {"os.environ", "os.environb", "posix.environ", "nt.environ"}
GETENV = {"os.getenv", "os.getenvb"} | {name + ".get" for name in ENVIRON}
SETDEFAULT = {name + ".setdefault" for name in ENVIRON}
PUTENV = {"os.putenv", "posix.putenv", "nt.putenv"}
PATH_CALLS = {"os.path.expandvars", "expandvars", "open", "builtins.open", "Path", "pathlib.Path"}
ENV_PATH = re.compile(r"(?i)GITHUB_ENV")
MERGE = {"update", "__ior__"}
MUTATORS = MERGE | {"setdefault", "__setitem__"}
READS = {"get", "copy", "items", "keys", "values"}


def literal_keys(generator):
    return (isinstance(generator.target, ast.Name)
            and isinstance(generator.iter, (ast.List, ast.Tuple, ast.Set))
            and all(isinstance(item, ast.Constant) and isinstance(item.value, (str, bytes))
                    for item in generator.iter.elts))


def literal_subscript(node, parents):
    key, comp = node.slice, parents[node]
    if isinstance(key, ast.Name) and isinstance(comp, ast.DictComp) and len(comp.generators) == 1:
        generator = comp.generators[0]
        return literal_keys(generator) and generator.target.id == key.id
    return False


def known_use(node, parents, pending, value, shadowed):
    """Allow only consumers whose effects on the inherited mapping we understand."""
    parent = parents.get(node)
    if isinstance(parent, ast.AugAssign) and parent.target is node:
        return isinstance(parent.op, ast.BitOr)
    if not isinstance(node.ctx, ast.Load):
        return False
    if isinstance(parent, ast.Attribute):
        call = parents[parent]
        if not isinstance(call, ast.Call) or call.func is not parent:
            return False
        # __ior__ returns the original mapping, unlike update().
        if parent.attr == "__ior__" and not isinstance(parents[call], ast.Expr):
            return False
        if parent.attr == "pop":
            return bool(call.args) and isinstance(value(call.args[0]), (str, bytes))
        return parent.attr in READS | MUTATORS | {"clear"}
    if isinstance(parent, ast.Subscript) and parent.value is node:
        if isinstance(parent.ctx, (ast.Store, ast.Del)):
            return True  # checked by follow()
        if isinstance(parent.ctx, ast.Load):
            return literal_subscript(parent, parents) or isinstance(value(parent.slice), (str, bytes))
    if isinstance(parent, ast.BinOp) and isinstance(parent.op, ast.BitOr):
        pending.append(parent)
        return True
    if isinstance(parent, ast.Compare) and parent.comparators[-1] is node:
        return isinstance(parent.ops[-1], (ast.In, ast.NotIn))
    if isinstance(parent, ast.Dict) and any(k is None and v is node for k, v in zip(parent.keys, parent.values)):
        pending.append(parent)
        return True
    if isinstance(parent, ast.Call) and isinstance(parent.func, ast.Name) and parent.func.id == "dict":
        if "dict" not in shadowed and parent.args == [node]:
            pending.append(parent)
            return True
    return False


def check_environment(g, tree, owners, calls, resolve, value, shadowed):
    parents = {child: node for node in ast.walk(tree) for child in ast.iter_child_nodes(node)}
    pending = []
    escapes = []
    writes = defaultdict(list)
    aliases = defaultdict(set)
    definitions = defaultdict(list)
    returns = defaultdict(list)
    locals_by_scope = defaultdict(set)
    globals_by_scope = defaultdict(set)
    nonlocals_by_scope = defaultdict(set)

    def text(expr):
        key = expr.value if isinstance(expr, ast.Constant) else value(expr)
        if isinstance(key, bytes):
            return key.decode("ascii", errors="replace")
        return key

    def check(key):
        if not isinstance(key, str) or key.upper() in ENV_PRELOAD:
            g.dynamic("environment preload")

    def check_expr(expr):
        check(text(expr))

    def check_github_key(expr, *, require_known=False):
        key = text(expr)
        if not isinstance(key, str) and not require_known:
            return  # Subscripts are also checked by known_use, including literal-key comprehensions.
        if not isinstance(key, str) or GITHUB_ENV.fullmatch(key):
            g.dynamic("GITHUB_ENV write")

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
        if isinstance(expr, ast.IfExp):
            record(dest, expr.body)
            record(dest, expr.orelse)
            return
        if isinstance(expr, ast.BoolOp) and isinstance(expr.op, ast.Or):
            for item in expr.values:
                record(dest, item)
            return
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
        elif isinstance(target, (ast.Attribute, ast.Subscript)):
            escapes.append(expr)

    functions = defaultdict(list)
    competing = set()
    for node in ast.walk(tree):
        competing.update(rebindings(node))
        if isinstance(node, (ast.Import, ast.ImportFrom)):
            competing.update(a.asname or a.name.partition(".")[0] for a in node.names)
        elif isinstance(node, ast.ClassDef):
            competing.add(node.name)
        if isinstance(node, ast.Constant) and isinstance(node.value, (str, bytes)):
            if GITHUB_ENV.fullmatch(text(node)):
                g.dynamic("GITHUB_ENV write")
        if isinstance(node, SCOPES):
            locals_by_scope[node].update(parameters(node))
            competing.update(parameters(node))
        elif isinstance(node, ast.Global):
            globals_by_scope[owners.get(node)].update(node.names)
        elif isinstance(node, ast.Nonlocal):
            nonlocals_by_scope[owners.get(node)].update(node.names)
        elif isinstance(node, ast.Name) and isinstance(node.ctx, ast.Store):
            locals_by_scope[owners.get(node)].add(node.id)
            competing.add(node.id)
        elif isinstance(node, ast.Return):
            returns[owners.get(node)].append(node.value)

    for node in ast.walk(tree):
        if isinstance(node, (ast.Name, ast.Attribute)):
            targets = resolve(node)
            if ENVIRON.intersection(targets) and not known_use(node, parents, pending, value, shadowed):
                g.dynamic("environment preload")
            parent = parents[node]
            if not (isinstance(parent, ast.Call) and parent.func is node) and (
                    PUTENV.intersection(targets) or GETENV.intersection(targets)):
                g.dynamic("environment preload")
        # Storing the object exposes it through another access path. Unpacking
        # a mapping copies its entries, and assignment targets hold no values.
        if isinstance(node, ast.Dict):
            escapes.extend(v for k, v in zip(node.keys, node.values) if k is not None)
        elif isinstance(node, ast.Set) or (isinstance(node, (ast.List, ast.Tuple)) and isinstance(node.ctx, ast.Load)):
            escapes.extend(node.elts)
        elif isinstance(node, (ast.ListComp, ast.SetComp, ast.GeneratorExp)):
            escapes.append(node.elt)
        elif isinstance(node, ast.DictComp):
            escapes.append(node.value)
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

    def from_environment(expr):
        # Copies can expose GITHUB_ENV without sharing writes with the parent.
        todo = [expr]
        visited = set()
        while todo:
            item = todo.pop()
            if item in visited:
                continue
            visited.add(item)
            if ENVIRON.intersection(resolve(item)):
                return True
            if isinstance(item, ast.Name):
                todo.extend(definitions.get(slot(item), ()))
            elif isinstance(item, ast.BinOp) and isinstance(item.op, ast.BitOr):
                todo.extend((item.left, item.right))
            elif isinstance(item, ast.IfExp):
                todo.extend((item.body, item.orelse))
            elif isinstance(item, ast.NamedExpr):
                todo.append(item.value)
            elif isinstance(item, ast.BoolOp):
                todo.extend(item.values)
            elif isinstance(item, ast.DictComp):
                todo.extend(generator.iter for generator in item.generators)
            elif isinstance(item, ast.Dict):
                todo.extend(v for k, v in zip(item.keys, item.values) if k is None)
            elif isinstance(item, ast.Call):
                if isinstance(item.func, ast.Attribute) and item.func.attr in {"copy", "items"}:
                    todo.append(item.func.value)
                elif "dict" in resolve(item.func):
                    todo.extend(item.args)
                    todo.extend(kw.value for kw in item.keywords if kw.arg is None)
        return False

    # Inspect lexical bindings before recording arguments passed to local helpers.
    for node in ast.walk(tree):
        if isinstance(node, ast.Subscript) and from_environment(node.value):
            check_github_key(node.slice, require_known=isinstance(node.ctx, ast.Load)
                             and not literal_subscript(node, parents))
    defaults = []
    for call in calls:
        func = call.func
        targets = resolve(func)
        lookup = isinstance(func, ast.Attribute) and func.attr in {"get", "setdefault", "pop", "__getitem__"}
        if GETENV.intersection(targets) or SETDEFAULT.intersection(targets) or (
                lookup and from_environment(func.value)):
            key = call.args[0] if call.args else next((kw.value for kw in call.keywords if kw.arg == "key"), None)
            if lookup and func.attr == "setdefault":
                defaults.append(key)  # Diagnose inherited and child writes first in follow().
            else:
                check_github_key(key, require_known=True)

    def arguments(call):
        pending.extend(call.args)
        for kw in call.keywords:
            if kw.arg is None:
                pending.append(kw.value)
            else:
                check(kw.arg)

    def local_helper(func):
        if not isinstance(func, ast.Name) or func.id in competing or len(functions.get(func.id, ())) != 1:
            return None
        definition = functions[func.id][0]
        if definition.args.vararg or definition.args.kwarg or definition.decorator_list:
            return None
        scope = owners.get(func)
        while scope is not owners.get(definition):
            if scope is None:
                return None
            scope = owners.get(scope)
        return definition if not isinstance(scope, ast.ClassDef) else None

    for call in calls:
        targets = resolve(call.func)
        if PATH_CALLS.intersection(targets):
            for arg in (*call.args, *(kw.value for kw in call.keywords)):
                path = text(arg)
                if isinstance(path, str) and ENV_PATH.search(path):
                    g.dynamic("GITHUB_ENV write")
        if PUTENV.intersection(targets):
            check_expr(call.args[0] if call.args else None)
        if any(target.startswith("subprocess.") for target in targets):
            pending.extend(kw.value for kw in call.keywords if kw.arg == "env")
        func = call.func
        if isinstance(func, ast.Attribute) and func.attr in MUTATORS and reference(func.value):
            writes[slot(func.value)].append(call)
        # A local function with named parameters is followed below. Unknown
        # callees and unpacked arguments can retain or mutate a child mapping.
        local = local_helper(func)
        copy = isinstance(func, ast.Name) and func.id == "dict" and "dict" not in shadowed
        if not local and not copy:
            escapes.extend(call.args)
        else:
            escapes.extend(arg for arg in call.args if isinstance(arg, ast.Starred))
        for kw in call.keywords:
            if kw.arg is None or not (local or kw.arg == "env" and targets <= PROCESS):
                escapes.append(kw.value)
        if local:
            params = [a.arg for a in (*local.args.posonlyargs, *local.args.args)]
            for key, arg in zip(params, call.args):
                record((local, key), arg)
            for kw in call.keywords:
                record((local, kw.arg), kw.value)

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
                    and literal_keys(generator) and expr.key.id == generator.target.id):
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
        elif isinstance(expr, ast.BoolOp) and isinstance(expr.op, ast.Or):
            pending.extend(expr.values)
        elif isinstance(expr, ast.Call) and "dict" in resolve(expr.func):
            arguments(expr)
        elif isinstance(expr, ast.Call) and isinstance(expr.func, ast.Attribute) and expr.func.attr == "copy":
            pending.append(expr.func.value)
        elif isinstance(expr, ast.Call) and (local := local_helper(expr.func)):
            pending.extend(returns[local])
        elif not (isinstance(expr, ast.Constant) and expr.value is None):
            g.dynamic("environment preload")

    for key in defaults:
        check_github_key(key, require_known=True)

    # Only reject escapes of mappings that actually reach a child, including
    # aliases carried in a container supplied later through **kwargs.
    inspected = set()
    while escapes:
        expr = escapes.pop()
        if expr in inspected:
            continue
        inspected.add(expr)
        if isinstance(expr, ast.Name):
            key = slot(expr)
            if key is not None and key in seen:
                g.dynamic("environment preload")
            escapes.extend(definitions.get(key, ()))
        elif isinstance(expr, ast.Dict):
            escapes.extend(expr.values)
        elif isinstance(expr, (ast.List, ast.Tuple, ast.Set, ast.Starred, ast.IfExp, ast.BoolOp)):
            escapes.extend(ast.iter_child_nodes(expr))
