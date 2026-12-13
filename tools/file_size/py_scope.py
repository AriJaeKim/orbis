"""Python binding and mutable argument escape analysis."""
import ast
from collections import defaultdict

PROCESS = {"subprocess." + method for method in ("run", "check_call", "check_output", "call", "Popen")}
FUNCTIONS = (ast.FunctionDef, ast.AsyncFunctionDef)
SCOPES = (*FUNCTIONS, ast.ClassDef, ast.Lambda)
READ_ONLY = {
    "len", "print", "repr", "str", "tuple", "list", "sorted", "bool", "type", "id",
    "enumerate", "zip", "all", "any",
}
ESCAPES = (ast.List, ast.Tuple, ast.Set, ast.Dict, ast.Starred, ast.IfExp, ast.BoolOp,
           ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp)
MUTATORS = {
    "append", "extend", "insert", "pop", "remove", "clear", "reverse", "sort",
    "__setitem__", "__delitem__", "__iadd__", "__imul__", "update", "setdefault", "popitem",
    "add", "discard", "difference_update", "intersection_update", "symmetric_difference_update",
}


def stored_names(target):
    return (n.id for n in ast.walk(target) if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Store))


def rebindings(node):
    """Other local bindings that shadow names in this scope."""
    if isinstance(node, (ast.ExceptHandler, ast.MatchAs, ast.MatchStar)) and node.name:
        yield node.name
    elif isinstance(node, ast.MatchMapping) and node.rest:
        yield node.rest
    elif isinstance(node, (ast.comprehension, ast.withitem)):
        target = node.target if isinstance(node, ast.comprehension) else node.optional_vars
        if target:
            yield from stored_names(target)


def parameters(owner):
    if isinstance(owner, (*FUNCTIONS, ast.Lambda)):
        args = owner.args
        for arg in (*args.posonlyargs, *args.args, *args.kwonlyargs, args.vararg, args.kwarg):
            if arg:
                yield arg.arg


def body_of(owner):
    return [owner.body] if isinstance(owner, ast.Lambda) else owner.body


def mutations(tree, resolve, shadowed):
    """Follow alias chains in both directions, regardless of statement or scope order."""
    links = defaultdict(set)
    changed, escaped = set(), set()
    for node in ast.walk(tree):
        if isinstance(node, (ast.Global, ast.Nonlocal)):
            changed.update(node.names)
        elif isinstance(node, ast.AugAssign) and isinstance(node.target, ast.Name):
            changed.add(node.target.id)
        elif isinstance(node, ast.Subscript) and isinstance(node.ctx, (ast.Store, ast.Del)):
            if isinstance(node.value, ast.Name):
                changed.add(node.value.id)
        elif isinstance(node, (ast.Assign, ast.AnnAssign, ast.NamedExpr)):
            targets = node.targets if isinstance(node, ast.Assign) else [node.target]
            names = {target.id for target in targets if isinstance(target, ast.Name)}
            if len(targets) > 1 and any(not isinstance(t, ast.Name) for t in targets):
                escaped.update(names)
            expr = node.value
            if isinstance(expr, ast.Name):
                names.add(expr.id)
                if any(isinstance(t, (ast.Attribute, ast.Subscript)) for t in targets):
                    escaped.add(expr.id)
            for key in names:
                links[key].update(names)
        elif isinstance(node, ast.Attribute) and node.attr in MUTATORS and isinstance(node.value, ast.Name):
            changed.add(node.value.id)
        elif isinstance(node, (*ESCAPES, ast.arguments)):
            expressions = (*node.defaults, *node.kw_defaults) if isinstance(node, ast.arguments) else (node,)
            for expr in expressions:
                if expr:
                    escaped.update(n.id for n in ast.walk(expr)
                                   if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Load))
        elif isinstance(node, ast.Call):
            func = node.func
            if isinstance(func, ast.Name) and func.id not in shadowed and func.id in READ_ONLY:
                continue
            if resolve(func) <= PROCESS:
                continue
            for arg in (*node.args, *(kw.value for kw in node.keywords)):
                if isinstance(arg, ast.Name):
                    escaped.add(arg.id)

    def closure(keys):
        pending = list(keys)
        while pending:
            unseen = links[pending.pop()] - keys
            pending.extend(unseen)
            keys.update(unseen)
        return keys

    return closure(changed), closure(escaped)
