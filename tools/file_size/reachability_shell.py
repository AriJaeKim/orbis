"""Walk static shell, batch, PowerShell and workflow build commands."""
import json
import re
import shlex
from posixpath import dirname

from .commands import command
from .constants import require
from .globs import path
from .yaml_subset import loads

NPM_FLAGS = {"--silent", "-s", "--quiet", "-q", "--no-audit", "--no-fund", "--ignore-scripts"}
INSTALL = (
    "preinstall", "install", "postinstall", "prepublish", "prepublishOnly",
    "preprepare", "prepare", "postprepare",
)
HEREDOC = re.compile(
    r"""<<-?[ \t]*(?:(?P<quote>['"])|(?P<escaped>\\))?(?P<tag>\w+)(?(quote)(?P=quote))"""
    r"[ \t]*\n(?P<body>.*?)^[ \t]*(?P=tag)[ \t]*$", re.M | re.S,
)
INLINE = re.compile(
    r"""(?<!\S)(?P<flag>-(?:c|e|-eval|Command))\s*(?:'([^']*)'|"((?:\\.|[^"\\])*)")""", re.S
)
SHELL_PART = re.compile(r"""'[^']*'|"(?:\\.|[^"\\$`]|\$(?!\())*"|(?P<sep>&&|\|\||[;|()`])""")
WORKSPACE = re.compile(r"\$\{\{\s*github\.workspace\s*\}\}|\$\{?GITHUB_WORKSPACE\}?", re.I)


def npm(g, cwd, script, required=True):
    manifest = path(cwd, "package.json")
    require(manifest in g.blobs, f"{manifest}: missing npm manifest")
    scripts = json.loads(g.blobs[manifest].decode("utf-8-sig")).get("scripts", {})
    require(not required or script in scripts, f"{manifest}: unknown npm script {script}")
    for label in ("pre" + script, script, "post" + script):
        if label in scripts and (manifest, label) not in g.scripts:
            g.scripts.add((manifest, label))
            scan(g, manifest, scripts[label], cwd)


def package_command(g, prog, args, cwd):
    index = 0
    while index < len(args) and isinstance(args[index], str) and args[index].startswith("-"):
        option = args[index]
        index += 1
        flag, attached, prefix = option.partition("=")
        if option in NPM_FLAGS or (flag == "--loglevel" and attached and prefix):
            continue
        if flag != "--prefix" and option != "-C":
            g.dynamic("npm command")
            return
        if not attached:
            require(index < len(args), "missing npm prefix")
            prefix = args[index]
            index += 1
        cwd = path(cwd, prefix) if cwd and isinstance(prefix, str) else None
    args = args[index:]
    if not args or not isinstance(args[0], str):
        g.dynamic("npm command")
        return
    if not cwd:
        g.dynamic("npm cwd")
    elif args[0] in {"ci", "install"}:
        for label in INSTALL:
            npm(g, cwd, label, required=False)
    elif args[0] in {"run", "run-script"}:
        require(len(args) > 1 and isinstance(args[1], str), "missing npm script")
        npm(g, cwd, args[1])
    elif prog in {"pnpm", "yarn"}:
        npm(g, cwd, args[0])
    else:
        g.dynamic("npm command")


def workflow(g, name, text):
    document = loads(text)

    def directory(obj, fallback):
        return obj.get("defaults", {}).get("run", {}).get("working-directory", fallback)

    for job in document["jobs"].values():
        default = directory(job, directory(document, "."))
        for step in job.get("steps", []):
            if "run" in step:
                cwd = step.get("working-directory", default)
                scan(g, name, step["run"], WORKSPACE.sub(".", cwd))


def pieces(line):
    start = 0
    backtick = False
    for match in SHELL_PART.finditer(line):
        if match["sep"]:
            yield line[start:match.start()]
            if match["sep"] == "`":
                yield ")" if backtick else "("
                backtick = not backtick
            elif match["sep"] in {"(", ")"}:
                yield match["sep"]
            start = match.end()
    yield line[start:]


def scan(g, name, text, cwd, *, inline_command=False):
    bodies = {}
    variables = {}
    stack = []
    folder = dirname(name) or "."

    def save(body):
        key = f"__BODY_{len(bodies)}__"
        bodies[key] = body
        return key

    def expands(body):
        if name.endswith(".ps1"):
            return re.search(r"[$`]", body)
        # Strip escaped pairs first so an even number of slashes still expands.
        return re.search(r"[$`]", re.sub(r"\\.", "", body, flags=re.S))

    def heredoc(m):
        body = m["body"]
        if not (m["quote"] or m["escaped"]) and expands(body):
            body = None
        return " << " + save(body)

    def inline(m):
        body = m[2]
        if body is None:
            if expands(m[3]) or (name.endswith(".cmd") and "%" in m[3]):
                return m[1] + " $dynamic"
            body = re.sub(r'\\(["$\\`])', r"\1", m[3])
        return m[1] + " " + save(body)

    text = HEREDOC.sub(heredoc, text)
    text = INLINE.sub(inline, text)
    text = WORKSPACE.sub("__ROOT__", text).replace("%~dp0", "__CALLER__/")
    text = re.sub(r"[\\^\x60]\n", " ", text)
    for line in text.split("\n"):
        line = line.strip().lstrip("@")
        if not line or line.startswith(("#", "rem ", "::")):
            continue
        assignment = re.fullmatch(r'(?i:set)\s+"?(\w+)=([^"]*)"?', line)
        if assignment:
            variables[assignment[1].lower()] = assignment[2]
            continue
        line = re.sub(r"%(\w+)%", lambda m: variables.get(m[1].lower(), m[0]), line)
        if name.endswith((".cmd", ".ps1")):
            line = line.replace("\\", "/")
        for piece in pieces(line):
            if piece == "(":
                stack.append(cwd)
                continue
            if piece == ")":
                cwd = stack.pop() if stack else cwd
                continue
            try:
                args = shlex.split(piece, comments=True)
            except ValueError:
                if re.search(r"\b(?:python3?|node|npm|pwsh|bash)\b", piece):
                    g.dynamic("shell quoting")
                continue
            if not args:
                continue
            while len(args) > 1 and (args[0] in {"&", "then", "do", "env", "call"} or "=" in args[0]):
                args.pop(0)
            prog = args[0].lower()
            if inline_command and ("$" in prog or "%" in prog):
                g.dynamic("shell inline code")
            if prog == "echo":
                continue
            if prog in {"cd", "pushd", "set-location"}:
                if prog == "pushd":
                    stack.append(cwd)
                target = args[-1]
                if target.startswith("__ROOT__"):
                    cwd = target.replace("__ROOT__", ".")
                elif "$" in target or "%" in target or not cwd:
                    cwd = None
                else:
                    cwd = path(cwd, target)
                continue
            if prog == "popd":
                cwd = stack.pop()
                continue
            stdin = None
            if "<<" in args:
                index = args.index("<<")
                stdin = bodies.get(args[index+1])
                args = args[:index]
                if args[-1] != "-":
                    args.append("-")
            argv = []
            for arg in args:
                arg = arg.replace("__ROOT__", ".").replace("__CALLER__", folder)
                if "$" in arg or "%" in arg:
                    argv.append(None)
                else:
                    argv.append(bodies.get(arg, arg))
            command(g, name, argv, cwd, stdin=stdin)
