"""Shared command-line semantics. None represents a non-literal argument."""
import re
from posixpath import basename, dirname, splitext

from .globs import path

INTERPRETER = re.compile(r"python(?:\d+(?:\.\d+)?)?|py|node|bash|sh|zsh|dash|pwsh|powershell")
VALUE_OPTIONS = {"-X", "-W"}
PS_VALUE_OPTIONS = {"-executionpolicy", "-ep", "-windowstyle", "-w", "-inputformat", "-outputformat",
                    "-configurationname", "-workingdirectory", "-wd", "-version"}
NODE_PRELOAD = {"-r", "--require", "--import", "--loader", "--experimental-loader"}
ENV_PRELOAD = {"NODE_OPTIONS", "PYTHONPATH", "PYTHONSTARTUP", "NODE_PATH", "BASH_ENV"}
GITHUB_ENV = re.compile(r"\bGITHUB_ENV\b", re.I)
ASSIGNMENT = re.compile(r"([a-zA-Z_]\w*)\+?=")
POWERSHELL = {"pwsh", "powershell"}
ENCODED = {"-e", "-encodedcommand", "-ec"}
NODE_INLINE = {"-e", "--eval", "-p", "-pe", "--print"}
# Only switches without operands may precede -c or -m in the same word.
PYTHON_ENTRY = re.compile(r"-[bBdEhiIOPqRsStuVvx]*[cm]")
INLINE_FLAGS = {"-c", "-Command", "-", *NODE_INLINE, *ENCODED}
CROSS_ENV = {"cross-env", "cross-env-shell"}
WRAPPER_FLAGS = {
    **dict.fromkeys(CROSS_ENV, frozenset()),
    "npx": {"--yes", "-y", "--no", "-q", "--quiet", "--no-install"},
    "time": {"-p"}, "exec": set(), "command": {"-p", "-v", "-V"}, "builtin": set(),
    "nohup": set(), "env": {"-i", "--ignore-environment"}, "sudo": {"-n"},
    "timeout": {"--foreground", "--preserve-status", "--verbose"}, "xargs": {"-0", "-r"},
}
WRAPPER_VALUES = {
    "exec": {"-a"},
    "time": {"-f", "-o", "--format", "--output"}, "env": {"-u", "--unset"}, "sudo": {"-u"},
    "timeout": {"-k", "-s", "--kill-after", "--signal"},
    "xargs": {"-n", "-P", "-I", "-L", "-s", "-d", "--max-args", "--max-procs"},
}
COMMAND_PREFIXES = {"&", "call", "if", "then", "elif", "else", "do", "while", "until", "!", "{",
                    *WRAPPER_FLAGS}


def program_name(token):
    name = basename(token.replace("\\", "/")).lower() if isinstance(token, str) else ""
    stem, ext = splitext(name)
    return stem if ext in {".exe", ".cmd", ".bat", ".ps1"} else name


def npx_command(g, args):
    """Expose cross-env's argv, or route an npx call string through the shell scanner."""
    index = 0
    while index < len(args):
        token = args[index]
        if not isinstance(token, str):
            if any(program_name(arg).partition("@")[0] in CROSS_ENV for arg in args[index+1:]):
                g.dynamic("environment preload")
            return None
        option, attached, value = token.partition("=")
        if token == "--":
            index += 1
            break
        if not token.startswith("-"):
            break
        index += 1
        if option in WRAPPER_FLAGS["npx"] or re.fullmatch("-[yq]+", token):
            continue
        if option in {"-p", "--package"}:
            if not attached:
                index += 1
            continue
        if option in {"-c", "--call"}:
            return ["sh", "-c", value] if attached else ["sh", "-c", *args[index:]]
        if any(isinstance(arg, str) and "cross-env" in arg.lower() for arg in args):
            g.dynamic("environment preload")
        return None
    if index < len(args):
        program = program_name(args[index]).partition("@")[0]
        if program in CROSS_ENV:
            return [program, *args[index+1:]]
    return None


def unwrap(g, args):
    """Stop at the executable. Lookups and opaque split strings have no argv to scan."""
    index = 0
    wrapped = False
    while index < len(args) and isinstance(args[index], str):
        token = args[index]
        word = program_name(token)
        if assignment := ASSIGNMENT.match(token):
            if assignment[1].upper() in ENV_PRELOAD:
                g.dynamic("environment preload")
            index += 1
            continue
        if token.lower() in COMMAND_PREFIXES and word not in WRAPPER_FLAGS:
            index += 1
            continue
        if word not in WRAPPER_FLAGS:
            break
        if word == "npx":
            nested = npx_command(g, args[index+1:])
            if nested is None:
                break
            args, index, wrapped = nested, 0, True
            continue
        index += 1
        wrapped = True
        values = WRAPPER_VALUES.get(word, ())
        while index < len(args) and isinstance(args[index], str):
            option, attached, _ = args[index].partition("=")
            if word == "command" and option in {"-v", "-V"}:
                return None, wrapped
            if word == "env" and (option.startswith("-S") or option == "--split-string"):
                g.dynamic("env split-string")
                return None, wrapped
            if option not in WRAPPER_FLAGS[word] and option not in values:
                if any(option.startswith(flag) for flag in values if not flag.startswith("--")):
                    index += 1
                    continue
                if option.startswith("-") and option != "--":
                    g.dynamic(f"{word} option")
                break
            index += 1
            if option in values and not attached:
                index += 1
        if index < len(args) and args[index] == "--":
            index += 1
        if word == "timeout":
            index += 1  # duration
    return args[index:], wrapped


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


def output_redirects(args):
    """Only output redirects may follow a standalone information flag."""
    tokens = iter(args)
    for token in tokens:
        if not isinstance(token, str) or not (op := re.match(r"(?:\d*|\*|&)>>?", token)):
            return False
        if op.end() == len(token) and not isinstance(next(tokens, None), str):
            return False
    return True


def command(g, name, argv, cwd=".", *, strict=True, stdin=None):
    from . import reachability_js as js, reachability_py as py

    argv, _ = unwrap(g, argv)
    if argv is None:
        return
    if not argv:
        if strict:
            g.dynamic("command")
        return
    if strict and not isinstance(argv[0], str):
        g.dynamic("executable")
    program = program_name(argv[0])
    interpreter = INTERPRETER.fullmatch(program)
    roots = {cwd or ".", dirname(name), "."}
    if interpreter and len(argv) >= 2 and output_redirects(argv[2:]):
        if program in {"bash", "sh", *POWERSHELL} and argv[1] in {"--version", "-v", "-V", "--help"}:
            return
        if program == "node" and argv[1] in {"-v", "--version", "-h", "--help"}:
            return
        if program.startswith("py") and argv[1] in {"-V", "-VV", "--version", "-h", "--help"}:
            return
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
        if arg == "-m" and not interpreter:
            module = argv[index + 1] if index + 1 < len(argv) else None
            if isinstance(module, str) and module:
                py.module(g, module, roots, run=True)
            elif strict and not program:
                g.dynamic("module")
    if program in {"npm", "pnpm", "yarn"} and len(argv) > 1:
        from .reachability_shell import package_command
        package_command(g, program, argv[1:], cwd)
    if not interpreter:
        return
    index = 1
    while index < len(argv):
        arg = argv[index]
        if not isinstance(arg, str):
            if strict:
                g.dynamic("script")
            return
        if program in POWERSHELL and arg.lower() in ENCODED:
            g.dynamic("powershell encoded command")
            return
        operand = argv[index + 1] if index + 1 < len(argv) else None
        if program.startswith("py") and (entry := PYTHON_ENTRY.match(arg)):
            operand = arg[entry.end():] or operand
            arg = "-" + entry.group()[-1]
            if arg == "-m":
                if isinstance(operand, str) and operand:
                    py.module(g, operand, roots, run=True)
                elif strict:
                    g.dynamic("module")
                return
        if program == "node" and arg.startswith(("--eval=", "--print=")):
            arg, _, operand = arg.partition("=")
        inline = arg in NODE_INLINE if program == "node" else arg == "-c"
        if arg == "-" or inline or (program in POWERSHELL and arg.lower() in {"-c", "-command"}):
            body = stdin if arg == "-" else operand
            if not isinstance(body, str):
                if strict:
                    g.dynamic("stdin or inline code")
            elif program.startswith("py"):
                py.scan(g, name, body, cwd)
            elif program.startswith("node"):
                js.javascript(g, name, body, cwd)
            else:
                from .reachability_shell import scan
                scan(g, name, body, cwd, inline_command=strict, powershell=program in POWERSHELL)
            return
        if program == "node" and arg.partition("=")[0] in NODE_PRELOAD:
            index = node_preload(g, name, argv, index, cwd, strict=strict)
            continue
        if arg.startswith("-"):
            takes_value = arg.lower() in PS_VALUE_OPTIONS if program in POWERSHELL else arg in VALUE_OPTIONS
            index += 2 if takes_value else 1
            continue
        candidates = [path(root, arg) for root in roots]
        if any(p in g.blobs for p in candidates):
            g.resolve(candidates)
        elif strict:
            g.dynamic(f"missing script {arg}")
        return
    if strict:
        g.dynamic("interpreter stdin")
