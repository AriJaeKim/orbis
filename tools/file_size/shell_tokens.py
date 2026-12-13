"""Split shell commands while retaining control-flow boundaries."""
from .commands import COMMAND_PREFIXES
from .constants import require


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
        elif char == '"' or (not batch and char == "'"):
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
        elif powershell and text.startswith("${", i-1) and (close := text.find("}", i)) >= 0:
            buf.append(text[i-1:close+1])
            i = close + 1
            continue
        elif powershell and char in "{}":
            finish_stage()
            pending.append(char)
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
            if double:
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
