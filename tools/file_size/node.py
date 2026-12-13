"""Static Node child_process call sites, including ESM and destructured aliases."""
from posixpath import dirname

from .commands import command
from .globs import path
from .js_tokens import PAIRS, collection, group, literal, properties

METHODS = {"spawn", "spawnSync", "execFile", "execFileSync", "fork", "exec", "execSync"}

CHILD_PROCESS = {"child_process", "node:child_process"}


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


def bindings(ts):
    modules, methods = set(), {}
    executables = {}
    receivers = {}
    for i, word in enumerate(ts):
        if word == "require" and ts[i+1:i+2] == ["("] and literal(ts[i+2:i+3]) in CHILD_PROCESS:
            _, end = group(ts, i + 1)
            receivers[end] = i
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
            if default:
                modules.add(default)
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
            if start == end:
                expr = ts[rhs:rhs+3]
                executable = "node" if expr == ["process", ".", "execPath"] else literal(expr[:1])
                if executable:
                    executables[ts[start]] = executable
            if start == end and ts[rhs] in methods and ts[rhs+1:rhs+2] not in (["("], ["."]):
                methods[ts[start]] = methods[ts[rhs]]
                continue
            if ts[rhs:rhs+2] == ["require", "("]:
                _, rhs = group(ts, rhs + 1)
            if rhs not in receivers and ts[rhs] not in modules:
                continue
            while wrappers and wrappers[-1] == rhs + 1:
                rhs = wrappers.pop()
            if ts[rhs+1:rhs+2] == ["."]:
                method = ts[rhs+2]
                if method in METHODS:
                    methods[ts[end]] = method
                continue
        if not names:
            modules.add(ts[end])
        for field in names:
            if field[0] in METHODS:
                methods[field[-1]] = field[0]
    # Track the full receiver span so only matching, adjacent parentheses
    # extend it. This also covers direct calls without a declaration.
    for end, word in enumerate(ts):
        if word in modules:
            receivers[end] = end
        elif word == ")" and end - 1 in receivers:
            start = receivers[end - 1]
            if start and ts[start-1] == "(":
                receivers[end] = start - 1
    return methods, receivers, executables


def processes(g, name, ts):
    from .reachability_shell import scan
    from .reachability_js import static_path

    if not any(literal([t]) in CHILD_PROCESS for t in ts):
        return
    methods, receivers, executables = bindings(ts)
    for i, word in enumerate(ts):
        if i in receivers and (ts[i+1:i+2] == ["["] or ts[i+1:i+3] == ["?", "."]):
            g.dynamic("child_process access")
            continue
        if i and ts[i-1] == ".":
            receiver = i - 2
            if word not in METHODS or receiver not in receivers:
                continue
            method = word
        elif word in methods:
            method = methods[word]
        else:
            continue
        if ts[i+1:i+4] == ["?", ".", "("]:
            g.dynamic("child_process call")
        if ts[i+1:i+2] != ["("]:
            continue
        args, _ = group(ts, i + 1)
        cwd = dirname(name) or "."
        for arg in args[1:]:
            if arg[0] == "{":
                opts = properties(arg)
                if "cwd" in opts:
                    value = static_path(opts["cwd"])
                    cwd = None
                    if value:
                        local = path(dirname(name), value)
                        cwd = local if any(p.startswith(local + "/") for p in g.blobs) else value
        if method in {"exec", "execSync"}:
            source = literal(args[0])
            if source is None or cwd is None:
                g.dynamic("exec")
            else:
                scan(g, name, source, cwd)
            continue
        program = "node" if args[0] == ["process", ".", "execPath"] else literal(args[0])
        if len(args[0]) == 1 and not program:
            program = executables.get(args[0][0])
        argv = [program]
        if method == "fork":
            argv.insert(0, "node")
        if len(args) > 1 and args[1][0] == "[":
            argv.extend(map(literal, collection(args[1])))
        elif len(args) > 1 and args[1][0] != "{":
            argv.append(None)
        command(g, name, argv, cwd)
