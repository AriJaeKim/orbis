"""Cargo targets, file modules, inclusions and process invocations."""
import re
import tomllib
from hashlib import sha256
from posixpath import basename, dirname, splitext

from .commands import ENV_PRELOAD, command
from .git_io import decode
from .globs import path, matches

TARGETS = {
    "bin": "src/bin", "bench": "benches", "test": "tests", "example": "examples",
}
RUST_TEXT = re.compile(
    r'[bc]?r(?P<hash>#*)".*?"(?P=hash)|"(?:[^"\\]|\\.)*"'
    r"|b?'(?:[^'\\\n]|\\(?:x[\da-fA-F]{2}|u\{[\da-fA-F_]+\}|.))'", re.S
)
# Parse individual attributes on the original text, including quoted brackets.
ATTRIBUTE = re.compile(r"#\s*\[(?:" + RUST_TEXT.pattern + r"|[^\]])*+\]", re.S)
ATTRIBUTES = re.compile(
    r"(?P<attrs>(?:#\s*\[[^\]]*\]\s*)*)"
    r"(?:pub(?:\([^)]*\))?\s+)?\bmod\s+(?P<name>\w+)\s*;"
)
COMMENT_OR_LITERAL = re.compile(r"//[^\n]*|/\*|" + RUST_TEXT.pattern, re.S)
BLOCK_EDGE = re.compile(r"/\*|\*/")
INCLUDE = re.compile(
    RUST_TEXT.pattern + r"|\b(?P<kind>include(?:_str|_bytes)?)\s*!\s*[(\[{]\s*", re.S
)
PATH_LITERAL = r'(?>r(?P<hash>#*)"(?P<raw>.*?)"(?P=hash)|"(?P<path>(?:[^"\\]|\\.)*)")'
INCLUDE_PATH = re.compile(PATH_LITERAL + r'\s*,?\s*[)\]}]', re.S)
MODULE_PATH = re.compile(r'#\s*\[\s*path\s*=\s*' + PATH_LITERAL + r'\s*\]', re.S)
ESCAPE = re.compile(r'\\(?:x([0-9a-fA-F]{2})|u\{((?:[0-9a-fA-F]_*){1,6})\}|\n\s*|(.))')


def literal_path(match):
    if match["raw"] is not None:
        return match["raw"]

    def decode_escape(escape):
        if escape[1] or escape[2]:
            return chr(int((escape[1] or escape[2]).replace("_", ""), 16))
        char = escape[3]
        return {"n": "\n", "r": "\r", "t": "\t", "0": "\0", None: ""}.get(char, char)

    return ESCAPE.sub(decode_escape, match["path"])


def targets(blobs):
    roots, builds, production = set(), set(), set()
    for filename, blob in blobs.items():
        if basename(filename) != "Cargo.toml":
            continue
        folder = dirname(filename)
        manifest = tomllib.loads(decode(blob))
        if "package" not in manifest:
            continue
        package = manifest["package"]
        build = package.get("build", True)
        if build:
            name = path(folder, "build.rs" if build is True else build)
            if name in blobs or build is not True:
                builds.add(name)
        for entry in ("src/lib.rs", "src/main.rs"):
            name = path(folder, entry)
            if name in blobs:
                production.add(name)
        if "path" in manifest.get("lib", {}):
            production.add(path(folder, manifest["lib"]["path"]))
        for kind, subdir in TARGETS.items():
            entries = {path(folder, item["path"]) for item in manifest.get(kind, []) if "path" in item}
            if package.get("auto" + kind + ("es" if kind == "bench" else "s"), True):
                for pattern in ("*.rs", "*/main.rs"):
                    glob = path(folder, subdir, pattern)
                    entries.update(p for p in blobs if matches(p, glob))
            roots.update(entries)
            if kind != "test":
                production.update(entries)
    production.update(builds)
    return roots | production, builds, production


def clean(text):
    """Outside comments skip literals. Inside a block only nested delimiters count."""
    parts = []
    start = pos = 0
    while token := COMMENT_OR_LITERAL.search(text, pos):
        pos = token.end()
        if not token[0].startswith("/"):
            continue
        parts.extend((text[start:token.start()], " "))
        if token[0] == "/*":
            depth = 1
            while depth:
                edge = BLOCK_EDGE.search(text, pos)
                if not edge:
                    raise ValueError("unterminated Rust block comment")
                depth += 1 if edge[0] == "/*" else -1
                pos = edge.end()
        start = pos
    parts.append(text[start:])
    return "".join(parts)


def modules(filename, text, roots):
    folder = dirname(filename)
    local = folder if filename in roots or basename(filename) == "mod.rs" else splitext(filename)[0]
    # Hide examples inside literals while preserving offsets for real #[path] values.
    masked = RUST_TEXT.sub(lambda match: " " * len(match[0]), text)
    for item in ATTRIBUTES.finditer(masked):
        name = item["name"]
        explicit, test = None, False
        for attr in ATTRIBUTE.finditer(text, *item.span("attrs")):
            if literal := MODULE_PATH.fullmatch(attr[0]):
                explicit = literal
            elif re.fullmatch(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]", attr[0]):
                test = True
        if explicit:
            candidates = [path(folder, literal_path(explicit))]
        else:
            candidates = [path(local, name + ".rs"), path(local, name, "mod.rs")]
        yield test, candidates


def test_modules(blobs, roots):
    return {
        candidate
        for name in blobs if name.endswith(".rs")
        for test, names in modules(name, clean(decode(blobs[name])), roots) if test
        for candidate in names if candidate in blobs
    }


ENV_CALL = re.compile(
    RUST_TEXT.pattern + r"|(?P<use>(?<!#)\buse\b(?=\s*(?:\w|::|\{)))"
    r"|->\s*!|(?P<macro>#\s*!?\s*\[|(?:macro_rules!\s*\w+|!)\s*[(\[{])|(?P<boundary>[;()[\]={},])"
    r"|(?:(?:\.|(?P<ufcs>(?:\bCommand\s*)?::))\s*(?:r#)?(?P<method>envs?)\b"
    r"|\b(?P<setter>set_var)\b)", re.S
)
SET_VAR_END = re.compile(r"\s*[,};]")
PATH_OR_MACRO = re.compile(r"\s*(?:::(?!\s*<)|!)")
ADJACENT_WORDS = re.compile(r"\b(?!as\b)\w+\s+(?!as\b)\w+")
GENERIC = re.compile(r"\s*(?:::\s*)?<")
OPEN = re.compile(r"\s*\(")
ENV_TOKEN = re.compile(RUST_TEXT.pattern + r"|[][(){},]", re.S)
SITE_TOKEN = re.compile(RUST_TEXT.pattern + r"|\w+|\S", re.S)
ENV_KEY = re.compile(r'(?:r(?P<marks>#*))?"(?P<key>[^"\\]*)"(?(marks)(?P=marks))')
CLOSE = {"(": ")", "[": "]", "{": "}"}


def fields(text, start):
    """Split one delimited list, preserving nested expressions and quoted commas."""
    stack = [CLOSE[text[start]]]
    items = []
    begin = start + 1
    for match in ENV_TOKEN.finditer(text, begin):
        token = match[0]
        if token in CLOSE:
            stack.append(CLOSE[token])
        elif token == stack[-1]:
            stack.pop()
            if not stack:
                if last := text[begin:match.start()].strip():
                    items.append(last)
                return items, match.end()
        elif token == "," and len(stack) == 1:
            items.append(text[begin:match.start()].strip())
            begin = match.end()
    return None, None


def literal_list(expr, opening):
    if expr.startswith(opening):
        items, end = fields(expr, 0)
        if end == len(expr):
            return items
    return None


def safe_key(expr):
    literal = ENV_KEY.fullmatch(expr)
    return literal and literal["key"].upper() not in ENV_PRELOAD


def safe_environment(method, args):
    if not args:
        return False
    if method != "envs":
        return safe_key(args[0])
    pairs = literal_list(args[0], "[")
    if pairs is None or len(args) != 1:
        return False
    for pair in pairs:
        entries = literal_list(pair, "(")
        if not entries or len(entries) != 2 or not safe_key(entries[0]):
            return False
    return True


def call_open(text, pos):
    """Find the argument list after optional generics, including nested array types."""
    if generic := GENERIC.match(text, pos):
        stack = [">"]
        for token in SITE_TOKEN.finditer(text, generic.end()):
            word = token[0]
            if word in CLOSE:
                stack.append(CLOSE[word])
            elif word == "<" and stack[-1] == ">":
                stack.append(">")
            elif word == stack[-1] and not (word == ">" and text[token.start()-1] == "-"):
                stack.pop()
                if not stack:
                    pos = token.end()
                    break
            elif word == ";" and stack[-1] == ">":
                return None
        else:
            return None
    if match := OPEN.match(text, pos):
        return match.end() - 1


def environment_digest(text):
    """Pin a multiset of dynamic calls in comment-free Rust, preserving literal contents."""
    sites = []
    in_use = False
    use_depth = 0
    macro_depth = 0
    # Scan receivers independently of construction: helpers also take &mut Command.
    for call in ENV_CALL.finditer(text):
        boundary = call["boundary"]
        if call["macro"]:
            macro_depth += 1
            in_use = False
        elif macro_depth and boundary:
            if boundary in CLOSE:
                macro_depth += 1
            elif boundary in CLOSE.values():
                macro_depth -= 1
        if call["use"]:
            # Only actual imports can exempt an unaliased set_var path.
            in_use = not macro_depth
            import_start = use_start = call.end()
            use_depth = 0
            continue
        if in_use:
            if ADJACENT_WORDS.search(text, use_start, call.end()):
                in_use = False
            use_start = call.start()
        if in_use and boundary:
            if boundary == "{":
                use_depth += 1
            elif use_depth and boundary == "}":
                use_depth -= 1
                if not use_depth:
                    in_use = False
            elif boundary != "," or not use_depth:
                in_use = False
            continue
        if not (call["method"] or call["setter"]):
            continue
        if (call["setter"] and in_use and "::" in text[import_start:call.start()]
                and SET_VAR_END.match(text, call.end())):
            continue
        # Renamed imports and function pointers can escape without a visible key.
        if (opening := call_open(text, call.end())) is not None:
            args, end = fields(text, opening)
            if args and call["ufcs"]:
                args = args[1:]  # explicit &mut Command receiver
            if safe_environment(call["method"], args):
                continue
        elif call["setter"] or (call["ufcs"] and not in_use and not PATH_OR_MACRO.match(text, call.end())):
            end = call.end()
        else:
            continue  # a field or module path such as input.env.iter() or std::env::var
        tokens = SITE_TOKEN.finditer(text[call.start():end])
        sites.append(" ".join(token[0] for token in tokens))
    if sites:
        return sha256("\n".join(sorted(sites)).encode("utf-8")).hexdigest()


def scan(g, name, source):
    text = clean(source)
    if digest := environment_digest(text):
        g.dynamic("environment preload", environment_digest=digest)
    folder = dirname(name)
    for test, candidates in modules(name, text, g.roots):
        if not test:
            g.resolve(candidates)
    for match in INCLUDE.finditer(text):
        kind = match["kind"]
        if not kind:
            continue
        literal = INCLUDE_PATH.match(text, match.end())
        if literal:
            data = () if kind == "include" else (".json", ".md", ".pub")
            g.promote(path(folder, literal_path(literal)), data=data)
        else:
            g.dynamic("Rust include")
    for use in re.findall(r"\buse\s+(?:self::|crate::)?([\w:]+)", text):
        parts = use.split("::")
        for end in range(1, len(parts) + 1):
            local = path(folder, *parts[:end])
            for candidate in (local + ".rs", local + "/mod.rs"):
                if candidate in g.code:
                    g.promote(candidate)
    build = name in g.builds or name == "build.rs"
    commands = {"Command"}
    for group in re.findall(r"\buse\s+(?:::)?(?:\w+\s*::\s*)+\{([^;{}]*)\}", text):
        commands.update(re.findall(r"(?:^|,)\s*Command\s+as\s+(\w+)\s*(?=,|$)", group))
    commands.update(re.findall(r"\buse\s+(?:::)?(?:\w+\s*::\s*)+Command\s+as\s+(\w+)\s*;", text))
    constructor = r"\b(?:" + "|".join(sorted(commands)) + r")\s*::\s*new\s*"
    for match in re.finditer(constructor + r'\(([^)]*)\)([^;]*)(?:;|$)', text):
        program, chain = match.groups()
        assignment = re.search(r"let\s+(?:mut\s+)?(\w+)\s*=\s*(?:\w+::)*$", text[:match.start()])
        if assignment:
            variable = assignment[1]
            following = text[match.end():].split("\n}", 1)[0]
            chain += "".join(re.findall(rf"\b{variable}\s*(\.[^;]+);", following))
        args = [literal_arg(program)]
        cwd = folder or "."
        for action, value in re.findall(r"\.(arg|args|current_dir)\s*\(([^)]*)\)", chain):
            if action == "current_dir":
                target = literal_arg(value)
                cwd = path(folder, target) if target else None
            elif action == "args":
                args.extend(literal_arg(x) for x in value.strip("&[] ").split(",") if x.strip())
            else:
                args.append(literal_arg(value))
        command(g, name, args, cwd, strict=build)


def literal_arg(value):
    match = re.fullmatch(r'\s*"([^"]*)"\s*', value)
    return match[1] if match else None
