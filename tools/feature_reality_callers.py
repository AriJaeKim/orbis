"""Additional catalog evidence. Union web_callers(page, scripts) into web and
desktop_callers(graph) into called. No JS execution or unmounted desktop files.
"""
from dataclasses import dataclass
from html.parser import HTMLParser
from pathlib import Path
import re

from tools.file_size.js_tokens import PAIRS, literal, tokens

WEB = Path(__file__).resolve().parents[1] / "web"
AUTH = "auth_gate.js"
ROUTES = "./assets/generated/v1-routes.js"
CLIENT = "generated/v1-client"
TRANSPORT = "browserDaemonTransport"
ROUTE = re.compile(r"/(?:api|v1)/[a-z0-9_/-]+")
HELPERS = {"request", "requestJson", "requestRag", "mountRagAdmin", "apiJson", "apiJsonLive", "api",
           "loadList", "policyApi", "mutate", "putSettings", "readJson", "save",
           "browserDaemonFetchJson", "authenticatedRequest", "fetchWithTimeout", "fwPanelRead", "thumbnail",
           "createController", "mount"}
GLOBAL_ROOTS = {"root", "window", "globalThis", "self"}
FREEZE = ["Object", ".", "freeze"]
FETCH = object()
UNKNOWN = frozenset()
DYNAMIC = "\0"
MAX_VARIANTS = 64


class PageScripts(HTMLParser):
    def __init__(self, page):
        super().__init__()
        self.linked = False
        self.sources = []
        self.in_script = False
        self.feed(page)
        self.close()

    def handle_data(self, data):
        if self.in_script:
            self.sources.append(data)

    def handle_endtag(self, tag):
        self.in_script = False

    def handle_starttag(self, tag, attrs):
        self.in_script = tag == "script"
        attr = dict(attrs)
        if (tag == "script" and attr.get("type", "") in {"", "module", "text/javascript", "application/javascript"}
                and attr.get("src") in {AUTH, "./" + AUTH, "/" + AUTH}):
            self.linked = True


@dataclass(eq=False)
class _Group:
    kind: str
    body: list


def _parse(source):
    """Keep nested blocks, arguments and object fields separate."""
    stack = [_Group("", [])]
    for word in tokens(source):
        if word in PAIRS:
            child = _Group(word, [])
            stack[-1].body.append(child)
            stack.append(child)
        elif word in PAIRS.values():
            if len(stack) == 1 or PAIRS[stack.pop().kind] != word:
                return []
        else:
            stack[-1].body.append(word)
    return stack[0].body if len(stack) == 1 else []


def _is(token, kind):
    return isinstance(token, _Group) and token.kind == kind


def _split(items, sep=","):
    start = 0
    for i, word in enumerate(items):
        if word == sep:
            yield items[start:i]
            start = i + 1
    if start < len(items):
        yield items[start:]


def _string(items):
    return literal(items) if items and isinstance(items[0], str) else None


def _fields(expr):
    if len(expr) == 4 and expr[:3] == FREEZE and _is(expr[-1], "("):
        expr = expr[-1].body
    if expr and _is(expr[0], "{") and expr[1:] in ([], ["as", "const"]):
        yield from _split(expr[0].body)


def _generated(source):
    """Read only exported tables. A method must return its own callback's result."""
    routes, methods = {}, {}
    for stmt in _split(_parse(source), ";"):
        if stmt[:4] == ["export", "const", "V1_ROUTES", "="]:
            for field in _fields(stmt[4:]):
                if field[1:2] == [":"] and (path := _string(field[2:])):
                    routes[field[0]] = {path}
        if stmt[:4] == ["export", "const", "V1_CLIENT", "="]:
            for method in _fields(stmt[4:]):
                if not (method and method[0] == "async" and _is(method[-1], "{")
                        and _is(method[-2], "(") and method[-2].body[:1] == ["request"]):
                    continue
                body = method[-1].body
                if len(body) >= 3 and body[:2] == ["return", "request"] and _is(body[2], "(") and body[3:] in ([], [";"]):
                    args = body[2].body
                    if len(args) == 5 and args[1:4] == [",", "V1_ROUTES", "."] and _string(args[:1]):
                        methods[method[1]] = (_string(args[:1]), args[-1])
    return routes, methods


def _paths(value):
    return value if isinstance(value, (set, frozenset)) else UNKNOWN


def _value(expr, env):
    if not expr:
        return UNKNOWN
    if len(expr) == 1:
        word = expr[0]
        if _is(word, "("):
            return _value(word.body, env)
        if _is(word, "{"):
            return {f[0]: _value(f[2:], env) for f in _fields(expr) if f[1:2] == [":"]}
        text = _string(expr)
        return {text} if text is not None else env.get(word, UNKNOWN)
    if len(expr) == 2 and isinstance(route := env.get(expr[0]), _RouteFn) and _is(expr[1], "("):
        args = list(_split(expr[1].body))
        paths = route.routes.get(_string(args[0]) if args else None, UNKNOWN)
        return {re.sub(r"\{\w+\}", DYNAMIC, path) for path in paths} if len(args) > 1 else UNKNOWN
    if len(expr) == 3 and expr[1] == ".":
        table = env.get(expr[0])
        return table.get(expr[2], UNKNOWN) if isinstance(table, dict) else UNKNOWN
    if "?" in expr and ":" in expr and expr.index("?") < expr.index(":"):
        start, end = expr.index("?"), expr.index(":")
        return _paths(_value(expr[start+1:end], env)) | _paths(_value(expr[end+1:], env))
    for idx in range(len(expr) - 1):
        if expr[idx] == "|" and expr[idx + 1] == "|":
            left = _value(expr[:idx], env)
            if isinstance(left, (set, frozenset)):
                truthy = {v for v in left if v}
                if not truthy:
                    return _value(expr[idx + 2:], env)
                if "" in left:
                    return truthy | _paths(_value(expr[idx + 2:], env))
                return truthy
            return left
    if "+" in expr:
        parts = iter(_split(expr, "+"))
        values = _paths(_value(next(parts), env))
        for part in parts:
            suffixes = _paths(_value(part, env)) or {DYNAMIC}
            if len(values) * len(suffixes) > MAX_VARIANTS:
                return UNKNOWN
            values = {base + suffix for base in values for suffix in suffixes}
        return values
    return UNKNOWN


@dataclass(eq=False)
class _RouteFn:
    """The generated `v1Route(operation, id)`. Each path parameter is dynamic."""
    routes: dict


@dataclass(eq=False)
class _Helper:
    params: list
    body: list
    scope: dict


class _Scan:
    def __init__(self, generated, module):
        self.routes, self.methods = generated
        self.module = module
        self.browser = None
        self.paths = set()
        self.active = set()

    def call(self, fn, args):
        if fn is FETCH:
            for value in _paths(args[0] if args else UNKNOWN):
                path, dynamic, _ = value.partition("?")[0].partition(DYNAMIC)
                if ROUTE.fullmatch(path) and (not dynamic or path.endswith("/")):
                    self.paths.add(path)
        elif isinstance(fn, _Helper) and fn not in self.active:
            self.active.add(fn)
            env = fn.scope.copy()
            for i, param in enumerate(fn.params):
                if param:
                    default = param[2:] if param[1:2] == ["="] else []
                    env[param[0]] = args[i] if i < len(args) else _value(default, env)
            self.walk(fn.body, env)
            self.active.remove(fn)

    def bind(self, words, env):
        """Hoist declarations before resolving any calls in the same lexical scope."""
        bodies, skip = {}, set()
        for i, word in enumerate(words):
            if word == "function":
                j = i + 1
                name = words[j] if j < len(words) and isinstance(words[j], str) else None
                j += bool(name)
                if j + 1 >= len(words) or not _is(words[j], "("):
                    continue
                params = list(_split(words[j].body))
                skip.add(j)
                j += 1
                if words[j] == ":":
                    while j < len(words) and not _is(words[j], "{"):
                        j += 1
                if j >= len(words) or not _is(words[j], "{"):
                    continue
                if name in HELPERS:
                    env[name] = _Helper(params, words[j].body, env)
                    skip.add(j)
                else:
                    if name:
                        env[name] = UNKNOWN
                    bodies[j] = {p[0]: UNKNOWN for p in params if p}
            elif _is(word, "{") and i >= 3 and words[i-2:i] == ["=", ">"]:
                param = words[i-3]
                params = param.body if _is(param, "(") else [param]
                bodies[i] = {p: UNKNOWN for p in params}
            elif word == "import" and i + 3 < len(words) and _is(words[i+1], "{") and words[i+2] == "from":
                module = _string(words[i+3:i+4])
                for field in _split(words[i+1].body):
                    if field:
                        env[field[-1]] = UNKNOWN
                    if module == self.module and field == ["V1_ROUTES"]:
                        env["V1_ROUTES"] = self.routes
                    if module == self.module and field == ["V1_CLIENT"]:
                        env["V1_CLIENT"] = self.methods
                    if module == "../" + TRANSPORT and field == ["browserDaemonFetchJson"]:
                        env["browserDaemonFetchJson"] = self.browser
        return bodies, skip

    def declaration(self, words, i, env, skip):
        name = words[i+1]
        env[name] = UNKNOWN
        if words[i] not in {"const", "let", "var"} or words[i+2:i+3] != ["="]:
            return
        end = i + 3
        while end < len(words) and words[end] not in {";", ","}:
            end += 1
        expr = words[i+3:end]
        if words[i] == "const" and name in HELPERS and expr[1:3] == ["=", ">"]:
            params = list(_split(expr[0].body)) if _is(expr[0], "(") else [[expr[0]]]
            env[name] = _Helper(params, expr[3:], env)
            skip.update(range(i+3, end))
        elif name == "fetchFn" and env.get("fetch") is FETCH and _bound_fetch(expr):
            env[name] = FETCH
        elif (_is(name, "{") and expr[:2] == ["await", "import"] and len(expr) == 3 and _is(expr[2], "(")
              and _string(expr[2].body) == self.module):
            fields = list(_split(name.body))
            if ["v1Route"] in fields:
                env["v1Route"] = _RouteFn(self.routes)
            if ["V1_ROUTES"] in fields:
                env["V1_ROUTES"] = self.routes
        elif name == "CFG":
            env[name] = {f[0]: _value(f[2:], env) for f in _fields(expr) if f[1:2] == [":"]}
        else:
            value = _value(expr, env)
            if _is(name, "{"):
                for field in _split(name.body):
                    if len(field) == 1:
                        env[field[0]] = value.get(field[0], UNKNOWN) if isinstance(value, dict) else UNKNOWN
            else:
                env[name] = value

    def walk(self, words, env):
        bodies, skip = self.bind(words, env)
        for i, word in enumerate(words):
            if i in skip:
                continue
            if word in {"const", "let", "var"} and i + 1 < len(words):
                self.declaration(words, i, env, skip)
            elif word in env and (not i or words[i-1] not in {"const", "let", "var", "."}):
                if words[i+1:i+2] == ["="] and words[i+2:i+3] not in (["="], [">"]):
                    env[word] = UNKNOWN
                elif words[i+1:i+2] == ["."] and words[i+3:i+4] == ["="] and words[i+4:i+5] != ["="]:
                    env[word] = UNKNOWN
            if words[i+1:i+3] == ["=", ">"] and i + 3 < len(words) and not _is(words[i+3], "{"):
                params = word.body if _is(word, "(") else [word]
                if any(param in env for param in params):
                    end = i + 3
                    while end < len(words) and words[end] not in {";", ","}:
                        end += 1
                    self.walk(words[i+3:end], {**env, **dict.fromkeys(params, UNKNOWN)})
                    skip.update(range(i+3, end))
            if not isinstance(word, _Group):
                continue
            if _is(word, "(") and i:
                name = words[i-1]
                args = list(_split(word.body))
                if name == "then" and i >= 4 and words[i-4] == "import" and _is(words[i-3], "("):
                    if _string(words[i-3].body) == self.module and _route_callback(word.body):
                        self.walk(word.body[-1].body, {**env, "V1_ROUTES": self.routes})
                        continue
                if i >= 2 and words[i-2] == ".":
                    if i >= 3 and env.get(words[i-3]) is self.methods and name in self.methods and args:
                        method, route = self.methods[name]
                        self.call(_value(args[0], env), [{method}, self.routes.get(route, UNKNOWN)])
                    elif i >= 3 and words[i-3] in GLOBAL_ROOTS and name in {"fetch", "fwPrivateFetch"}:
                        self.call(FETCH, [_value(arg, env) for arg in args])
                elif (fn := env.get(name)) is FETCH or isinstance(fn, _Helper):
                    self.call(fn, [_value(arg, env) for arg in args])
            if any(isinstance(part, _Group) for part in word.body):
                self.walk(word.body, {**env, **bodies.get(i, {})})


def _bound_fetch(expr):
    if expr[:5] == ["cfg", ".", "fetch", "|", "|"] and len(expr) == 6 and _is(expr[-1], "("):
        expr = expr[-1].body
        if expr[:4] == ["typeof", "fetch", "=", "="] and expr[-2:] == [":", "null"]:
            expr = expr[expr.index("?")+1:-2] if "?" in expr else []
        elif len(expr) >= 5 and expr[:2] == ["typeof", "root"] and "?" in expr:
            branch = expr[expr.index("?")+1:]
            branch = branch[:branch.index(":")] if ":" in branch else branch
            return (len(branch) == 6 and branch[:5] == ["root", ".", "fwPrivateFetch", ".", "bind"]
                    and _is(branch[-1], "(") and branch[-1].body == ["root"])
        else:
            return False
    return (len(expr) == 4 and expr[:3] == ["fetch", ".", "bind"] and _is(expr[-1], "(")
            and expr[-1].body == ["globalThis"])


def _route_callback(body):
    return (len(body) == 4 and _is(body[0], "(") and body[1:3] == ["=", ">"] and _is(body[-1], "{")
            and len(body[0].body) == 1 and _is(body[0].body[0], "{")
            and body[0].body[0].body == ["V1_ROUTES"])


def web_callers(page, scripts, web=WEB):
    """Scan the catalog's script blocks independently, adding only a linked auth gate."""
    auth = PageScripts(page)
    blocks = list(scripts)
    if auth.linked and (web / AUTH).is_file():
        blocks.append((web / AUTH).read_text(encoding="utf-8"))
    generated = web / ROUTES
    tables = _generated(generated.read_text(encoding="utf-8")) if generated.is_file() else ({}, {})
    scan = _Scan(tables, ROUTES)
    for block in blocks:
        if any(key in block for key in ("/api/", "/v1/", "V1_ROUTES", "fwPrivateFetch")):
            scan.walk(_parse(block), {"fetch": FETCH, "fwPanelRead": FETCH, "fwPrivateFetch": FETCH})
    return scan.paths


def peer_callers(owner, transport):
    """Trace owner actions to direct route arguments in the peer transport."""
    change = re.search(r"(?ms)^pub\(super\) fn change\(.*?^}", owner)
    if not change or not re.search(r'\("POST",\s*None\)\s*=>\s*change\(', owner):
        return set()
    targets = set(re.findall(r"\btailnet_dispatch::(\w+)\s*\(", change[0]))
    paths = set()
    for function in re.finditer(r"(?ms)^pub\(crate\) fn (\w+)\(.*?^}", transport):
        if function[1] in targets:
            paths.update(re.findall(
                r'\brequest\(\s*store,\s*endpoint,\s*"(/v1/[\w/-]+)(?:\?[^"]*)?"\s*,',
                function[0]))
    return paths


def deadline_callers(source):
    """Trace a fallible Rust path builder into the native transport in its own function."""
    if "exchange_with_stage_deadline(" not in source:
        return set()
    constants = dict(re.findall(r'(?m)^const (\w+): &str = "(' + ROUTE.pattern + r'(?:\{id\})?)";', source))
    bodies = dict(re.findall(r"(?ms)^(?:pub(?:\(crate\))?\s+)?fn (\w+)\([^)]*\)[^{]*\{(.*?)^}", source))
    exchange = r'\bexchange_with_stage_deadline\(\s*\w+,\s*"(?:GET|POST|PATCH|DELETE|PUT)",\s*&(\w+)\s*,'
    paths = set()
    for body in bodies.values():
        for call in re.finditer(exchange, body):
            # Only follow a direct binding, with no intervening statements or shadowing.
            bind = re.search(r'\blet ' + call[1] + r' = (\w+)\([^;]*\)\?;\s*(?:let \w+ = )?$', body[:call.start()])
            if not bind:
                continue
            builder = bodies.get(bind[1], "")
            for name in re.findall(r'\bOk\((\w+)\.replace\("\{id\}",\s*\w+\)\)', builder):
                route = constants.get(name, "")
                if route.endswith("/{id}"):
                    paths.add(route.removesuffix("{id}"))
            for var, name in re.findall(r'\blet (\w+) = format!\("\{(\w+)\}\?[^"]*"\);', builder):
                route = constants.get(name)
                if route and "{" not in route and re.search(r'\bOk\(' + var + r'\)', builder):
                    paths.add(route)
    return paths


def desktop_callers(graph):
    """Both the import and generated implementation must be in the mounted graph."""
    paths = set()
    for file, source in graph.items():
        if CLIENT not in source or ("V1_CLIENT" not in source and "V1_ROUTES" not in source):
            continue
        for module in ("./" + CLIENT, "../" + CLIENT):
            generated = (file.parent / module).with_suffix(".ts").resolve()
            if generated not in graph or generated == file:
                continue
            browser = (file.parent.parent / (TRANSPORT + ".ts")).resolve()
            scan = _Scan(_generated(graph[generated]), module)
            exports = {"fetch": FETCH}
            scan.bind(_parse(graph.get(browser, "")), exports)
            scan.browser = exports.get("browserDaemonFetchJson")
            scan.walk(_parse(source), {"fetch": FETCH})
            paths.update(scan.paths)
    return paths


def mobile_callers(graph):
    """Routes the Expo app requests through a daemon-client method that another mounted file calls."""
    client = next((file for file in graph if file.name == "daemonClient.ts"), None)
    routes = next((source for file, source in graph.items() if file.as_posix().endswith(CLIENT + ".ts")), "")
    paths = dict(re.findall(r'^  (\w+): "(' + ROUTE.pattern + r')",$', routes, re.M))
    method = r"\b(\w+): \([^)]*\) =>\s*V1_CLIENT\.(\w+)\(\s*\([^)]*\) => request\("
    return {
        paths[operation] for name, operation in re.findall(method, graph.get(client, ""))
        if operation in paths and any(
            re.search(rf"\.{name}\(", source) for file, source in graph.items() if file != client)
    }
