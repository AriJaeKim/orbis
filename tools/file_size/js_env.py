"""Classify uses of Node's process module and its shared environment object."""
from .commands import ENV_PRELOAD, GITHUB_ENV
from .js_tokens import CONDITIONS, PAIRS, assignment_at, declarations, group, grouping, initializer_end, literal

PROCESS = {"process", "node:process"}
ROOTS = {"global", "globalThis", "self"}
COMPARISONS = {"!=", "!==", "in", "instanceof"}
UPDATES = {"++", "--", "delete"}


def unwrap(ts, start, end):
    """Strip grouping and simple TypeScript assertions around this expression."""
    while True:
        if ts[end:end+1] == ["!"]:
            end += 1
        elif ts[end:end+1] == ["as"] and end + 1 < len(ts) and ts[end+1].isidentifier():
            end += 2
        elif ts[end:end+1] == [")"] and (grouping(ts, start) or (
                start >= 2 and ts[start-1] == "(" and ts[start-2] in {"typeof", "in"}
                and ts[start-3:start-2] != ["."])):
            start -= 1
            end += 1
        else:
            return start, end


def member(ts, end):
    if ts[end:end+2] == ["?", "."]:
        end += 2
        if ts[end:end+1] != ["["]:
            return ts[end], end + 1
    if ts[end:end+1] == ["."] and end + 1 < len(ts):
        return ts[end+1], end + 2
    if ts[end:end+1] == ["["]:
        _, close = group(ts, end)
        return literal(ts[end+1:close]), close + 1
    return None, end


def bindings(g, ts):
    """Bind supported imports. Every other module reference needs review."""
    modules, environments = {"process"}, set()
    bound, requires = set(), {}
    loaders = {"require", "import", "getBuiltinModule", "createRequire"}
    factories = set()
    for i, word in enumerate(ts):
        if word == "createRequire" and ts[i+1:i+2] == ["("]:
            _, close = group(ts, i + 1)
            factories.add(close)
            if i >= 2 and ts[i-1] == "=":
                loaders.add(ts[i-2])
    imports = set()
    for pos, word in enumerate(ts):
        if literal([word]) not in PROCESS:
            continue
        if not (pos and ts[pos-1] in {"from", "import"} or pos >= 2 and ts[pos-1] == "("
                and (ts[pos-2] in loaders or pos-2 in factories)):
            continue
        imports.add(pos)
        if pos >= 2 and ts[pos-2:pos] == ["require", "("] and ts[pos+1:pos+2] == [")"]:
            start = pos - 2
            if start >= 2 and ts[start-2:start] == ["module", "."]:
                start -= 2
            elif start and ts[start-1] == ".":
                continue
            requires[start] = pos + 2
            imports.remove(pos)
    exported = False
    for i in declarations(ts):
        if ts[i] != ",":
            exported = i > 0 and ts[i-1] == "export"
        start = i + 1
        if start >= len(ts):
            continue
        esm = ts[i] == "import"
        default = esm and ts[start+1:start+2] == [","]
        if default:
            start += 2
        if ts[start:start+1] == ["{"]:
            fields, end = group(ts, start)
        else:
            fields = None
            end = start + 2 if ts[start:start+2] == ["*", "as"] else start
        rhs = end + 2
        if esm:
            if ts[end+1:rhs] != ["from"] or rhs not in imports:
                continue
            imports.remove(rhs)
            if default:
                modules.add(ts[i+1])
        elif ts[end+1:rhs] == ["="] and rhs < len(ts):
            if not initializer_end(ts, requires.get(rhs, rhs + 1)):
                continue
            if rhs not in requires and ts[rhs] not in modules:
                continue
            bound.add(rhs)
        else:
            continue
        bound.update(range(i+1, end + 1))
        if fields is None:
            if exported:
                g.dynamic("environment preload")
            modules.add(ts[end])
            continue
        for field in fields:
            if not field or len(field) != 1 and not (len(field) == 3 and field[1] in {"as", ":"}):
                g.dynamic("environment preload")
                continue
            key = literal(field[:1]) or field[0]
            if exported and key in {"env", "default"}:
                g.dynamic("environment preload")
            if key == "env":
                environments.add(field[-1])
            elif key == "default":
                modules.add(field[-1])
    return modules, environments, bound, requires, imports


def contexts(ts):
    """Index object spreads and assignment patterns without treating index reads as writes."""
    stack, objects, targets = [], {}, set()
    statements = set()
    for i, word in enumerate(ts):
        if word in PAIRS:
            stack.append(i)
        elif stack and word in PAIRS.values():
            start = stack.pop()
            if word == "}":
                objects[i] = start
            if word == ")" and start and ts[start-1] in CONDITIONS:
                statements.add(i + 1)
            pattern = not start or start in statements or ts[start-2:start] == ["=", ">"] or ts[start-1] in {
                ";", "(", "{", "}", "=", ",", "let", "const", "var", "else", "?", ":", "do",
            }
            write = assignment_at(ts, i + 1) or ts[i+1:i+2] in (["of"], ["in"])
            if pattern and word in {"}", "]"} and write:
                targets.update(pos for pos in range(start + 1, i) if ts[pos-1] in {"[", ",", ":", "..."})
        elif word == "..." and stack and ts[stack[-1]] == "{":
            objects[i] = stack[-1]
    return objects, targets


def read_only(ts, start, end, objects, targets):
    key, after = member(ts, end)
    if after != end:
        start, after = unwrap(ts, start, after)
        return (key is not None and start not in targets and (not start or ts[start-1] not in UPDATES)
                and ts[after:after+1] not in (["++"], ["--"], ["("], ["of"], ["in"])
                and not assignment_at(ts, after))
    if not initializer_end(ts, end) and ts[end:end+1] != ["}"]:
        return False
    if start >= 2 and ts[start-2:start] == ["}", "="] and start - 2 in objects:
        left = objects[start-2]
        return left > 0 and ts[left-1] in {"let", "const", "var"}
    if start and ts[start-1] == "..." and start - 1 in objects:
        fields, _ = group(ts, objects[start-1])
        for field in fields:
            if field[:1] == ["..."]:
                if field[1:] != ts[start:end]:
                    return False
            elif not field or field[0] == "[" or (literal(field[:1]) or field[0]).upper() in ENV_PRELOAD:
                return False
            elif len(field) > 1 and field[1] != ":":
                return False
        return True
    return False


def root_test(ts, start, end):
    # Equality signs are separate tokens. A preceding > can end an arrow or TS cast.
    before = ts[start-1] if start else None
    after = ts[end] if end < len(ts) else None
    return (before == "typeof" or before in COMPARISONS or after in COMPARISONS
            or after in {"<", ">"} or ts[start-2:start] in (["=", "="], ["<", "="], [">", "="])
            or ts[end:end+2] == ["=", "="])


def inherited_environment(g, ts):
    if any(GITHUB_ENV.fullmatch(literal([t]) or t) for t in ts):
        g.dynamic("GITHUB_ENV write")
    if not any(t in {"process", "valueOf"} or literal([t]) in PROCESS | {"valueOf"} for t in ts):
        return
    modules, environments, bound, requires, imports = bindings(g, ts)
    has_process = bool(imports or requires or environments or modules - {"process"}) or any(
        word == "process" or (i and ts[i-1] == "[" and literal([word]) == "process")
        for i, word in enumerate(ts)
    )
    objects, targets = contexts(ts)
    for i, word in enumerate(ts):
        if i in bound or i and ts[i-1] == ".":
            continue
        if word == "process" and i and ts[i-1] in {"{", ",", ";"} and ts[i+1:i+2] == [":"]:
            continue
        start = i
        if word in ROOTS:
            key, end = word, i + 1
            while key in ROOTS:
                start, end = unwrap(ts, start, end)
                key, after = member(ts, end)
                if key == "valueOf" or (has_process and key is None and (
                        after != end or not root_test(ts, start, end))):
                    g.dynamic("environment preload")
                end = after
            if key != "process":
                continue
            if ts[end-1] == "]":
                imports.discard(end-2)  # Literal property in root["process"].
        elif i in requires or word in modules or word in environments:
            end = requires.get(i, i + 1)
        else:
            continue
        start, end = unwrap(ts, start, end)
        if word not in environments:
            key, after = member(ts, end)
            if after == end and start and ts[start-1] == "typeof":
                continue
            end = after
            if key == "default":
                key, end = member(ts, end)
            if key is None:
                g.dynamic("environment preload")
            if key != "env":
                continue
            start, end = unwrap(ts, start, end)
        if not read_only(ts, start, end, objects, targets):
            g.dynamic("environment preload")
    if imports:
        g.dynamic("environment preload")
