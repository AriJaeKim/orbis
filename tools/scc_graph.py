"""Collect direct production dependencies between a Rust library's root modules."""

from bisect import bisect_right
from collections import defaultdict
import hashlib
import re
from pathlib import Path

TOKEN = re.compile(r"""(?x)
    (?P<skip>\s+|//[^\n]*)
  | (?P<block>/\*)
  | (?P<raw>(?:b|c)?r(\#*)")
  | (?P<string>(?:b|c)?"(?:\\.|[^"\\])*")
  | (?P<char>b?'(?:\\(?:u\{[a-fA-F0-9_]+\}|x[0-9a-fA-F]{2}|.)|[^\\'\n])')
  | (?:r\#)?\w+ | :: | .
""", re.DOTALL)
COMMENTS = re.compile(r"/\*|\*/")
CLOSE = {"(": ")", "{": "}", "[": "]"}


def lex(source):
    """Yield token text and source offsets, keeping literals opaque."""
    pos = 0
    while pos < len(source):
        match = TOKEN.match(source, pos)
        start = pos
        pos = match.end()
        if match["skip"]:
            continue
        if match["block"]:
            depth = 1
            for delimiter in COMMENTS.finditer(source, pos):
                depth += 1 if delimiter[0] == "/*" else -1
                if not depth:
                    pos = delimiter.end()
                    break
            else:
                raise ValueError("unclosed block comment")
            continue
        if match["raw"]:
            end = '"' + match[4]
            pos = source.index(end, pos) + len(end)
            yield '""', start
        elif match[0] == '"':
            raise ValueError("unclosed string")
        else:
            yield match[0].removeprefix("r#"), start


def pairs(tokens):
    stack = []
    result = {}
    for index, token in enumerate(tokens):
        if token in CLOSE:
            stack.append(index)
        elif token in CLOSE.values():
            if not stack or CLOSE[tokens[stack[-1]]] != token:
                raise ValueError(f"unexpected {token}")
            result[stack.pop()] = index
    if stack:
        raise ValueError("unbalanced delimiters")
    return result


def excludes_production(ts, ends, i, end):
    """Evaluate a cfg under test=false, other predicates unknown."""
    name = ts[i]
    if name == "test":
        return True
    if name not in ("all", "any", "not"):
        return None
    values = []
    i += 2
    while i < end - 1:
        j = i
        while j < end - 1 and ts[j] != ",":
            j = ends.get(j, j) + 1
        values.append(excludes_production(ts, ends, i, j))
        i = j + 1
    if name == "not":
        return None if values[0] is None else not values[0]
    if name == "all":
        return True if True in values else None if None in values else False
    return False if False in values else None if None in values else True


def after_item(ts, ends, i, limit):
    while i < limit:
        token = ts[i]
        if token in (";", ","):
            return i + 1
        if token in ("}", ")", "]"):
            return i
        if token == "{" and ts[i - 1] != "::":
            return ends[i] + 1
        i = ends.get(i, i) + 1
    return i


def use_paths(ts, ends, i, prefix=()):
    """Expand a use tree into (path, local binding), including grouped self."""
    while ts[i] not in ("{", "", ";", "}", ","):
        word = ts[i]
        if word != "self" or not prefix:
            prefix = (*prefix, word)
        if ts[i + 1] != "::":
            yield prefix, ts[i + 2] if ts[i + 1] == "as" else prefix[-1]
            return
        i += 2
    if ts[i] == "{":
        end = ends[i]
        i += 1
        while i < end:
            yield from use_paths(ts, ends, i, prefix)
            while i < end and ts[i] != ",":
                i = ends.get(i, i) + 1
            i += 1


def resolve(parts, exports, vertices, seen=frozenset()):
    """Follow crate-root re-exports, preserving alternatives under platform cfgs."""
    if not parts or parts[0] in seen:
        return
    name, *tail = parts
    if name in vertices:
        yield name
    for target in exports.get(name, ()):
        yield from resolve((*target, *tail), exports, vertices, seen | {name})


class Graph:
    def __init__(self):
        self.vertices = set()
        self.owners = {}
        self.edges = {}

    @property
    def digest(self):
        records = "".join(f"{a}>{b}\n" for a, b in sorted(self.edges))
        return hashlib.sha256(records.encode()).hexdigest()


def scan(root, read=None):
    """Resolve physical files separately from logical module nesting."""
    graph = Graph()
    aliases = defaultdict(set)
    exports = defaultdict(set)
    references = {}
    if read is None:
        def read(file):
            return (root / file).read_text(encoding="utf-8") if (root / file).is_file() else None

    def visit(file, module, directory):
        if file.is_absolute() or ".." in file.parts:
            raise ValueError(f"nonlocal module {file}")
        if file in graph.owners:
            raise ValueError(f"duplicate ownership of {file}")
        graph.owners[file] = module
        source = read(file)
        if source is None:
            raise ValueError(f"missing {file}")
        tokens = list(lex(source))
        ts = [word for word, _ in tokens]
        ends = pairs(ts)
        newlines = [m.start() for m in re.finditer("\\n", source)]
        ts.extend([""] * 5)

        def walk(i, end, path, base, physical):
            override = None
            while i < end:
                word = ts[i]
                if word == "#" and ts[i + 1] == "[":
                    close = ends[i + 1]
                    attr = ts[i + 2]
                    if attr == "path":
                        override = ts[i + 4].strip('"')
                    if attr == "test" or (
                        attr == "cfg" and excludes_production(ts, ends, i + 4, close - 1)
                    ):
                        override = None
                        i = after_item(ts, ends, close + 1, end)
                    else:
                        i = close + 1
                    continue
                if word == "mod":
                    name = ts[i + 1]
                    child = (*path, name)
                    if not path:
                        graph.vertices.add(name)
                    if ts[i + 2] == "{":
                        folder = physical / override if override else base / name
                        walk(i + 3, ends[i + 2], child, folder, folder)
                        i = ends[i + 2] + 1
                    elif ts[i + 2] == ";":
                        if override:
                            src = physical / override
                            folder = src.parent
                        else:
                            folder = base / name
                            candidates = [base / f"{name}.rs", folder / "mod.rs"]
                            found = [p for p in candidates if read(p) is not None]
                            if len(found) != 1:
                                raise ValueError(f"missing or ambiguous {folder} in {file}")
                            src = found[0]
                        visit(src, child, folder)
                        i += 3
                    else:
                        raise ValueError(f"unsupported module syntax in {file}")
                    override = None
                    continue
                if word == "include" and ts[i + 1] == "!":
                    if ts[i + 4] != ")" or not ts[i + 3].startswith('"'):
                        raise ValueError(f"nonliteral include in {file}")
                    visit(file.parent / ts[i + 3][1:-1], path, base)
                if word == "use":
                    for parts, binding in use_paths(ts, ends, i + 1):
                        if binding in ("*", "_"):
                            continue
                        if parts == ("crate",):
                            aliases[path].add(binding)
                        if not path:
                            if parts[0] in ("crate", "self"):
                                parts = parts[1:]
                            exports[binding].add(parts)
                if word == "extern" and ts[i + 1:i + 4] == ["crate", "self", "as"]:
                    aliases[path].add(ts[i + 4])
                if path and ts[i + 1] == "::" and ts[i - 1] != "::":
                    j = i + 2
                    if word == "super":
                        while ts[j] == "super" and ts[j + 1] == "::":
                            j += 2
                        if (j - i) // 2 != len(path):
                            i = j
                            continue
                    # Record unresolved names until every include and use is known.
                    # Only the first component owns the dependency, unless that
                    # component itself re-exports the root.
                    for parts, _ in use_paths(ts, ends, j):
                        key = path, word, parts
                        if key not in references:
                            line = bisect_right(newlines, tokens[i][1]) + 1
                            references[key] = f"{file.as_posix()}:{line}"
                    i = j
                    continue
                i += 1

        walk(0, len(tokens), module, directory, file.parent)

    visit(Path("lib.rs"), (), Path())
    for (path, word, parts), location in references.items():
        if word not in ("crate", "super") and word not in aliases.get(path, ()):
            continue
        for target in resolve(parts, exports, graph.vertices):
            if path[0] != target:
                graph.edges.setdefault((path[0], target), location)
    return graph
