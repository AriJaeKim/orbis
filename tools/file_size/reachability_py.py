"""Static Python import, path and wrapper analysis with no candidate execution."""
import ast
import shlex
from collections import defaultdict
from posixpath import dirname

from .commands import command
from .globs import path

PROCESS = {"subprocess." + method for method in ("run", "check_call", "check_output", "call", "Popen")}
SHELL = {"subprocess.getoutput", "subprocess.getstatusoutput", "os.system", "os.popen"}
UNSUPPORTED = ("os.exec", "os.spawn", "asyncio.create_subprocess_")
LOAD = {"spec_from_file_location", "run_path", "load_module", "import_module", "__import__", "run_module"}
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


def module(g, dotted, roots, run=False, relative=False, inherited=None):
    if not dotted:
        return
    parts = dotted.split(".")
    local = relative
    found = False
    for root in roots:
        folder = path(root, parts[0])
        local |= any(p.startswith(folder + "/") for p in g.blobs)
        for end in range(1, len(parts)):
            init = path(root, *parts[:end], "__init__.py")
            if init in g.blobs:
                g.promote(init, python_roots=inherited)
        leaf = path(root, *parts)
        candidates = [leaf + ".py", path(leaf, "__init__.py")]
        if run:
            candidates.append(path(leaf, "__main__.py"))
        for candidate in candidates:
            if candidate in g.blobs:
                found = True
                g.promote(candidate, python_roots=inherited)
        if not run and any(p.startswith(leaf + "/") for p in g.blobs):
            found = True
    if local and not found:
        g.dynamic(f"unresolved module {dotted}")


def symbol(node):
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        return symbol(node.value) + "." + node.attr
    return ""


def value(node, env):
    if isinstance(node, ast.Constant) and isinstance(node.value, (str, int)):
        return node.value
    if isinstance(node, ast.Name):
        return env.get(node.id)
    if isinstance(node, ast.Attribute):
        if symbol(node) == "sys.executable":
            return "python"
        base = value(node.value, env)
        if node.attr == "parent" and isinstance(base, str):
            return dirname(base) or "."
    if isinstance(node, ast.Subscript) and isinstance(node.value, ast.Attribute):
        if node.value.attr == "parents":
            base = value(node.value.value, env)
            index = value(node.slice, env)
            if isinstance(base, str) and isinstance(index, int):
                for _ in range(min(index + 1, len(base) + 1)):
                    base = dirname(base) or "."
                return base
    if isinstance(node, (ast.Tuple, ast.List)):
        items = []
        for el in node.elts:
            if isinstance(el, ast.Starred):
                items.extend(value(el.value, env) or [None])
            else:
                items.append(value(el, env))
        return tuple(items) if isinstance(node, ast.Tuple) else items
    if isinstance(node, ast.JoinedStr):
        parts = [value(x.value if isinstance(x, ast.FormattedValue) else x, env) for x in node.values]
        if all(isinstance(part, str) for part in parts):
            return "".join(parts)
    if isinstance(node, ast.BinOp):
        left, right = value(node.left, env), value(node.right, env)
        if isinstance(left, str) and isinstance(right, str) and isinstance(node.op, ast.Div):
            return path(left, right)
        if isinstance(node.op, ast.Add) and isinstance(left, (list, tuple, str)) and type(left) is type(right):
            return left + right
    if isinstance(node, ast.Call):
        func = symbol(node.func).split(".")[-1]
        args = [value(n, env) for n in node.args]
        if func in {"resolve", "absolute"} and isinstance(node.func, ast.Attribute):
            return value(node.func.value, env)
        if args and func == "list" and isinstance(args[0], (list, tuple)):
            return list(args[0])
        if args and func in {"str", "abspath", "realpath", "normpath"}:
            return args[0]
        if args and all(isinstance(x, str) for x in args):
            if func in {"Path", "join"}:
                return path(*args)
            if func == "dirname":
                return dirname(args[0]) or "."
    return None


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


def scan(g, name, source, cwd="."):
    tree = ast.parse(source, filename=name)
    inherited = g.python_roots.get(name, set()).copy()
    aliases = defaultdict(set)
    aliases["__import__"].add("__import__")
    owners = {}
    assignments = defaultdict(list)
    ambiguous = defaultdict(set)
    declarations = defaultdict(set)
    conditional = {}
    calls = []
    receivers = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.ImportFrom):
            for alias in node.names:
                if node.module == "subprocess" and alias.name == "*":
                    g.dynamic("subprocess wildcard import")
                aliases[alias.asname or alias.name].add((node.module or "") + "." + alias.name)
        elif isinstance(node, ast.Attribute):
            receivers.add(node.value)
        elif isinstance(node, ast.Import):
            for alias in node.names:
                root = alias.name.partition(".")[0]
                aliases[alias.asname or root].add(alias.name if alias.asname else root)
        elif isinstance(node, SCOPES):
            for statement in body_of(node):
                for sub in ast.walk(statement):
                    owners[sub] = node
        elif isinstance(node, ast.Call):
            calls.append(node)

    def resolve(node):
        first, dot, rest = symbol(node).partition(".")
        return {target + dot + rest for target in aliases.get(first, {first})}

    def position(node):
        return node.lineno, node.col_offset

    called = {call.func for call in calls}
    for node in ast.walk(tree):
        if isinstance(node, (ast.Name, ast.Attribute)) and isinstance(node.ctx, ast.Load):
            for target in resolve(node):
                if target == "subprocess" and node not in receivers:
                    g.dynamic("subprocess reference")
                elif target.startswith(UNSUPPORTED) or target == "pty.spawn":
                    g.dynamic(target)
                elif node not in called and (target.startswith("subprocess.") or target in SHELL):
                    g.dynamic("subprocess reference")
        owner = owners.get(node)
        ambiguous[owner].update(rebindings(node))
        if isinstance(node, (*FUNCTIONS, ast.ClassDef)):
            declarations[owner].add(node.name)
        elif isinstance(node, (ast.Import, ast.ImportFrom)):
            declarations[owner].update(alias.asname or alias.name.partition(".")[0] for alias in node.names)
        if isinstance(node, ast.If) and node in body_of(owner or tree):
            for branch in (node.body, node.orelse):
                for statement in branch:
                    if isinstance(statement, (ast.Assign, ast.AnnAssign)):
                        conditional[statement] = branch
        if isinstance(node, (ast.Assign, ast.AnnAssign, ast.AugAssign, ast.NamedExpr,
                             ast.For, ast.AsyncFor)):
            targets = node.targets if isinstance(node, ast.Assign) else [node.target]
            for target in targets:
                base = target.value if isinstance(target, ast.Subscript) else target
                if "sys.path" in resolve(base):
                    g.dynamic("sys.path")
                if isinstance(target, ast.Name):
                    assignments[owner].append((node, target.id))
                elif isinstance(target, (ast.Tuple, ast.List)):
                    ambiguous[owner].update(stored_names(target))

    shadowed = {n.id for n in ast.walk(tree) if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Store)}
    shadowed.update(n.arg for n in ast.walk(tree) if isinstance(n, ast.arg))
    shadowed.update(*declarations.values())
    changed, escaped = mutations(tree, resolve, shadowed)
    for owner, writes in assignments.items():
        writes.sort(key=lambda pair: position(pair[0]))
        body = set(body_of(owner or tree))
        seen = declarations[owner].copy()
        seen.update(parameters(owner))
        for assignment, key in writes:
            # A conditional write may never execute. No write in this
            # scope can supply a unique value if the name is rebound.
            direct = assignment in body or assignment in conditional
            if key in seen or not direct or not isinstance(assignment, (ast.Assign, ast.AnnAssign)):
                ambiguous[owner].add(key)
            seen.add(key)

    def safe_value(key, item):
        # Lists are the only mutable containers value() can resolve. Other
        # mutable expressions already return None. Check wrapper arguments too.
        return None if key in escaped and isinstance(item, list) else item

    def bind(scope, owner=None, before=None, arguments=None):
        # Invalidate inherited values and wrapper arguments without turning
        # unrelated imports (e.g. sys in sys.executable) into unknown paths.
        enclosing = owner
        while enclosing:
            if not isinstance(enclosing, ast.ClassDef):
                local = {key for _, key in assignments[enclosing]}
                local.update(parameters(enclosing))
                scope.update(dict.fromkeys(local | ambiguous[enclosing] | declarations[enclosing]))
            enclosing = owners.get(enclosing)
        if arguments:
            scope.update({key: safe_value(key, item) for key, item in arguments.items()})
        unknown = ambiguous[owner] | changed
        scope.update(dict.fromkeys(unknown | declarations[owner].intersection(scope)))
        for assignment, key in assignments[owner]:
            if before is not None and position(assignment) >= position(before):
                break
            if key not in unknown:
                # A single if-local write is definite only for subsequent
                # statements in that same arm, never after the join.
                branch = conditional.get(assignment)
                definite = not branch or before and any(
                    position(stmt) > position(assignment) and before in ast.walk(stmt) for stmt in branch
                )
                scope[key] = safe_value(key, value(assignment.value, scope)) if definite else None
        return scope

    env = bind({"__file__": name})

    def local_scope(call):
        owner = owners.get(call)
        if owner:
            return bind(env.copy(), owner, call)
        return bind({"__file__": name}, before=call)

    for call in calls:
        for target in resolve(call.func):
            if not target.startswith("sys.path."):
                continue
            directory = value(call.args[-1], local_scope(call)) if call.args else None
            if target in {"sys.path.insert", "sys.path.append"} and isinstance(directory, str):
                inherited.add(directory)
            else:
                g.dynamic("sys.path")
    roots = {".", dirname(name), cwd or "."} | inherited
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for item in node.names:
                module(g, item.name, roots, inherited=inherited)
        if isinstance(node, ast.ImportFrom):
            search = roots
            if node.level:
                search = {path(dirname(name), *([".."] * (node.level - 1)))}
            module(g, node.module, search, relative=bool(node.level), inherited=inherited)
            for item in node.names:
                if item.name == "*":
                    continue
                leaf = (node.module or "").replace(".", "/")
                for root in search:
                    target = path(root, leaf, item.name)
                    for p in (target + ".py", path(target, "__init__.py")):
                        if p in g.blobs:
                            g.promote(p, python_roots=inherited)

    def shell_command(script, directory):
        from .reachability_shell import scan as scan_shell

        if not isinstance(script, str) or not isinstance(directory, str):
            g.dynamic("subprocess shell")
        else:
            scan_shell(g, name, script, directory, inline_command=True)

    def evaluate(call, scope, target):
        method = target.split(".")[-1]
        args = [value(a, scope) for a in call.args]
        kwargs = {kw.arg: value(kw.value, scope) for kw in call.keywords}
        if target.startswith("subprocess.") and None in kwargs:
            g.dynamic("subprocess keywords")
        if target in SHELL:
            shell_command(args[0] if args else kwargs.get("cmd"), cwd)
        elif target in PROCESS:
            # An ambiguous executable can otherwise look like an unrelated
            # program and bypass the interpreter-specific argument checks.
            operands = list(call.args)
            operands.extend(kw.value for kw in call.keywords if kw.arg in {"args", "cwd", "executable", "shell"})
            if any(isinstance(n, ast.Name) and n.id in scope and scope[n.id] is None
                   for arg in operands for n in ast.walk(arg)):
                g.dynamic("subprocess argument")
            argv = args[0] if args else kwargs.get("args")
            directory = kwargs.get("cwd", cwd)
            shell = next((kw.value for kw in call.keywords if kw.arg == "shell"), None)
            if shell is not None and not (isinstance(shell, ast.Constant) and shell.value is False):
                shell_command(argv, directory)
                return
            if isinstance(argv, str):
                argv = shlex.split(argv)
            command(g, name, argv if isinstance(argv, (list, tuple)) else [], directory)
        elif target.startswith("subprocess."):
            g.dynamic("subprocess call")
        elif method in LOAD:
            index = 1 if method == "spec_from_file_location" else 0
            arg = args[index] if index < len(args) else kwargs.get("location")
            if not isinstance(arg, str):
                g.dynamic(method)
            elif method in {"import_module", "run_module", "__import__"} or (
                method == "load_module" and "/" not in arg and not arg.endswith(".py")
            ):
                if arg.startswith("."):
                    package = args[1] if len(args) > 1 else kwargs.get("package")
                    if not package:
                        g.dynamic("relative import")
                        return
                    arg = package + arg
                module(g, arg, roots, run=method == "run_module", inherited=inherited)
            else:
                g.resolve([path(root, arg) for root in roots], python_roots=inherited)

    for call in calls:
        targets = {t for t in resolve(call.func)
                   if t.startswith("subprocess.") or t in SHELL or t.split(".")[-1] in LOAD}
        if not targets:
            continue
        owner = owners.get(call)
        sites = [site for site in calls if isinstance(owner, FUNCTIONS) and symbol(site.func) == owner.name]
        for site in sites or [None]:
            if site is None:
                scope = local_scope(call)
            else:
                caller = local_scope(site)
                params = [a.arg for a in (*owner.args.posonlyargs, *owner.args.args)]
                defaults = owner.args.defaults
                definition = local_scope(owner)
                arguments = dict(zip(params[len(params)-len(defaults):], (value(d, definition) for d in defaults)))
                arguments.update({arg.arg: value(d, definition) for arg, d in
                                  zip(owner.args.kwonlyargs, owner.args.kw_defaults)})
                positional = [value(a, caller) for a in site.args]
                arguments.update(zip(params, positional))
                if owner.args.vararg:
                    arguments[owner.args.vararg.arg] = tuple(positional[len(params):])
                named = {arg.arg for arg in (*owner.args.args, *owner.args.kwonlyargs)}
                arguments.update({kw.arg: value(kw.value, caller) for kw in site.keywords if kw.arg in named})
                if any(isinstance(a, ast.Starred) for a in site.args) or any(
                    kw.arg is None for kw in site.keywords
                ):
                    arguments.clear()
                scope = bind(env.copy(), owner, call, arguments)
            for target in targets:
                evaluate(call, scope, target)
