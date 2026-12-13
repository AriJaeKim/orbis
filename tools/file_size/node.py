"""Static Node child_process call sites, including ESM and destructured aliases."""
from posixpath import dirname

from .commands import command
from .globs import path
from .js_tokens import collection, group, literal, properties

METHODS = {"spawn", "spawnSync", "execFile", "execFileSync", "fork", "exec", "execSync"}


def processes(g, name, ts):
    from .reachability_shell import scan
    from .reachability_js import static_path

    if not any(literal([t]) in {"child_process", "node:child_process"} for t in ts):
        return
    bindings = {k: k for k in METHODS}
    executables = {}
    for i, word in enumerate(ts):
        if word in {"const", "let", "var"} and ts[i+2:i+3] == ["="]:
            expr = ts[i+3:i+6]
            executable = "node" if expr == ["process", ".", "execPath"] else literal(expr[:1])
            if executable:
                executables[ts[i+1]] = executable
    for i, word in enumerate(ts):
        if word in METHODS and ts[i+1:i+2] in ([":"], ["as"]):
            bindings[ts[i+2]] = word
    for i, word in enumerate(ts):
        if word not in bindings or ts[i+1:i+2] != ["("]:
            continue
        method = bindings[word]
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
