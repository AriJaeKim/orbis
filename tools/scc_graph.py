"""Collect direct production dependencies between a Rust library's root modules."""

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


def roots(ts, ends, i):
    """First component(s) after a root path, including grouped use trees."""
    if ts[i] != "{":
        yield ts[i]
        return
    end = ends[i]
    i += 1
    while i < end:
        yield from roots(ts, ends, i)
        while i < end and ts[i] != ",":
            i = ends.get(i, i) + 1
        i += 1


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
                if path and word in ("crate", "super") and ts[i + 1] == "::":
                    j = i + 2
                    if word == "super":
                        while ts[j] == "super" and ts[j + 1] == "::":
                            j += 2
                    if word == "crate" or (j - i) // 2 == len(path):
                        for target in roots(ts, ends, j):
                            if path[0] != target:
                                edge = path[0], target
                                if edge not in graph.edges:
                                    line = source.count("\n", 0, tokens[i][1]) + 1
                                    graph.edges[edge] = f"{file.as_posix()}:{line}"
                    i = j
                    continue
                i += 1

        walk(0, len(tokens), module, directory, file.parent)

    visit(Path("lib.rs"), (), Path())
    graph.edges = {edge: loc for edge, loc in graph.edges.items() if edge[1] in graph.vertices}
    return graph
