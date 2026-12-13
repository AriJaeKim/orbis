"""Walk static shell, batch, PowerShell and workflow build commands."""
import json
import re
import shlex
from posixpath import dirname

from .commands import COMMAND_PREFIXES, ENV_PRELOAD, GITHUB_ENV, INLINE_FLAGS, POWERSHELL, PYTHON_ENTRY, command, unwrap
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
    rf"(?<!\S)(?P<flag>{PYTHON_ENTRY.pattern}|-(?:e|p|pe)(?=\s)|--eval|--print|-Command)"
    r"""(?:=|\s*)(?:'([^']*)'|"((?:\\.|[^"\\])*)")""", re.S
)
WORKSPACE = re.compile(r"\$\{\{\s*github\.workspace\s*\}\}|\$\{?GITHUB_WORKSPACE\}?", re.I)
DECLARATIONS = {"export", "declare", "typeset", "readonly", "local"}
PS_SET = re.compile(r"(?i)\[(?:System\.)?Environment\]::SetEnvironmentVariable\s*\(\s*([^,]*)")
BATCH = (".cmd", ".bat")
BATCH_SET = re.compile(r'(?i)\bset\s+"?(\w+)=([^"]*)"?$')
BATCH_KEY = re.compile(r'(?i)\bset(?:\s+|(?=/))(?:/([pa])\s*)?"?([^"=]+)=')
REDIRECTION = re.compile(r"(?:\d*|\*|\{\w+\})(?:&>>?|>>?|<>|<{1,3})[&|]?")
BATCH_SCOPE = re.compile(r"(?i)(?<!\S)@?(?:call\s+@?)?(setlocal|endlocal)(?=[\s,;=<>./+\[:\\]|$)")
BATCH_CALL = re.compile(r"(?i)(?<!\S)@?call(?=[:\s,;=]|$)")
SHELL_SET = re.compile(r"^(\w+)=")
SHELL_VAR = re.compile(r"\$(?:\{(\w+)\}|(\w+))")
BATCH_CONDITION = re.compile(r"(?i)(?:(?:if|for)(?=[/\s])|(?:do|else)(?=\s))")
PS_ASSIGNMENT = re.compile(r"^\$(\w+)\s*=\s*")
EVAL = re.compile(rf"(?:eval|invoke-expression|iex)(?=$|{REDIRECTION.pattern})", re.I)
WINDOWS_ENV = re.compile(
    r"""(?:\bsetx(?:\.exe)?\s+(?:/m\s+)?["']?([^\s"']+)["']?\s+|\$\{?env:(\w+)\}?\s*\+?="""
    r"""|\b(?:Set-Item|New-Item|Set-Content)\s+.*?(?<![\w${])env:[\\/]*(?:["']?\s+-Name\s+["']?)?"""
    r"""([^\s"']*))""", re.I,
)
# Skip quoted examples, but let a real command consume its quoted path operand.
PS_LITERAL = re.compile(r"'(?:''|[^'])*'|" r'"(?:\\.|[^"\\])*"')
PS_WINDOWS_ENV = re.compile(PS_LITERAL.pattern + "|" + WINDOWS_ENV.pattern, re.I)
PS_EVAL = re.compile(
    PS_LITERAL.pattern + r"""|(?P<eval>(?:(?<!\w)[.&]\s+(?P<quote>['"]))?"""
    r"\b(?:invoke-expression|iex)\b(?(quote)(?P=quote)))", re.I
)
PS_COMPARISON = re.compile(r"-(?:i|c)?(?:eq|ne|gt|ge|lt|le|(?:not)?(?:match|like|contains|in)|replace|split)", re.I)
ENV_CONTEXT = r"""\$\{\{\s*github(?:\.env|\[\s*(?:'env'|"env")\s*\])\s*\}\}"""
ENV_REFERENCE = re.compile(GITHUB_ENV.pattern + "|" + ENV_CONTEXT, re.I)
ENV_TARGET = r'(?:\$(?:env:)?GITHUB_ENV|\$\{(?:env:)?GITHUB_ENV\}|%GITHUB_ENV%|' + ENV_CONTEXT + ')'
ENV_WRITE = re.compile(
    r"""(?:(?:echo|Write-Output)\s+)?(?P<quote>["']?)(?P<key>[a-z_]\w*)="""
    r"""(?:[\w./:+-]|\$\w+|\$\{\w+\})*(?P=quote)\s*"""
    r"""(?:>>?|\|\s*(?:tee(?:\s+-a)?|Out-File(?:\s+-Append)?|Add-Content|Set-Content)\s+)\s*"""
    rf"""(?P<target>["']?){ENV_TARGET}(?P=target)""", re.I,
)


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
    original_cwd = cwd
    index = 0
    positional = []
    while index < len(args):
        option = args[index]
        index += 1
        if option == "--":
            break
        if not isinstance(option, str):
            g.dynamic("npm command")
            return
        if not option.startswith("-"):
            positional.append(option)
            continue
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
        cwd = path(original_cwd, prefix) if original_cwd and isinstance(prefix, str) else None
    args = positional
    if not args:
        g.dynamic("npm command")
        return
    if not cwd:
        g.dynamic("npm cwd")
    elif args[0] in {"ci", "install"}:
        for label in INSTALL:
            npm(g, cwd, label, required=False)
    elif args[0] in {"run", "run-script"}:
        require(len(args) > 1, "missing npm script")
        npm(g, cwd, args[1])
    elif prog in {"pnpm", "yarn"}:
        npm(g, cwd, args[0])
    else:
        g.dynamic("npm command")


def workflow_env(g, obj):
    env = obj.get("env", {})
    if not isinstance(env, dict) or any(key.upper() in ENV_PRELOAD for key in env):
        g.dynamic("environment preload")


def persistent_environment(g, text):
    # Only a single known output key is safe. The value may vary (RELEASE_TAG=$TAG).
    for line in re.sub(r"[\\`^]\n", "", text).splitlines():
        if not ENV_REFERENCE.search(line):
            continue
        write = ENV_WRITE.fullmatch(line.strip())
        if not write or write["key"].upper() in ENV_PRELOAD or len(ENV_REFERENCE.findall(line)) != 1:
            g.dynamic("GITHUB_ENV write")


def workflow(g, name, text):
    document = loads(text)

    def defaults(obj):
        return obj.get("defaults", {}).get("run", {})

    workflow_env(g, document)
    for job in document["jobs"].values():
        workflow_env(g, job)
        run = {**defaults(document), **defaults(job)}
        for step in job.get("steps", []):
            workflow_env(g, step)
            inputs = step.get("with")
            script = inputs.get("script") if isinstance(inputs, dict) else None
            if isinstance(script, str):
                if ENV_REFERENCE.search(script):
                    g.dynamic("GITHUB_ENV write")
                if ENV_PRELOAD.intersection(re.findall(r"\w+", script.upper())):
                    g.dynamic("environment preload")
            # Only shipping workflows contribute production script roots.
            if "run" in step and name in {".github/workflows/release.yml", ".github/workflows/preview-builds.yml"}:
                cwd = step.get("working-directory", run.get("working-directory", "."))
                shell = step.get("shell", run.get("shell", "")).lower().partition(" ")[0]
                scan(g, name, step["run"], WORKSPACE.sub(".", cwd), powershell=shell in POWERSHELL)
            elif "run" in step:
                persistent_environment(g, step["run"])


def pieces(text, powershell=False, *, batch=False):
    """Yield commands and cwd boundaries, with independent quotes per substitution."""
    escape = "^" if batch else "`" if powershell else "\\"
    frames = []
    pending = []
    stage = []
    buf = []
    quote = end = None
    continued = piped = False

    def finish_stage(pipe=False):
        stage.append("".join(buf))
        if pipe or piped:
            pending.extend(("(", *stage, ")"))
        else:
            pending.extend(stage)
        stage.clear()
        buf.clear()

    i = 0
    while i < len(text):
        char = text[i]
        i += 1
        if quote != "'" and not (batch and quote) and char == escape and i < len(text):
            # Translate Windows escapes for the POSIX word splitter.
            escaped = text[i]
            i += 1
            if escaped != "\n":
                if not powershell or not quote or escaped in '"\\':
                    buf.append("\\")
                buf.append(escaped)
            continue
        substitution = text.startswith("$(", i-1) or char == "`" and not powershell
        if char == quote:
            quote = None
        elif quote and (quote == "'" or not substitution):
            buf.append(char)
            continue
        elif char in "'\"":
            quote = char
        elif powershell and char == "<" and text.startswith("#", i):
            close = text.find("#>", i + 1)
            require(close >= 0, "unclosed PowerShell block comment")
            buf.append(" ")
            i = close + len("#>")
            continue
        elif char == "#" and (not buf or buf[-1].isspace()):
            i = text.find("\n", i)
            if i < 0:
                break
            continue
        elif char == end and (end != "}" or not "".join(buf).strip()):
            finish_stage()
            if end != "}":
                pending.append(")")
            buf, quote, end, pending_outer, stage, piped = frames.pop()
            continued = False
            stage.extend(pending)
            pending = pending_outer
            continue
        elif (char == "{" and not (powershell or batch) and text[i:i+1].isspace()
              and all(word.lower() in COMMAND_PREFIXES for word in "".join(buf).split())):
            # A brace group shares cwd unless the entire stage is piped or
            # backgrounded. Retain its commands until the next separator.
            frames.append(([], None, end, pending, stage, piped))
            continued = piped = False
            pending, stage, buf, end = [], [], [], "}"
            continue
        elif (char in ";\n" or char == "|" and (not buf or buf[-1] != ">")
              or char == "&" and not text.startswith(">", i) and (not buf or buf[-1] not in {"<", ">"})):
            if char == "\n" and continued and not "".join(buf).strip():
                continue
            double = char in "&|" and text.startswith(char, i)
            pipe = char == "|" and not double
            finish_stage(pipe)
            if powershell and char == "&" and not double:
                buf.append("& ")  # A following quoted string names a command, not a literal expression.
            if batch and double:
                pending.append(None)  # The next command may never execute.
            piped = pipe
            continued = double or pipe
            if continued:
                i += int(double)
                continue
            # A trailing & backgrounds the whole preceding AND-OR list.
            if char == "&" and not (powershell or batch):
                pending = ["(", *pending, ")"]
            if frames:
                *_, outer_stage, _ = frames[-1]
                outer_stage.extend(pending)
            else:
                yield from pending
                if batch and char == "\n":
                    yield "\n"
            pending = []
            continue
        elif char == "(":
            stage.extend(("".join(buf), "("))
            frames.append(([], None, end, pending, stage, piped))
            continued = piped = False
            pending, stage = [], []
            buf, end = [], ")"
            continue
        if substitution:
            buf.append("$dynamic")
            stage.append("(")
            frames.append((buf, quote, end, pending, stage, piped))
            continued = piped = False
            pending, stage = [], []
            if char == "$":
                i += 1
            buf, quote, end = [], None, ")" if char == "$" else "`"
        else:
            buf.append(char)
    require(not frames, "unclosed shell substitution")
    finish_stage()
    yield from pending


def scan(g, name, text, cwd, *, inline_command=False, powershell=None):
    batch = powershell is None and name.endswith(BATCH)
    if powershell is None:
        powershell = name.endswith(".ps1")
    bodies = {}
    variables = {}
    local_scopes = []
    line_variables = {}
    stack = []
    directories = []
    folder = dirname(name) or "."

    def save(body):
        key = f"__BODY_{len(bodies)}__"
        bodies[key] = body
        return key

    def expands(body):
        if powershell:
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
            # Leave substitutions visible to pieces(), even for flags such
            # as echo -e that do not introduce interpreter code.
            if expands(m[3]) or (batch and "%" in m[3]):
                if "$(" in m[3] or "`" in m[3]:
                    return m[1] + ' "' + m[3] + '"'
                return m[1] + " $dynamic"
            body = re.sub(r'\\(["$\\`])', r"\1", m[3])
        return m[1] + " " + save(body)

    persistent_environment(g, text)
    text = HEREDOC.sub(heredoc, text)
    text = INLINE.sub(inline, text)
    for match in PS_SET.finditer(text):
        key = match[1].strip().strip("'\"")
        if not key.isidentifier() or key.upper() in ENV_PRELOAD:
            g.dynamic("environment preload")
    text = WORKSPACE.sub("__ROOT__", text).replace("%~dp0", "__CALLER__/")
    if batch:
        text = text.replace("^\n", " ")
    if batch or powershell:
        text = text.replace("\\", "/")
    conditional = False
    for piece in pieces(text, powershell, batch=batch):
        if piece == "\n":
            # cmd expands every %name% on a logical line before executing any SET.
            line_variables = variables.copy()
            continue
        if piece is None:
            conditional = True
            continue
        guarded, conditional = conditional, False
        piece = piece.strip().lstrip("@")
        if not piece or piece.startswith(("#", "rem ", "::")):
            continue
        expanded = re.sub(r"%(\w+)%", lambda m: line_variables.get(m[1].lower(), m[0]), piece)
        windows = PS_WINDOWS_ENV if powershell else WINDOWS_ENV
        if any(key is not None and (not key.isidentifier() or key.upper() in ENV_PRELOAD)
               for match in windows.finditer(expanded) for key in match.groups()):
            g.dynamic("environment preload")
            continue
        piece = expanded
        if batch:
            if not piece.strip():
                continue
            # After path normalization, only unquoted carets produce shlex escapes.
            command_text = re.sub(r"\\(.)", r"\1", piece)
            while redirect := REDIRECTION.match(command_text):
                command_text = re.sub(r'^\s*(?:"[^"]*"|\S+)\s*', "", command_text[redirect.end():])
            conditional_command = BATCH_CONDITION.match(command_text)
            call = BATCH_CALL.search(command_text) if conditional_command else BATCH_CALL.match(command_text)
            if command_text.startswith(":") or call:
                # Labels join control paths and calls can change the caller's bindings.
                variables.clear()
                local_scopes.clear()
                line_variables.clear()
                if command_text.startswith(":"):
                    continue
            scope = BATCH_SCOPE.search(command_text) if conditional_command else BATCH_SCOPE.match(command_text)
            if scope:
                if guarded or stack or scope.start():
                    # A conditional scope change makes later restores ambiguous.
                    variables.clear()
                    local_scopes.clear()
                elif scope[1].lower() == "setlocal":
                    local_scopes.append(variables.copy())
                else:
                    variables = local_scopes.pop() if local_scopes else {}
                if not scope.start():
                    continue
            for match in BATCH_KEY.finditer(piece):
                mode, key = match[1], match[2].strip()
                if not key.isidentifier() or key.upper() in ENV_PRELOAD:
                    g.dynamic("environment preload")
                variables.pop(key.lower(), None)
                # A single arithmetic expression can assign multiple keys.
                if mode and mode.lower() == "a" and "=" in piece[match.end():]:
                    g.dynamic("environment preload")
            if assignment := BATCH_SET.search(piece):
                if not (guarded or assignment.start() or stack):
                    variables[assignment[1].lower()] = assignment[2]
                continue
        if piece == "(":
            stack.append((cwd, directories.copy()))
            continue
        if piece == ")":
            if stack:
                cwd, directories = stack.pop()
            else:
                cwd = None
            continue
        if powershell:
            unescaped = re.sub(r'\\(?!")', "", piece)
            if any(match["eval"] for match in PS_EVAL.finditer(unescaped)):
                g.dynamic("shell eval")
            if binding := PS_ASSIGNMENT.match(piece):
                key = binding[1].lower()
                variables.pop(key, None)
                piece = piece[binding.end():]
                if not (guarded or stack) and PS_LITERAL.fullmatch(piece) and "$" not in piece:
                    variables[key] = piece[1:-1]
            if PS_LITERAL.fullmatch(piece):
                continue
        try:
            args = shlex.split(piece, comments=True)
        except ValueError:
            if re.search(r"\b(?:python3?|node|npm|pwsh|bash)\b", piece):
                g.dynamic("shell quoting")
            continue
        if not (batch or powershell) and (binding := SHELL_SET.match(piece)):
            key = binding[1]
            variables.pop(key, None)
            if not (guarded or stack) and len(args) == 1 and "$" not in args[0]:
                variables[key] = args[0].partition("=")[2]
        args, wrapped = unwrap(g, args)
        while args and (redirect := REDIRECTION.match(args[0])):
            # The destination can be attached to the operator or in the next word.
            rest = args[2:] if redirect.end() == len(args[0]) else args[1:]
            args, nested = unwrap(g, rest)
            wrapped |= nested
        if not args:
            continue
        if not batch and (not powershell or piece.startswith("&")):
            for index, arg in enumerate(args):
                if ref := SHELL_VAR.fullmatch(arg):
                    key = ref[1] or ref[2]
                    args[index] = variables.get(key.lower() if powershell else key, arg)
        prog = args[0].lower()
        # shlex removes the quotes in Bash $'eval' and $"eval" but keeps the dollar.
        quoted = not (powershell or batch) and prog.startswith("$") and re.search(r"""\$(['"])eval\1""", piece)
        if EVAL.match(prog.removeprefix("$") if quoted else prog):
            g.dynamic("shell eval")
        if prog in DECLARATIONS:
            for arg in args[1:]:
                key = arg.partition("=")[0].removesuffix("+")
                if "$" in key or key.upper() in ENV_PRELOAD:
                    g.dynamic("environment preload")
        if inline_command and ("$" in prog or "%" in prog):
            g.dynamic("shell inline code")
        if prog == "echo":
            continue
        if prog in {"cd", "pushd", "set-location"}:
            if prog == "pushd":
                directories.append(cwd)
            target = args[-1]
            if target.startswith("__ROOT__"):
                cwd = target.replace("__ROOT__", ".")
            elif "$" in target or "%" in target or not cwd:
                cwd = None
            else:
                cwd = path(cwd, target)
            continue
        if prog == "popd":
            cwd = directories.pop() if directories else None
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
        # Shell pieces also include variable expressions and PowerShell comparisons.
        # Require a known program for wrappers and inline code even in those contexts.
        assignment = powershell and args[1:2] == ["="]
        strict = argv[0] is not None or wrapped or inline_command or any(
            a in INLINE_FLAGS or (not assignment and PYTHON_ENTRY.match(a)
                                  and not (powershell and PS_COMPARISON.fullmatch(a))) for a in args[1:]
        )
        command(g, name, argv, cwd, stdin=stdin, strict=strict)
