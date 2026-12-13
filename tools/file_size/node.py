"""Static Node child_process call sites, including ESM and destructured aliases."""
from posixpath import dirname

from .commands import ENV_PRELOAD, NODE_PRELOAD, WRAPPER_FLAGS, command, node_preload, program_name
from .globs import path
from .js_tokens import FunctionDeclaration, LineStart, PAIRS, collection, group, literal, properties

METHODS = {"spawn", "spawnSync", "execFile", "execFileSync", "fork", "exec", "execSync"}

CHILD_PROCESS = {"child_process", "node:child_process"}
EXEC_PATH = ["process", ".", "execPath"]
SHELL_METHODS = {"spawn", "spawnSync", "execFile", "execFileSync"}


def grouping(ts, start):
    if not start or ts[start-1] != "(":
        return False
    if start == 1:
        return True
    previous = ts[start-2]
    identifier = previous.replace("$", "_").isidentifier()
    return previous not in {")", "]"} and (not identifier or previous in {"return", "await", "void"})


def call_start(ts, start, end):
    """Unwrap grouping parentheses, never a call that consumes the reference."""
    while grouping(ts, start) and ts[end+1:end+2] == [")"]:
        start -= 1
        end += 1
    if ts[end+1:end+2] == ["("]:
        return end + 1
    return None


def declarations(ts):
    """Yield binding positions, ignoring commas nested inside initializers."""
    declaring = [False]
    for i, word in enumerate(ts):
        if word in PAIRS:
            declaring.append(False)
        elif word in PAIRS.values() and len(declaring) > 1:
            declaring.pop()
        elif word == ";":
            declaring[-1] = False
        elif word in {"const", "let", "var"}:
            declaring[-1] = True
            yield i
        elif word == "import" or (word == "," and declaring[-1]):
            yield i


def initializer_end(ts, end):
    if end == len(ts) or ts[end] in {";", ","}:
        return True
    # A newline before a continuation such as +, . or [ does not end the RHS.
    following = ts[end]
    return (isinstance(following, (LineStart, FunctionDeclaration))
            and following.replace("$", "_").isidentifier()
            and following not in {"in", "instanceof", "as", "satisfies"})


def assignment_at(ts, end):
    if ts[end:end+2] in (["<", "="], [">", "="]):
        return False
    while end < len(ts) and ts[end] in "+-*/%&|^<>?":
        end += 1
    return ts[end:end+1] == ["="] and ts[end+1:end+2] != ["="]


def writes(ts):
    """Collect possible binding sites, including updates and destructuring."""
    sites = {}
    stack = []
    for i, word in enumerate(ts):
        if word in PAIRS:
            stack.append(i)
        start = stack.pop() if stack and word in PAIRS.values() else i
        previous = ts[start-1] if start else None
        assignment = assignment_at(ts, i + 1)
        binding = previous in {"++", "--", "let", "const", "var", "function", "class", "catch"}
        parameters = word == ")" and ts[i+1:i+2] == ["{"]
        if assignment or binding or parameters or ts[i+1:i+2] in (["++"], ["--"], ["of"], ["in"]):
            for pos in range(start, i + 1):
                sites.setdefault(ts[pos], set()).add(pos)
    return sites


def bindings(g, ts, imports, sites):
    modules, methods = set(), {}
    bound = set()
    executables = {}
    receivers = {}
    for i, word in enumerate(ts):
        if word == "require" and ts[i+1:i+2] == ["("] and literal(ts[i+2:i+3]) in CHILD_PROCESS:
            args, end = group(ts, i + 1)
            if len(args) == 1 and literal(args[0]) in CHILD_PROCESS:
                receivers[end] = i
                imports.discard(i + 2)
    for i in declarations(ts):
        word = ts[i]
        if i + 1 == len(ts):
            continue
        start = i + 1
        default = None
        if word == "import" and ts[start+1:start+2] == [","]:
            default = ts[start]
            start += 2
        names = []
        if ts[start] == "{":
            names, end = group(ts, start)
        elif ts[start:start+2] == ["*", "as"]:
            end = start + 2
        else:
            end = start
        rhs = end + 2
        if word == "import":
            if ts[end+1:rhs] != ["from"] or literal(ts[rhs:rhs+1]) not in CHILD_PROCESS:
                continue
            imports.discard(rhs)
            if default:
                modules.add(default)
                bound.add(i + 1)
        else:
            if ts[end+1:rhs] != ["="] or rhs >= len(ts):
                continue
            wrappers = []
            while ts[rhs] == "(":
                args, close = group(ts, rhs)
                if len(args) != 1 or ts[close+1:close+3] == ["=", ">"]:
                    break
                wrappers.append(close)
                rhs += 1
            if start == end and not wrappers and sites.get(ts[start]) == {start}:
                expr = ts[rhs:rhs+len(EXEC_PATH)]
                if expr != EXEC_PATH:
                    expr = expr[:1]
                executable = "node" if expr == EXEC_PATH else literal(expr)
                if executable and initializer_end(ts, rhs + len(expr)):
                    executables[ts[start]] = executable
            if ts[rhs:rhs+2] == ["require", "("]:
                _, rhs = group(ts, rhs + 1)
            reference = rhs
            if ts[rhs] in methods:
                method = methods[ts[rhs]]
            elif rhs in receivers or ts[rhs] in modules:
                while wrappers and wrappers[-1] == rhs + 1:
                    rhs = wrappers.pop()
                method = None
                if ts[rhs+1:rhs+3] == [".", "default"]:
                    rhs += 2
                if ts[rhs+1:rhs+2] == ["."]:
                    rhs += 2
                    method = ts[rhs]
            else:
                continue
            if method is not None:
                last = rhs
                while wrappers and wrappers[-1] == last + 1:
                    last = wrappers.pop()
                # Only a complete alias initializer consumes the reference.
                # A call result, .bind(), or compound expression does not.
                if (start == end and method in METHODS and not wrappers
                        and (initializer_end(ts, last + 1) or ts[last+1] == "}")):
                    methods[ts[start]] = method
                    bound.update((start, rhs))
                continue
            if wrappers or not (initializer_end(ts, rhs + 1) or ts[rhs+1] == "}"):
                continue
            bound.update((reference, rhs))
        if ts[start] != "{":
            modules.add(ts[end])
            bound.add(end)
        field_start = start + 1
        for field in names:
            separator = "as" if word == "import" else ":"
            if not (len(field) == 1 or len(field) == 3 and field[1] == separator
                    and field[-1].replace("$", "_").isidentifier()):
                g.dynamic("child_process destructuring")
                break
            key = literal(field[:1]) or field[0]
            if key in METHODS:
                methods[field[-1]] = key
            elif key == "default":
                modules.add(field[-1])
            bound.update((field_start, field_start + len(field) - 1))
            field_start += len(field) + 1
    # Track the full receiver span so only matching, adjacent parentheses
    # extend it. This also covers direct calls without a declaration.
    for end, word in enumerate(ts):
        if word in modules:
            receivers[end] = end
        elif word == ")" and end - 1 in receivers:
            start = receivers[end - 1]
            if grouping(ts, start):
                receivers[end] = start - 1
                bound.add(end - 1)
        elif word == "default" and end - 2 in receivers and ts[end-1] == ".":
            receivers[end] = receivers[end - 2]
            bound.add(end - 2)
    return methods, receivers, executables, bound


def callback(expr, declared):
    """Accept a function expression or an unmodified function declaration."""
    if len(expr) == 1 and expr[0] in declared:
        return True
    if expr[:1] == ["async"]:
        expr = expr[1:]
    if expr[:1] == ["function"]:
        params = 1 if expr[1:2] == ["("] else 2
        if expr[params:params+1] != ["("]:
            return False
        body = group(expr, params)[1] + 1
        return expr[body:body+1] == ["{"] and group(expr, body)[1] == len(expr) - 1
    if expr[:1] == ["("]:
        arrow = group(expr, 0)[1] + 1
    elif expr and expr[0].replace("$", "_").isidentifier():
        arrow = 1
    else:
        return False
    return expr[arrow:arrow+2] == ["=", ">"]


def process_options(g, name, opts, cwd, *, inherits_env, fork):
    if "env" in opts:
        env = opts["env"]
        if env[:1] != ["{"] or group(env, 0)[1] != len(env) - 1:
            g.dynamic("child_process environment preload")
        else:
            for field in collection(env):
                if inherits_env and "execArgv" not in opts and field == ["...", "process", ".", "env"]:
                    continue
                if field[1:2] != [":"] or (literal(field[:1]) or field[0]).upper() in ENV_PRELOAD:
                    g.dynamic("child_process environment preload")
    if "execArgv" not in opts:
        return []
    expr = opts["execArgv"]
    if expr[:1] != ["["] or group(expr, 0)[1] != len(expr) - 1:
        g.dynamic("child_process execArgv")
        return []
    argv = list(map(literal, collection(expr)))
    if None in argv:
        g.dynamic("child_process execArgv")
        return []
    if fork:
        return argv
    # Preserve conservative preload checks on other child_process methods.
    index = 0
    while index < len(argv):
        if argv[index].partition("=")[0] in NODE_PRELOAD:
            index = node_preload(g, name, argv, index, cwd)
        else:
            index += 1
    return []


ENV_MUTATORS = {("Object", "assign"), ("Object", "defineProperty"), ("Reflect", "set")}


def environment_end(ts, start, aliases):
    """Return the first token after an environment reference."""
    if start >= len(ts) or (start and ts[start-1] == "."):
        return None
    if ts[start] in aliases:
        return start + 1
    if ts[start] == "process":
        if ts[start+1:start+3] == [".", "env"]:
            return start + 3
        if (ts[start+1:start+2] == ["["] and literal(ts[start+2:start+3]) == "env"
                and ts[start+3:start+4] == ["]"]):
            return start + 4
    return None


def environment_bindings(ts):
    """Follow aliases across declarations and collect destructuring write positions."""
    aliases, targets = set(), set()
    links = {}
    stack = []
    for i, word in enumerate(ts):
        if word in PAIRS:
            stack.append(i)
        elif stack and word in PAIRS.values():
            start = stack.pop()
            pattern = not start or ts[start-1] in {";", "(", "{", "}", "=", ",", "let", "const", "var"}
            if pattern and word in {"}", "]"} and assignment_at(ts, i + 1):
                targets.update(pos for pos in range(start + 1, i) if ts[pos-1] in {"[", ",", ":", "..."})
            if word == "}" and ts[i+1:i+3] == ["=", "process"] and ts[i+3:i+4] not in (["."], ["["]):
                for field in group(ts, start)[0]:
                    if field and (literal(field[:1]) or field[0]) == "env":
                        aliases.add(field[2] if len(field) > 2 and field[1] == ":" else field[0])
        elif (word.replace("$", "_").isidentifier() and ts[i+1:i+2] == ["="]
              and i + 2 < len(ts) and (not i or ts[i-1] != ".")):
            end = environment_end(ts, i + 2, ())
            if end and ts[end:end+1] not in (["."], ["["]):
                aliases.add(word)
            elif initializer_end(ts, i + 3):
                links.setdefault(ts[i+2], set()).add(word)
    pending = list(aliases)
    while pending:
        new = links.get(pending.pop(), set()) - aliases
        aliases.update(new)
        pending.extend(new)
    return aliases, targets


def inherited_environment(g, ts):
    # A module may change the environment inherited by a different module's child.
    if "process" not in ts:
        return
    aliases, targets = environment_bindings(ts)
    for i, word in enumerate(ts):
        if (i + 3 < len(ts) and ts[i+1] == "." and ts[i+3] == "("
                and (word, ts[i+2]) in ENV_MUTATORS):
            args, _ = group(ts, i + 3)
            if not args or environment_end(args[0], 0, aliases) != len(args[0]):
                continue
            if ts[i+2] != "assign":
                key = literal(args[1]) if len(args) > 1 else None
                if key is None or key.upper() in ENV_PRELOAD:
                    g.dynamic("environment preload")
                continue
            for source in args[1:]:
                if source[:1] != ["{"] or group(source, 0)[1] != len(source) - 1:
                    g.dynamic("environment preload")
                    continue
                for field in collection(source):
                    key = literal(field[:1]) or field[0]
                    if key.upper() in ENV_PRELOAD or (len(field) > 1 and field[1] != ":"):
                        g.dynamic("environment preload")
        elif access := environment_end(ts, i, aliases):
            if ts[access:access+1] == ["."] and access + 1 < len(ts):
                key, end = ts[access+1], access + 1
            elif ts[access:access+1] == ["["]:
                _, end = group(ts, access)
                key = literal(ts[access+1:end])
            else:
                continue
            update = (i and ts[i-1] in {"++", "--"}) or ts[end+1:end+2] in (["++"], ["--"])
            if (key is None or key.upper() in ENV_PRELOAD) and (update or i in targets or assignment_at(ts, end + 1)):
                g.dynamic("environment preload")


def processes(g, name, ts):
    from .reachability_shell import scan
    from .reachability_js import static_path

    inherited_environment(g, ts)
    imports = {i for i, t in enumerate(ts) if literal([t]) in CHILD_PROCESS}
    if not imports:
        return
    sites = writes(ts)
    methods, receivers, executables, bound = bindings(g, ts, imports, sites)
    declared = {ts[i+1] for i, word in enumerate(ts) if isinstance(word, FunctionDeclaration)
                and ts[i+2:i+3] == ["("] and sites.get(ts[i+1]) == {i + 1}}
    if imports:
        g.dynamic("child_process import")
    for i, word in enumerate(ts):
        if i in bound:
            continue
        if i in receivers:
            if ts[i+1:i+2] != ["."] or i + 2 >= len(ts) or ts[i+2] not in METHODS:
                g.dynamic("child_process reference")
            continue
        if i and ts[i-1] == ".":
            receiver = i - 2
            if word not in METHODS or receiver not in receivers:
                continue
            method = word
            start = receivers[receiver]
        elif word in methods:
            method = methods[word]
            start = i
        else:
            continue
        opening = call_start(ts, start, i)
        if opening is None:
            g.dynamic("child_process reference")
            continue
        args, _ = group(ts, opening)
        if not args:
            g.dynamic("child_process call")
            continue
        cwd = dirname(name) or "."
        shell = method in {"exec", "execSync"}
        if method in {"execFile", "exec"} and len(args) > 1 and callback(args[-1], declared):
            args.pop()
        if (len(args) >= 3 and args[2][0] != "{"
                or len(args) == 2 and args[1][0] not in {"[", "{"}):
            g.dynamic("child_process options")
            continue
        opts = {}
        exec_argv = []
        for arg in args[1:]:
            if arg[0] == "{":
                if group(arg, 0)[1] != len(arg) - 1:
                    g.dynamic("child_process options")
                    continue
                fields = properties(arg, explicit=True)
                if fields is None:
                    g.dynamic("child_process options")
                    continue
                opts = fields
                if method in SHELL_METHODS and opts.get("shell", ["false"]) != ["false"]:
                    shell = True
                if "cwd" in opts:
                    value = static_path(opts["cwd"])
                    cwd = None
                    if value:
                        local = path(dirname(name), value)
                        cwd = local if any(p.startswith(local + "/") for p in g.blobs) else value
                # An ordinary native command may forward the parent environment
                # unchanged alongside explicit overrides (e.g. Cargo's Rust flags).
                program = program_name(literal(args[0]))
                inherits_env = (method in SHELL_METHODS and not shell and program
                                and program != "node" and program not in WRAPPER_FLAGS)
                exec_argv = process_options(g, name, opts, cwd, inherits_env=inherits_env, fork=method == "fork")
        if shell:
            source = literal(args[0])
            # Node concatenates the argument vector into the shell command.
            if method in SHELL_METHODS and len(args) > 1 and args[1][0] == "[":
                words = [source, *map(literal, collection(args[1]))]
                source = " ".join(words) if None not in words else None
            elif method in SHELL_METHODS and len(args) > 1 and args[1][0] != "{":
                source = None
            if source is None or cwd is None:
                g.dynamic("exec")
            else:
                scan(g, name, source, cwd, inline_command=True)
            continue
        program = "node" if args[0] == EXEC_PATH else literal(args[0])
        if len(args[0]) == 1 and not program:
            program = executables.get(args[0][0])
        argv = [program]
        if method == "fork":
            path_expr = opts.get("execPath", EXEC_PATH)
            exec_path = "node" if path_expr == EXEC_PATH else literal(path_expr)
            if not exec_path:
                g.dynamic("child_process execPath")
                continue
            argv = [exec_path, *exec_argv, program]
        if len(args) > 1 and args[1][0] == "[":
            argv.extend(map(literal, collection(args[1])))
        elif len(args) > 1 and args[1][0] != "{":
            argv.append(None)
        command(g, name, argv, cwd)
