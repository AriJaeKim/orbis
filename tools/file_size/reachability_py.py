"""Static Python import, path and wrapper analysis with no candidate execution."""
import ast
import shlex
from posixpath import dirname

from .commands import command
from .globs import path

PROCESS = {"run", "check_call", "check_output", "call", "Popen"}
LOAD = {"spec_from_file_location", "run_path", "load_module", "import_module", "__import__", "run_module"}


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
        return items
    if isinstance(node, ast.JoinedStr):
        parts = [value(x.value if isinstance(x, ast.FormattedValue) else x, env) for x in node.values]
        if all(isinstance(part, str) for part in parts):
            return "".join(parts)
    if isinstance(node, ast.BinOp):
        left, right = value(node.left, env), value(node.right, env)
        if isinstance(left, str) and isinstance(right, str) and isinstance(node.op, ast.Div):
            return path(left, right)
        if isinstance(node.op, ast.Add) and isinstance(left, (list, str)) and type(left) is type(right):
            return left + right
    if isinstance(node, ast.Call):
        func = symbol(node.func).split(".")[-1]
        args = [value(n, env) for n in node.args]
        if func in {"resolve", "absolute"} and isinstance(node.func, ast.Attribute):
            return value(node.func.value, env)
        if args and func in {"str", "list", "abspath", "realpath", "normpath"}:
            return args[0]
        if args and all(isinstance(x, str) for x in args):
            if func in {"Path", "join"}:
                return path(*args)
            if func == "dirname":
                return dirname(args[0]) or "."
    return None


def scan(g, name, source, cwd="."):
    tree = ast.parse(source, filename=name)
    inherited = g.python_roots.get(name, set()).copy()
    aliases = {}
    # Imports in another scope cannot cancel a possible path mutation.
    path_names = {"sys.path"}

    def resolve(node):
        first, dot, rest = symbol(node).partition(".")
        return aliases.get(first, first) + dot + rest

    env = {"__file__": name}
    calls = []
    owners = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.ImportFrom):
            for alias in node.names:
                binding = alias.asname or alias.name
                aliases[binding] = (node.module or "") + "." + alias.name
                if aliases[binding] == "sys.path":
                    path_names.add(binding)
        if isinstance(node, ast.Import):
            for alias in node.names:
                if alias.asname:
                    aliases[alias.asname] = alias.name
                    if alias.name == "sys":
                        path_names.add(alias.asname + ".path")
                    elif alias.name == "sys.path":
                        path_names.add(alias.asname)
    # ast.walk is breadth-first. Nested imports can follow their uses in the walk.
    for node in ast.walk(tree):
        if isinstance(node, ast.FunctionDef):
            for sub in ast.walk(node):
                owners[sub] = node
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name):
                    env[target.id] = value(node.value, env)
                if symbol(target) in path_names or (
                    isinstance(target, ast.Subscript) and symbol(target.value) in path_names
                ):
                    g.dynamic("sys.path")
        if isinstance(node, ast.Call):
            calls.append(node)
        if isinstance(node, ast.AugAssign) and symbol(node.target) in path_names:
            g.dynamic("sys.path")
    for call in calls:
        target = resolve(call.func)
        owner, _, method = symbol(call.func).rpartition(".")
        if owner in path_names:
            target = "sys.path." + method
        if target.startswith("sys.path."):
            directory = value(call.args[-1], env) if call.args else None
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

    def evaluate(call, scope):
        target = resolve(call.func)
        method = target.split(".")[-1]
        args = [value(a, scope) for a in call.args]
        kwargs = {kw.arg: value(kw.value, scope) for kw in call.keywords}
        if target.startswith("subprocess.") and method in PROCESS:
            argv = args[0] if args else kwargs.get("args")
            if isinstance(argv, str):
                argv = shlex.split(argv)
            command(g, name, argv if isinstance(argv, list) else [], kwargs.get("cwd", cwd))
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
        target = resolve(call.func)
        if not (target.startswith("subprocess.") or target.split(".")[-1] in LOAD):
            continue
        owner = owners.get(call)
        sites = [site for site in calls if owner and symbol(site.func) == owner.name]
        if not sites:
            evaluate(call, env)
        for site in sites:
            scope = env.copy()
            params = [a.arg for a in owner.args.args]
            defaults = owner.args.defaults
            scope.update(zip(params[len(params)-len(defaults):], (value(d, env) for d in defaults)))
            scope.update(zip(params, (value(a, env) for a in site.args)))
            scope.update({kw.arg: value(kw.value, env) for kw in site.keywords})
            for node in ast.walk(owner):
                if isinstance(node, ast.Assign) and node.lineno < call.lineno:
                    for binding in node.targets:
                        if isinstance(binding, ast.Name):
                            scope[binding.id] = value(node.value, scope)
            evaluate(call, scope)
