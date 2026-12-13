"""Shared command-line semantics. None represents a non-literal argument."""
import re
from posixpath import basename, dirname, splitext

from .globs import path

INTERPRETER = re.compile(r"(python(?:\d+(?:\.\d+)?)?|py|node|bash|sh|pwsh|powershell)(?:\.exe)?$")
VALUE_OPTIONS = {"-X", "-W", "-ExecutionPolicy", "-WindowStyle", "--require", "-r"}


def command(g, name, argv, cwd=".", *, strict=True, stdin=None):
    from . import reachability_js as js, reachability_py as py

    if not argv:
        if strict:
            g.dynamic("command")
        return
    executable = argv[0] if isinstance(argv[0], str) else ""
    program = basename(executable.lower().replace("\\", "/"))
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
    if not interpreter:
        return
    index = 1
    while index < len(argv):
        arg = argv[index]
        if arg == "-m":
            return
        if arg in {"-c", "-e", "--eval", "-Command", "-"}:
            body = stdin if arg == "-" else next(iter(argv[index + 1:]), None)
            if body is None:
                if strict:
                    g.dynamic("stdin or inline code")
            elif program.startswith("py"):
                py.scan(g, name, body, cwd)
            elif program.startswith("node"):
                js.javascript(g, name, body, cwd)
            else:
                from .reachability_shell import scan
                scan(g, name, body, cwd)
            return
        if not isinstance(arg, str):
            if strict:
                g.dynamic("script")
            return
        if arg.startswith("-"):
            index += 2 if arg in VALUE_OPTIONS else 1
            continue
        candidates = [path(root, arg) for root in roots]
        if any(p in g.blobs for p in candidates):
            g.resolve(candidates)
        elif strict:
            g.dynamic(f"missing script {arg}")
        return
    if strict and program.startswith(("py", "node")):
        g.dynamic("interpreter stdin")
