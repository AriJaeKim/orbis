"""Static Python import, path and wrapper analysis with no candidate execution."""
import ast
import shlex
from collections import defaultdict
from posixpath import dirname

from .commands import ASSIGNMENT, COMMAND_PREFIXES, INTERPRETER, command, program_name
from .globs import path
from .py_environment import check_environment
from .py_scope import FUNCTIONS, PROCESS, SCOPES, body_of, mutations, parameters, rebindings, stored_names

OS_MODULES = {"os", "posix", "nt"}
SHELL = {"subprocess.getoutput", "subprocess.getstatusoutput", "os.popen"} | {m + ".system" for m in OS_MODULES}
SUBPROCESS_VALUES = {"subprocess." + name for name in (
    "PIPE", "STDOUT", "DEVNULL", "CalledProcessError", "TimeoutExpired", "SubprocessError",
    "CompletedProcess", "STARTF_USESHOWWINDOW", "CREATE_NO_WINDOW", "CREATE_NEW_PROCESS_GROUP",
    "DETACHED_PROCESS", "STARTUPINFO", "ABOVE_NORMAL_PRIORITY_CLASS", "BELOW_NORMAL_PRIORITY_CLASS",
    "HIGH_PRIORITY_CLASS", "IDLE_PRIORITY_CLASS", "NORMAL_PRIORITY_CLASS", "REALTIME_PRIORITY_CLASS",
    "CREATE_NEW_CONSOLE", "CREATE_BREAKAWAY_FROM_JOB", "CREATE_DEFAULT_ERROR_MODE", "SW_HIDE",
    "list2cmdline", "STD_INPUT_HANDLE", "STD_OUTPUT_HANDLE", "STD_ERROR_HANDLE",
)}
EXECUTION = {"exec", "builtins.exec", "compile", "builtins.compile"}
LAUNCHERS = OS_MODULES | {"subprocess", "pty", "asyncio", "asyncio.subprocess"}
SENSITIVE_MODULES = LAUNCHERS | {"runpy", "importlib", "importlib.util", "importlib.machinery", "builtins"}
UNSUPPORTED = (
    *(m + suffix for m in OS_MODULES for suffix in (".exec", ".spawn", ".posix_spawn", ".startfile")),
    "asyncio.create_subprocess_", "asyncio.subprocess.create_subprocess_",
)
LOAD = {"spec_from_file_location", "run_path", "load_module", "import_module", "__import__", "run_module"}


def module(g, dotted, roots, run=False, relative=False, inherited=None):
    if not dotted:
        return
    parts = dotted.split(".")
    local = relative
    found = False
    for root in roots:
        folder = path(root, parts[0])
        local |= folder in g.directories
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
        if not run and leaf in g.directories:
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
    if isinstance(node, ast.Constant) and isinstance(node.value, (str, bytes, int)):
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
        if isinstance(node.op, ast.Add) and isinstance(left, (list, tuple, str, bytes)) and type(left) is type(right):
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


def optional_import(g, target, inherited):
    for p in (target + ".py", path(target, "__init__.py")):
        if p in g.blobs:
            g.promote(p, python_roots=inherited)


def scan(g, name, source, cwd=".", *, inherited=None):
    tree = ast.parse(source, filename=name)
    if inherited is None:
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
    references = []
    annotations = set()
    handles = defaultdict(list)
    for node in ast.walk(tree):
        annotation = node.returns if isinstance(node, FUNCTIONS) else getattr(node, "annotation", None)
        if annotation:
            annotations.update(ast.walk(annotation))
        if isinstance(node, ast.ImportFrom):
            for alias in node.names:
                if node.module in SENSITIVE_MODULES and alias.name == "*":
                    g.dynamic(f"{node.module} wildcard import")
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
    type_checks = {call.args[1] for call in calls if len(call.args) == 2 and resolve(call.func) <= {
        "isinstance", "issubclass", "builtins.isinstance", "builtins.issubclass",
    }}
    for node in ast.walk(tree):
        if isinstance(node, (ast.Name, ast.Attribute)) and isinstance(node.ctx, ast.Load):
            for target in resolve(node):
                if target == "subprocess.Popen" and node in type_checks:
                    continue
                if node in annotations and target.startswith("subprocess.") and node not in called:
                    continue
                if target.endswith(".__dict__") and target.removesuffix(".__dict__") in SENSITIVE_MODULES:
                    g.dynamic(f"{target} reference")
                elif target in SENSITIVE_MODULES and node not in receivers:
                    references.append((node, target))
                elif target in {"SourceFileLoader", "importlib.machinery.SourceFileLoader"}:
                    g.dynamic(target)
                elif target.rpartition(".")[-1] in LOAD and node not in called:
                    g.dynamic(f"{target} reference")
                elif target.startswith(UNSUPPORTED) or target == "pty.spawn":
                    g.dynamic(target)
                elif (node not in called and target not in SUBPROCESS_VALUES
                      and (target.startswith("subprocess.") or target in SHELL)):
                    g.dynamic("subprocess reference")
        owner = owners.get(node)
        ambiguous[owner].update(rebindings(node))
        if isinstance(node, ast.With):
            for item in node.items:
                if isinstance(item.optional_vars, ast.Name):
                    handles[owner, item.optional_vars.id].append((node, item.context_expr))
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
                    if isinstance(node, (ast.Assign, ast.AnnAssign)):
                        handles[owner, target.id].append((node, node.value))
                elif isinstance(target, (ast.Tuple, ast.List)):
                    ambiguous[owner].update(stored_names(target))

    shadowed = {n.id for n in ast.walk(tree) if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Store)}
    shadowed.update(n.arg for n in ast.walk(tree) if isinstance(n, ast.arg))
    shadowed.update(*declarations.values())
    if "getattr" not in shadowed:
        # Portable file opens probe optional os.O_* flags with a literal name.
        for call in calls:
            if (symbol(call.func) == "getattr" and len(call.args) > 1
                    and isinstance(call.args[1], ast.Constant)
                    and isinstance(call.args[1].value, str) and call.args[1].value.startswith("O_")
                    and resolve(call.args[0]) == {"os"}):
                receivers.add(call.args[0])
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

    check_environment(g, tree, owners, calls, resolve, lambda node: value(node, local_scope(node)), shadowed)

    for call in calls:
        for target in resolve(call.func):
            if not target.startswith("sys.path."):
                continue
            directory = value(call.args[-1], local_scope(call)) if call.args else None
            if target in {"sys.path.insert", "sys.path.append"} and isinstance(directory, str):
                inherited.add(directory)
            else:
                g.dynamic("sys.path")
    roots = sorted({".", dirname(name), cwd or "."} | inherited)
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for item in node.names:
                g.visit(module, item.name, roots, inherited=inherited)
        if isinstance(node, ast.ImportFrom):
            search = roots
            if node.level:
                search = {path(dirname(name), *([".."] * (node.level - 1)))}
            g.visit(module, node.module, search, relative=bool(node.level), inherited=inherited)
            for item in node.names:
                if item.name == "*":
                    continue
                leaf = (node.module or "").replace(".", "/")
                for root in search:
                    target = path(root, leaf, item.name)
                    g.visit(optional_import, target, inherited)

    def shell_command(script, directory):
        from .reachability_shell import scan as scan_shell

        if not isinstance(script, str) or not isinstance(directory, str):
            g.dynamic("subprocess shell")
        else:
            scan_shell(g, name, script, directory, inline_command=True)

    def read_paths(source, scope):
        reader = source.func.value
        if source.func.attr in {"read_text", "read_bytes"}:
            yield value(reader, scope)
        elif source.func.attr == "read":
            candidates = [reader]
            if isinstance(reader, ast.Name):
                for binding, expr in handles[owners.get(reader), reader.id]:
                    if position(binding) >= position(source):
                        continue
                    if isinstance(binding, ast.With) and source not in ast.walk(binding):
                        continue
                    candidates.append(expr)
            for expr in candidates:
                if (isinstance(expr, ast.Call) and expr.args
                        and resolve(expr.func) & {"open", "builtins.open"}):
                    yield value(expr.args[0], scope)
                elif isinstance(expr, ast.Call) and isinstance(expr.func, ast.Attribute) and expr.func.attr == "open":
                    yield value(expr.func.value, scope)

    def evaluate(call, scope, target):
        method = target.split(".")[-1]
        if target.startswith("subprocess.") and (
                len(call.args) > 1 or any(isinstance(arg, ast.Starred) for arg in call.args)):
            g.dynamic("subprocess positional arguments")
            return
        args = [value(a, scope) for a in call.args]
        kwargs = {kw.arg: value(kw.value, scope) for kw in call.keywords}
        if target.startswith("subprocess.") and None in kwargs:
            g.dynamic("subprocess keywords")
        if target in EXECUTION:
            source = call.args[0] if call.args else next((k.value for k in call.keywords if k.arg == "source"), None)
            if isinstance(source, ast.Call) and isinstance(source.func, ast.Attribute):
                for filename in read_paths(source, scope):
                    if isinstance(filename, str):
                        g.resolve([path(root, filename) for root in roots], python_roots=inherited)
        elif target in SHELL:
            shell_command(args[0] if args else kwargs.get("cmd"), cwd)
        elif target in PROCESS:
            override = next((kw.value for kw in call.keywords if kw.arg == "executable"), None)
            if override is not None and not (isinstance(override, ast.Constant)
                                             and (override.value is None or isinstance(override.value, str))):
                g.dynamic("subprocess executable")
                return
            argv = args[0] if args else kwargs.get("args")
            directory = kwargs.get("cwd", cwd)
            executable = kwargs.get("executable")
            shell = next((kw.value for kw in call.keywords if kw.arg == "shell"), None)
            use_shell = shell is not None and not (isinstance(shell, ast.Constant) and (
                shell.value is False or isinstance(argv, (list, tuple)) and not shell.value))
            program = program_name(argv[0]) if isinstance(argv, (list, tuple)) and argv else ""
            # Only opaque tools can tolerate unresolved operands. Still scan
            # their literal file arguments below for production dependencies.
            if (use_shell or executable is not None or not program or INTERPRETER.fullmatch(program)
                    or program in COMMAND_PREFIXES | {"cmd", "npm", "pnpm", "yarn"}
                    or ASSIGNMENT.match(argv[0])):
                operands = list(call.args)
                operands.extend(kw.value for kw in call.keywords if kw.arg in {"args", "cwd", "executable", "shell"})
                if any(isinstance(n, ast.Name) and n.id in scope and scope[n.id] is None
                       for arg in operands for n in ast.walk(arg)):
                    g.dynamic("subprocess argument")
            if use_shell:
                if executable is None:
                    shell_command(argv, directory)
                elif (not isinstance(shell, ast.Constant) or shell.value is not True
                      or not INTERPRETER.fullmatch(program_name(executable))):
                    g.dynamic("subprocess executable")
                else:
                    # POSIX shell=True supplies the command as a single -c operand.
                    g.visit(command, name, [executable, "-c", argv], directory)
                return
            if isinstance(argv, str):
                argv = shlex.split(argv)
            if executable is not None and isinstance(argv, (tuple, list)) and argv:
                argv = [executable, *argv[1:]]
            g.visit(command, name, argv if isinstance(argv, (list, tuple)) else [], directory)
        elif target.startswith("subprocess."):
            g.dynamic("subprocess call")
        elif method in LOAD:
            index = 1 if method == "spec_from_file_location" else 0
            key = "name" if method in {"__import__", "import_module"} else "location"
            arg = args[index] if index < len(args) else kwargs.get(key)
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
                if method in {"__import__", "import_module"} and arg in SENSITIVE_MODULES:
                    g.dynamic(f"{arg} import")
                g.visit(module, arg, roots, run=method == "run_module", inherited=inherited)
            else:
                g.resolve([path(root, arg) for root in roots], python_roots=inherited)

    for call in calls:
        targets = {t for t in resolve(call.func)
                   if (t.startswith("subprocess.") and t not in SUBPROCESS_VALUES)
                   or t in SHELL or t in EXECUTION or t.split(".")[-1] in LOAD}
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

    for node, target in references:
        if node in receivers:
            continue
        # A function-local import alias can share a name with a static path
        # outside that scope. Check it after the path loader's own validation.
        if isinstance(node, ast.Name) and isinstance(local_scope(node).get(node.id), str):
            continue
        g.dynamic(f"{target} reference")
