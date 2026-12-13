"""Shared command-line semantics. None represents a non-literal argument."""
import re
from posixpath import basename, dirname, splitext

from .globs import path

INTERPRETER = re.compile(r"python(?:\d+(?:\.\d+)?)?|py|node|bash|sh|zsh|dash|pwsh|powershell")
VALUE_OPTIONS = {"-X", "-W", "-ExecutionPolicy", "-WindowStyle"}
NODE_PRELOAD = {"-r", "--require", "--import"}
POWERSHELL = {"pwsh", "powershell"}
ENCODED = {"-e", "-encodedcommand", "-ec"}
NODE_INLINE = {"-e", "--eval"}
INLINE_FLAGS = {"-c", "-Command", "-", *NODE_INLINE, *ENCODED}
WRAPPER_FLAGS = {
    "time": {"-p"}, "exec": set(), "command": {"-p", "-v", "-V"}, "builtin": set(),
    "nohup": set(), "env": {"-i", "--ignore-environment"}, "sudo": {"-n"},
    "timeout": {"--foreground", "--preserve-status", "--verbose"}, "xargs": {"-0", "-r"},
}
WRAPPER_VALUES = {
    "time": {"-f", "-o"}, "env": {"-u", "--unset"}, "sudo": {"-u"},
    "timeout": {"-k", "-s", "--kill-after", "--signal"},
    "xargs": {"-n", "-P", "-I", "-L", "-s", "-d", "--max-args", "--max-procs"},
}
COMMAND_PREFIXES = {"&", "call", "if", "then", "elif", "else", "do", "while", "until", "!", "{",
                    *WRAPPER_FLAGS}


def program_name(token):
    return basename(token.replace("\\", "/")).lower().removesuffix(".exe") if isinstance(token, str) else ""


def unwrap(args):
    """Consume stacked command prefixes before interpreting flags and scripts."""
    index = 0
    wrapped = lookup = False
    while index < len(args) and isinstance(args[index], str):
        token = args[index]
        word = program_name(token)
        if re.match(r"^[a-zA-Z_]\w*=", token) or token in COMMAND_PREFIXES and token not in WRAPPER_FLAGS:
            index += 1
            continue
        if word not in WRAPPER_FLAGS:
            break
        index += 1
        wrapped = True
        values = WRAPPER_VALUES.get(word, ())
        while index < len(args) and isinstance(args[index], str):
            option, attached, _ = args[index].partition("=")
            if option not in WRAPPER_FLAGS[word] and option not in values:
                break
            lookup |= option in {"-v", "-V"}
            index += 1
            if option in values and not attached:
                index += 1
        if index < len(args) and args[index] == "--":
            index += 1
        if word == "timeout":
            index += 1  # duration
    if wrapped and index < len(args) and isinstance(args[index], str):
        # Unrecognized wrapper options may precede an interpreter with its own options.
        for i in range(index, len(args)):
            if program_name(args[i]) in {"npm", "pnpm", "yarn"}:
                break
            if INTERPRETER.fullmatch(program_name(args[i])):
                index = i
                break
    return args[index:], wrapped and not lookup


def node_preload(g, name, argv, index, cwd, *, strict=True):
    """Resolve one preload and return the index after its operand."""
    from . import reachability_js as js

    _, attached, spec = argv[index].partition("=")
    index += 1
    if not attached:
        spec = argv[index] if index < len(argv) else None
        index += 1
    if not isinstance(spec, str) or not spec or not cwd:
        if strict:
            g.dynamic("node preload")
    else:
        roots = {cwd, dirname(name), "."}
        candidates = [p for root in roots for p in js.candidates_for(g, path(root, spec))]
        if spec.startswith((".", "/")) or any(p in g.blobs for p in candidates):
            g.resolve(candidates)
        else:
            js.dependency(g, name, spec, folder=cwd)
    return index


def command(g, name, argv, cwd=".", *, strict=True, stdin=None):
    from . import reachability_js as js, reachability_py as py

    argv, _ = unwrap(argv)
    if not argv:
        if strict:
            g.dynamic("command")
        return
    if strict and not isinstance(argv[0], str):
        g.dynamic("executable")
    program = program_name(argv[0])
    interpreter = INTERPRETER.fullmatch(program)
    roots = {cwd or ".", dirname(name), "."}
    if interpreter and not cwd and strict:
        g.dynamic("cwd")
    for index, arg in enumerate(argv):
        if not isinstance(arg, str):
            continue
        value = arg.partition("=")[2] if arg.startswith("-") and "=" in arg else arg
        if splitext(value)[1] in g.policy["caps"]:
            for root in roots:
                candidate = path(root, value)
                if candidate in g.blobs:
                    g.promote(candidate)
        if arg == "-m" and (not program or program.startswith("py") or not interpreter):
            module = argv[index + 1] if index + 1 < len(argv) else None
            if module:
                py.module(g, module, roots, run=True)
            elif strict and (not program or program.startswith("py")):
                g.dynamic("module")
    if program in {"npm", "pnpm", "yarn"} and len(argv) > 1:
        from .reachability_shell import package_command
        package_command(g, program, argv[1:], cwd)
    if not interpreter:
        return
    index = 1
    while index < len(argv):
        arg = argv[index]
        if arg == "-m" and program.startswith("py"):
            return
        if not isinstance(arg, str):
            if strict:
                g.dynamic("script")
            return
        if program in POWERSHELL and arg.lower() in ENCODED:
            g.dynamic("powershell encoded command")
            return
        inline = arg in NODE_INLINE if program == "node" else arg == "-c"
        if arg == "-" or inline or (program in POWERSHELL and arg.lower() in {"-c", "-command"}):
            body = stdin if arg == "-" else next(iter(argv[index + 1:]), None)
            if not isinstance(body, str):
                if strict:
                    g.dynamic("stdin or inline code")
            elif program.startswith("py"):
                py.scan(g, name, body, cwd)
            elif program.startswith("node"):
                js.javascript(g, name, body, cwd)
            else:
                from .reachability_shell import scan
                scan(g, name, body, cwd, inline_command=strict)
            return
        if program == "node" and arg.partition("=")[0] in NODE_PRELOAD:
            index = node_preload(g, name, argv, index, cwd, strict=strict)
            continue
        if arg.startswith("-"):
            index += 2 if arg in VALUE_OPTIONS else 1
            continue
        candidates = [path(root, arg) for root in roots]
        if any(p in g.blobs for p in candidates):
            g.resolve(candidates)
        elif strict:
            g.dynamic(f"missing script {arg}")
        return
    if strict:
        g.dynamic("interpreter stdin")
