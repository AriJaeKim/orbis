"""Cargo targets, file modules, inclusions and process invocations."""
import re
import tomllib
from posixpath import basename, dirname, splitext

from .commands import ENV_PRELOAD, command
from .git_io import decode
from .globs import path, matches

TARGETS = {
    "bin": "src/bin", "bench": "benches", "test": "tests", "example": "examples",
}
ATTRIBUTES = re.compile(
    r"((?:#\s*\[[^\]]+\]\s*)*)(?:pub(?:\([^)]*\))?\s+)?\bmod\s+(\w+)\s*;"
)
RUST_TEXT = re.compile(
    r'//[^\n]*|/\*.*?\*/|[bc]?r(?P<hash>#*)".*?"(?P=hash)|"(?:[^"\\]|\\.)*"'
    r"|b?'(?:[^'\\\n]|\\(?:x[\da-fA-F]{2}|u\{[\da-fA-F_]+\}|.))'", re.S
)
INCLUDE = re.compile(
    RUST_TEXT.pattern + r"|\b(?P<kind>include(?:_str|_bytes)?)\s*!\s*[(\[{]\s*", re.S
)
INCLUDE_PATH = re.compile(r'(?:r(?P<hash>#*))?"(?P<path>[^"]+)"(?(hash)(?P=hash))\s*,?\s*[)\]}]')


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
    return RUST_TEXT.sub(lambda m: " " if m[0].startswith("/") else m[0], text)


def modules(filename, text, roots):
    folder = dirname(filename)
    local = folder if filename in roots or basename(filename) == "mod.rs" else splitext(filename)[0]
    for attrs, name in ATTRIBUTES.findall(text):
        explicit = re.search(r'#\s*\[\s*path\s*=\s*"([^"]+)"\s*\]', attrs)
        test = re.search(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]", attrs)
        if explicit:
            candidates = [path(folder, explicit[1])]
        else:
            candidates = [path(local, name + ".rs"), path(local, name, "mod.rs")]
        yield bool(test), candidates


def test_modules(blobs, roots):
    return {
        candidate
        for name in blobs if name.endswith(".rs")
        for test, names in modules(name, clean(decode(blobs[name])), roots) if test
        for candidate in names if candidate in blobs
    }


ENV_CALL = re.compile(RUST_TEXT.pattern + r"|\.\s*(?P<method>envs?)\s*\(", re.S)
ENV_TOKEN = re.compile(RUST_TEXT.pattern + r"|[()]", re.S)


def environment_preload(chain):
    for call in ENV_CALL.finditer(chain):
        if not call["method"]:
            continue
        # env takes one key, while envs can contain several nested key/value pairs.
        depth = 1
        for token in ENV_TOKEN.finditer(chain, call.end()):
            if token[0] == "(":
                depth += 1
            elif token[0] == ")":
                depth -= 1
                if not depth:
                    break
            elif literal := re.fullmatch(r'(?:r#*)?"(\w+)"#*', token[0]):
                before = chain[call.end():token.start()].rstrip()
                key = not before if call["method"] == "env" else not before.endswith(",")
                if key and literal[1].upper() in ENV_PRELOAD:
                    return True
    return False


def scan(g, name, source):
    text = clean(source)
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
            g.promote(path(folder, literal["path"]), data=data)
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
    for match in re.finditer(r'\bCommand::new\s*\(([^)]*)\)([^;]*)(?:;|$)', text):
        program, chain = match.groups()
        assignment = re.search(r"let\s+(?:mut\s+)?(\w+)\s*=\s*(?:\w+::)*$", text[:match.start()])
        if assignment:
            variable = assignment[1]
            following = text[match.end():].split("\n}", 1)[0]
            chain += "".join(re.findall(rf"\b{variable}\s*(\.[^;]+);", following))
        if environment_preload(chain):
            g.dynamic("environment preload")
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
