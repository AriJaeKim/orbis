"""Static dispatch shared by the daemon atlas and OpenAPI conformance checks."""
import re

ROUTE = r"/(?:api|v1)/[a-z0-9_/-]+"


def code(text):
    # Anchor comment starts so string literals such as image/* cannot swallow scripts.
    return re.sub(r"(?ms)(?<!\S)(?:/\*.*?\*/|//[^\n]*)", "", text)


def rust(path, ancestors=()):
    source = re.split(r"(?m)^(?:pub\(crate\) )?mod tests\s*\{", path.read_text(encoding="utf-8"), maxsplit=1)[0]
    # Some crates put test-only functions or differently named test modules inline.
    source = re.sub(r"(?ms)^#\[cfg\(test\)\]\s*(?:#\[[^\n]+\]\s*)*(?:pub )?(?:fn|mod) \w+[^\n]*?\{.*?^}",
                    "", source)
    # Module-scope literal includes share their caller's Rust namespace.
    # Only follow relative source paths, never generated or interpolated input.
    def expand(match):
        nested = path.parent / match[1]
        if nested in ancestors or nested == path:
            raise ValueError(f"recursive Rust source inclusion at {nested}")
        return rust(nested, (*ancestors, path))

    return re.sub(r'(?m)^include!\("((?:\w+/)*\w+\.rs)"\);', expand, code(source))


def route_constants(root, http):
    """Index file modules by Rust path and bind names visible in http.rs."""
    constants = {}
    token_re = re.compile(
        r'\bconst\s+(\w+):\s*&str\s*=\s*"(' + ROUTE + r'|/[a-z-]+)"'
        r'|\bmod\s+(\w+)\s*\{'
        r'|r(?P<raw_hashes>#*)"[\s\S]*?"(?P=raw_hashes)'
        r'|"(?:\\.|[^"\\])*"'
        r"|'(?:\\.|[^'\\])'"
        r'|(\{)|(\})'
    )
    for file in root.rglob("*.rs"):
        module = file.relative_to(root).with_suffix("").parts
        if "tests" in module or module[-1].endswith("_tests"):
            continue
        if module[-1] in {"mod", "lib", "main"}:
            module = module[:-1]
        source = http if file == root / "http.rs" else rust(file)
        if "const " not in source or "&str" not in source:
            continue
        depth = 0
        inline_mods = []
        for match in token_re.finditer(source):
            name, path, mod_name, _raw_hashes, open_brace, close_brace = match.groups()
            if name is not None:
                qualified = "::".join(("crate", *module, *(m for m, _ in inline_mods), name))
                if constants.setdefault(qualified, path) != path:
                    raise ValueError(f"Ambiguous route constant {qualified}")
            elif mod_name is not None:
                depth += 1
                inline_mods.append((mod_name, depth))
            elif open_brace is not None:
                depth += 1
            elif close_brace is not None:
                if inline_mods and inline_mods[-1][1] == depth:
                    inline_mods.pop()
                depth = max(0, depth - 1)

    # Re-exports from sibling files in a directory module.
    for file in root.rglob("mod.rs"):
        scope = "::".join(("crate", *file.parent.relative_to(root).parts))
        for module, names in re.findall(r"pub use (\w+)::\{([^}]+)\};", rust(file)):
            for name in re.findall(r"\w+", names):
                key = f"{scope}::{module}::{name}"
                if key in constants:
                    constants[f"{scope}::{name}"] = constants[key]

    if "pub use fw_http_proto::*;" in http:
        proto = root.parents[1] / "fw-http-proto/src/lib.rs"
        for name, path in re.findall(r'pub const (\w+):\s*&str\s*=\s*"(' + ROUTE + ')"', rust(proto)):
            constants[name] = path

    # Follow direct and grouped crate imports, including nested groups and aliases.
    for group in re.findall(r"(?m)^use crate::([^;]+);", http):
        scope = ["crate"]
        for token in re.findall(r"[\w:]+::\{|\}|[\w:]+(?:\s+as\s+\w+)?", group):
            if token.endswith("::{"):
                scope.append(token[:-3])
            elif token == "}":
                scope.pop()
            else:
                name, _, alias = " ".join(token.split()).partition(" as ")
                qualified = "::".join((*scope, name))
                if qualified in constants:
                    constants[alias or name.split("::")[-1]] = constants[qualified]
    return constants


def method_policy(http):
    """Read the explicit allow-list. Unknown arm shapes fail closed."""
    allowed = http.split("fn method_allowed(", 1)[1].split("\n}", 1)[0]
    methods = {}
    body = allowed.split("{", 1)[1]
    if "match " in body:
        body = body.split("match ", 1)[1].split("{", 1)[1]
    arm_re = re.compile(
        r"((?:Resource::\w+(?:\([^)]*\))?\s*\|\s*)*Resource::\w+(?:\([^)]*\))?)"
        r'\s*=>\s*(?:\{\s*)?(matches!\(method,\s*"[A-Z]+"(?:\s*\|\s*"[A-Z]+")*\s*\)|method == "[A-Z]+")'
        r"\s*(?:\}\s*)?$"
    )
    # Split only top-level match arms (depth 0) so nested match/if expressions fail closed.
    arm_chunks, buf, depth = [], [], 0
    for i, ch in enumerate(body):
        if ch in "{([":
            depth += 1
            buf.append(ch)
        elif ch in "})]":
            if depth == 0:
                break
            depth -= 1
            buf.append(ch)
            if ch == "}" and depth == 0 and "=>" in "".join(buf):
                rest = body[i + 1:].lstrip()
                if rest.startswith("Resource::") or rest.startswith("_") or rest.startswith("}"):
                    arm_chunks.append("".join(buf).strip())
                    buf = []
        elif ch == "," and depth == 0:
            arm_chunks.append("".join(buf).strip())
            buf = []
        else:
            buf.append(ch)
    if "".join(buf).strip():
        arm_chunks.append("".join(buf).strip())
    for chunk in arm_chunks:
        matched = arm_re.fullmatch(chunk)
        if not matched:
            continue
        variants, expression = matched.groups()
        for variant in re.findall(r"Resource::(\w+)", variants):
            methods[variant] = re.findall(r'"([A-Z]+)"', expression)

    return methods


def _static_resource_arms(dispatch, constants):
    pattern = rf"(?m)^[ \t]+({KEY}(?:\s*\|\s*{KEY})*)\s*=>\s*\{{?\s*Some\(Resource::(\w+)\)"
    for alternatives, variant in re.findall(pattern, dispatch):
        for name in re.split(r"\s*\|\s*", alternatives):
            path = value(name, constants)
            if path:
                yield path, variant


def resource_aliases(root, http):
    """Derive same-Resource static route alias groups from resource_lookup.rs."""
    if "fn resource(" not in http:
        return {}
    constants = route_constants(root, http)
    dispatch = http.split("fn resource(", 1)[1].split("\n}", 1)[0]
    grouped = {}
    for path, variant in _static_resource_arms(dispatch, constants):
        if path.startswith(("/v1/", "/api/")):
            bucket = grouped.setdefault(variant, [])
            if path not in bucket:
                bucket.append(path)
    return {variant: tuple(sorted(paths)) for variant, paths in sorted(grouped.items()) if len(paths) > 1}


def uncalled_resource_aliases(aliases, registered, called):
    """Report uncalled routes that share a Resource variant with a called route."""
    pairs = []
    for paths in aliases.values():
        reg = [p for p in paths if p in registered]
        live = [p for p in reg if p in called]
        if live:
            pairs.extend((path, live[0]) for path in reg if path not in called)
    return sorted(pairs)


def dispatched_operations(http, constants):
    dispatch = http.split("fn resource(", 1)[1].split("\n}", 1)[0]
    methods = method_policy(http)
    operations = set()
    for path, variant in _static_resource_arms(dispatch, constants):
        operations.update((method, path) for method in methods.get(variant, ()))
    # A decision path requires exactly one nonempty segment between its collection and suffix.
    parameterized = (
        r"if let Some\(id\) = path.strip_prefix\(([\w:]+)\)"
        r"\s*.and_then\(\|s\| s.strip_prefix\('/'\)\).and_then\(\|s\| s.strip_suffix\(\"(/[a-z-]+)\"\)\)"
        r"\s*.filter\(\|s\| !s.is_empty\(\) && !s.contains\('/'\)\)\s*\{"
        r"\s*return Some\(Resource::(\w+)\(id\)\);"
    )
    for collection, suffix, variant in re.findall(parameterized, dispatch):
        if collection in constants:
            operations.update((method, constants[collection] + "/{id}" + suffix)
                              for method in methods.get(variant, ()))
    # Static equality branches in the fallback arm bypass the main match table.
    equality = r'path == "(' + ROUTE + r')"'
    fallback = (
        r'if (path == "' + ROUTE + r'"(?:\s*\|\|\s*path == "' + ROUTE + r'")*)'
        r'\s*\{\s*return Some\(Resource::(\w+)\);\s*\}'
    )
    for condition, variant in re.findall(fallback, dispatch):
        for path in re.findall(equality, condition):
            operations.update((method, path) for method in methods.get(variant, ()))
    operations.update(item_operations(dispatch, constants, methods))
    return operations


def auth_operations(http, auth, constants):
    """Auth is dispatched before resource(). Require routing, preflight and a handler."""
    if not re.search(r"if auth::is_route\(head\.path\)\s*\{\s*return auth::respond\(", http):
        return set()
    def body(name):
        return auth.partition(f"fn {name}(")[2].partition("\n}")[0]

    routes = re.search(r"matches!\(path, ([\w |]+)\)", body("is_route"))
    rule = re.search(
        r'let expected = if matches!\(head.path, ([\w |]+)\) \{ "([A-Z]+)" \} '
        r'else \{ "([A-Z]+)" \};\s*if head.method != expected \{\s*return Err\(', body("preflight"))
    respond = body("respond")
    if not routes or not rule or "if let Err(e) = preflight(&head)" not in respond or "handle(&head," not in respond:
        return set()
    allowed = set(re.findall(r"\w+", routes[1]))
    first = set(re.findall(r"\w+", rule[1]))
    handlers = set(re.findall(r"(?m)^\s*(\w+) => \{", body("handle")))
    handlers |= set(re.findall(r"if head\.path == (\w+) \{[^{}]*\{[^{}]*\};\s*init::respond\(&head,", respond))
    operations = set()
    for name, alias in re.findall(r"(AUTH_\w+) as (\w+)", auth):
        path = constants.get("crate::http::" + name)
        if path and alias in allowed & handlers:
            operations.add((rule[2] if alias in first else rule[3], path))
    return operations


KEY = r'(?:"/[^"]+"|[\w:]+)'


def value(token, constants):
    if token.startswith('"'):
        return token.strip('"')
    return constants.get(token) or constants.get("crate::http::" + token.removeprefix("self::"))


def item_operations(dispatch, constants, methods):
    """Follow a path prefix through its own action branches and item fallback."""
    pattern = rf'(?ms)^( +)if let Some\((\w+)\) = path\.strip_prefix\(({KEY})\) \{{(.*?)^\1\}}'
    for _, param, key, block in re.findall(pattern, dispatch):
        base = value(key, constants)
        if not base or not re.fullmatch(ROUTE, base):
            continue
        item = base + "{id}"
        for suffix, variant in re.findall(
                rf'let Some\(\(project_id, id\)\) = {param}\.split_once\("(/[\w-]+/)"\)'
                r"[^{}]*\{\s*return Some\(Resource::(\w+)\(project_id, id\)\);", block):
            for verb in methods.get(variant, ()):
                yield verb, base + "{project_id}" + suffix + "{id}"
        # Each action binds its own id. A plain item instead consumes the original remainder.
        for token, variant, binding in re.findall(rf'strip_suffix\(({KEY})\)[^{{]*\{{[^}}]*?Resource::(\w+)\((\w+)', block):
            suffix = value(token, constants)
            if nested := re.search(rf'strip_suffix\({re.escape(token)}\)[^{{]*\{{\s*let .*?split_once\("([^"]+)"\)', block):
                suffix = nested[1] + "{run}" + suffix
            for verb in methods[variant]:
                yield verb, (base + "{project_id}" if binding == "project_id" else item) + suffix
        for variant in re.findall(rf'Resource::(\w+)\({param}\)', block):
            for verb in methods[variant]:
                yield verb, item
        for literal, variant in re.findall(rf'if {param} == "([\w-]+)" \{{\s*return Some\(Resource::(\w+)\)', block):
            for verb in methods[variant]:
                yield verb, base + literal
        # The T3 mount uses a match on strip_suffix rather than an if-let.
        if match := re.search(r'match rest.strip_suffix\("([^"]+)"\).*?=> Resource::(\w+)\(id\),\s*'
                              r'_ => Resource::(\w+)\(.*?Thread\(rest\)', block, re.S):
            for path, variant in ((item + match[1], match[2]), (item, match[3])):
                for verb in methods.get(variant, ()):
                    yield verb, path

    guards = [
        (r'path.strip_prefix\("([^"]+)"\).and_then\(\|s\| s.strip_suffix\("([^"]+)"\)\)'
         r'[^{]*?=> Some\(Resource::(\w+)\)', "{0}{{id}}{1}"),
        (r'p.starts_with\("([^"]+/)"\) => Some\(Resource::(\w+)\)', "{0}{{id}}"),
        (r'"([^"]+)" => Some\(Resource::(\w+)\(crate::t3_chat::Target::Outputs', "{0}"),
    ]
    for pattern, template in guards:
        for *parts, variant in re.findall(pattern, dispatch):
            for verb in methods.get(variant, ()):
                yield verb, template.format(*parts)
    if match := re.search(r'let rest = path.strip_prefix\("([^"]+)"\)\?;\s*let \(id, action\) = rest.split_once\(\'/\'\)'
                          r'[^;]*;\s*let resource = match action \{(.*?)\};', dispatch, re.S):
        for action, variant in re.findall(r'(None|Some\("[\w-]+"\)) => Resource::(\w+)\(id\)', match[2]):
            suffix = "" if action == "None" else "/" + action[6:-2]
            for verb in methods.get(variant, ()):
                yield verb, match[1] + "{id}" + suffix
    for base, variant in re.findall(r'let id = path.strip_prefix\("([^"]+/)"\)\?;\s*'
                                    r'[\w:]+valid_id\(id\).then_some\(Resource::(\w+)\(id\)\)', dispatch):
        for verb in methods.get(variant, ()):
            yield verb, base + "{id}"


def helper_policy(source, name):
    """Resolve helper enum variants to their Allow strings, including grouped arms."""
    strings = dict(re.findall(r'const (\w+): &str = "([^"]+)";', source))
    body = source.split(f"fn {name}(", 1)[1].split("\n    }", 1)[0]
    policy = {}
    for keys, token in re.findall(r'((?:Self::\w+(?:\(_\))?|_)(?:\s*\|\s*(?:Self::\w+(?:\(_\))?|_))*) => ("[A-Z, ]+"|\w+)', body):
        for key in re.findall(r'Self::(\w+)', keys) or ["_"]:
            policy[key] = strings.get(token, token.strip('"')).split(", ")
    return policy


def t3_message_operations(root, dispatch, http, mounted):
    # The T3 read mount delegates a second path split to the history parser.
    mount = re.search(
        r'if let Some\(rest\) = path\.strip_prefix\("([^"]+/)"\) \{[^}]+'
        r'Resource::T3Read\(crate::t3_chat::Target::Thread\(rest\)\)', dispatch)
    if mount and ("GET", mount[1] + "{id}") in mounted and "crate::t3_chat::respond(" in http:
        chat = rust(root / "t3_chat.rs")
        if "history::Request::parse(target, head)" in chat:
            history = rust(root / "t3_chat/history.rs")
            nested = re.search(
                r'Target::Thread\(rest\) => \{\s*let \(raw, message\) = match rest\.split_once\("(/[\w-]+/)"\)'
                r' \{\s*Some\(\(id, msg\)\) if head\.method != "POST" => \(id, Some\(msg\)\)', history)
            if nested and "return Ok(Self::Message(id, mid))" in history:
                yield "GET", mount[1] + "{id}" + nested[1] + "{message_id}"


def helper_operations(root, dispatch, constants):
    """Only include helper parsers mounted by resource()."""
    if "DesktopRoute::resolve(path)" in dispatch and "Resource::Desktop(" in dispatch:
        desktop = rust(root / "web_host_routes/desktop_settings.rs")
        policy = helper_policy(desktop, "methods")
        resolve = desktop.split("fn resolve(", 1)[1].split("\n    }", 1)[0]
        for path, key in re.findall(r'"(' + ROUTE + r')" => Self::(\w+)', resolve):
            for verb in policy.get(key, policy["_"]):
                yield verb, path
        for prefix, suffix, key in re.findall(r'strip_prefix\("([^"]+)"\)\?\s*\.strip_suffix\("([^"]+)"\)'
                                               r'.*?Self::(\w+)\(id\)', resolve, re.S):
            for verb in policy.get(key, policy["_"]):
                yield verb, prefix + "{id}" + suffix
    if "review_process_routes::Target::parse(path)" in dispatch:
        source = rust(root / "review_process_routes.rs")
        policy = helper_policy(source, "allowed_methods")
        for key, variant in re.findall(r'([\w:]+) => Some\(Self::(\w+)\)', source):
            for verb in policy[variant]:
                yield verb, constants["crate::review_process_routes::" + key]
        for key, variant in re.findall(r'path.strip_prefix\(([\w:]+)\).*?Self::(\w+)\(id\)', source, re.S):
            for verb in policy[variant]:
                yield verb, constants["crate::review_process_routes::" + key] + "{id}"
    if "Resource::ModelDrift(" in dispatch:
        policy = helper_policy(rust(root / "model_drift/routes.rs"), "allow")
        for key, variant in re.findall(r'([\w:]+) => Some\(Resource::ModelDrift\(\s*[\w:]+::DriftRoute::(\w+)', dispatch):
            for verb in policy[variant]:
                yield verb, constants[key]
    if "Resource::Experiments" in dispatch:
        source = rust(root / "experiment_routes.rs")
        policy = helper_policy(source, "allow")
        for key, variant in re.findall(r'(\w+) => Some\(Resource::Experiments\(ExperimentRoute::(\w+)', dispatch):
            for verb in policy[variant]:
                yield verb, constants[key]
        if prefix := re.search(r'ExperimentRoute::item\(p.strip_prefix\((\w+)\)', dispatch):
            item = constants[prefix[1]] + "{id}"
            for verb in policy["Item"]:
                yield verb, item
            for key, variant in re.findall(r'rest.strip_suffix\((\w+)\).*?Self::(\w+)\(id\)', source, re.S):
                for verb in policy[variant]:
                    yield verb, item + constants["crate::experiment_routes::" + key]
    if "misc_routes::DeliveryRoute::parse(path)" in dispatch and "Resource::Deliveries(" in dispatch:
        source = rust(root / "http/misc_routes/deliveries.rs")
        contract = rust(root.parent.parent / "fw-contract/src/delivery.rs")
        paths = dict(re.findall(r'pub const (\w+): &str = "([^"]+)";', contract))
        policy = helper_policy(source, "allow")
        for key, variant in re.findall(r"(\w+) => return Some\(Self::(\w+)\)", source):
            for verb in policy[variant]:
                yield verb, paths[key]
        for action, variant in re.findall(r'"([\w-]+)" => Some\(Self::(\w+)\(id\)\)', source):
            for verb in policy[variant]:
                yield verb, paths["DELIVERIES"] + "/{id}/" + action
    if "updater_restart_routes::RestartRoute::from_path(path)" in dispatch:
        source = rust(root / "updater_restart_routes.rs")
        verb = re.search(r'head\.method != "(\w+)"', source)[1]
        for key in re.findall(r"(\w+_PATH) => Self::\w+,", source):
            yield verb, constants["crate::updater_restart_routes::" + key]
    if "cores::suffix(p)" in dispatch:
        source = rust(root / "cores.rs")
        prefix = re.search(r'path.strip_prefix\("([^"]+)"\)', source)[1]
        body = source.split("fn respond(", 1)[1].split("\n}", 1)[0]
        for verb, name in re.findall(r'h.method == "(\w+)" && path == "([\w-]+)"', body):
            yield verb, prefix + "/" + name
        for verb in re.findall(r'(?:h.method == )?"(\w+)" (?:&&|if) path.is_empty\(\)', body):
            yield verb, prefix
        for verb in re.findall(r'"(\w+)" if path == id', body):
            yield verb, prefix + "/{id}"
        if 'h.method == "DELETE"' in body:
            yield "DELETE", prefix + "/{id}"
        suffix = re.search(r'path.strip_suffix\("([^"]+)"\)', body)[1]
        for verb in re.findall(r'"(\w+)" if path != id', body):
            yield verb, prefix + "/{id}" + suffix


def contract_operations(root, http):
    """Browser pairing, readiness and onboarding paths are declared once, in fw-contract."""
    if "OnboardingRoute::lookup(path)" in http and "Resource::Onboarding(" in http:
        paths = rust(root.parent.parent / "fw-contract/src/onboarding.rs")
        source = rust(root / "http/onboarding.rs").split("fn lookup(", 1)[1]
        reads = re.search(r'fn allow\(.*?Self::(\w+) => "GET, HEAD",\s*_ => "POST"', source, re.S)[1]
        for key, variant in re.findall(r"(ONBOARDING_\w+) => Some\(Self::(\w+)\)", source):
            yield ("GET" if variant == reads else "POST"), re.search(rf'const {key}: &str = "([^"]+)"', paths)[1]
    contract = root.parent.parent / "fw-contract/src/pairing.rs"
    if not contract.is_file():
        return
    paths = dict(re.findall(r'pub const (\w+): &str = "(' + ROUTE + r')";', rust(contract)))
    if "fw_contract::DOCTOR => Some(Resource::Doctor)" in http:
        yield "GET", paths["DOCTOR"]
    if "pairing_routes::is_route(" in http:
        for name, path in paths.items():
            if name.startswith("PAIRING_"):
                yield ("GET" if name == "PAIRING_SESSIONS" else "POST"), path


def backlog_lease_operations(root, dispatch, http):
    """Read the paths that the mounted backlog lease parser accepts."""
    if "crate::backlog::is_lease_path(path) => Some(Resource::BacklogLease)" not in dispatch:
        return
    source = rust(root / "backlog/distributed_claims.rs").split("fn parse_path(", 1)[1].split("\n}", 1)[0]
    prefix = re.search(r'path.strip_prefix\("([^"]+)"\)', source)[1]
    for verb in method_policy(http)["BacklogLease"]:
        for name in re.findall(r'"([a-z-]+)" => \(Op::\w+, None\)', source):
            yield verb, prefix + name
        for name in re.findall(r'"([a-z-]+)" => Op::\w+,', source):
            yield verb, prefix + "{id}/" + name


def operations(root, http):
    result = set()
    result.update(contract_operations(root, http))
    if "fn resource(" in http:
        constants = route_constants(root, http)
        dispatch = http.split("fn resource(", 1)[1].split("\\n}", 1)[0]
        result.update(dispatched_operations(http, constants))
        result.update(t3_message_operations(root, dispatch, http, result))
        result.update(helper_operations(root, dispatch, constants))
        result.update(backlog_lease_operations(root, dispatch, http))
        if "auth::is_route(" in http:
            result.update(auth_operations(http, rust(root / "http/auth.rs"), constants))
    if ".nest(" in http or ".route(" in http or ".merge(" in http:
        result.update(router_operations(http))
    if not result:
        raise ValueError("No daemon routes found. Check the HTTP dispatch entry points.")
    return {(method, path) for method, path in result
            if method != "HEAD" and path.startswith(("/v1/", "/api/"))}


def router_operations(source, entry="router"):
    """Expand literal Router chains, following only reachable helper functions."""
    def balanced(text, start, left, right):
        depth = 1
        for match in re.finditer(r'"(?:\\.|[^"\\])*"|[{}()]', text[start:]):
            token = match[0]
            depth += (token == left) - (token == right)
            if not depth:
                return text[start:start + match.start()]
        raise ValueError("Unclosed router expression")

    source = code(source)
    functions = {m[1]: balanced(source, m.end(), "{", "}")
                 for m in re.finditer(r'\bfn\s+(\w+)\s*\([^)]*\)\s*->\s*(?:\w+::)*Router[^{]*\{', source)}

    def walk(expr, prefix, stack):
        helper = re.fullmatch(r'(?:\w+::)*(\w+)\s*\([^()]*\)\s*,?', expr.strip())
        if helper and helper[1] != "new":
            name = helper[1]
            if name in stack or name not in functions:
                raise ValueError(f"Unresolved or recursive router helper: {name}")
            yield from walk(functions[name], prefix, stack | {name})
            return
        start = 0
        while match := re.search(r'\.(nest|route|merge)\s*\(', expr[start:]):
            start += match.end()
            args = balanced(expr, start, "(", ")")
            start += len(args) + 1
            if match[1] == "merge":
                yield from walk(args, prefix, stack)
                continue
            route = re.fullmatch(r'\s*"(/[^"]*)"\s*,\s*(.+)', args, re.S)
            if not route:
                raise ValueError(f"Unsupported {match[1]} arguments: {args}")
            path = prefix.rstrip("/") + route[1]
            if match[1] == "nest":
                yield from walk(route[2], path, stack)
            else:
                for method in re.findall(r'(?:^|\.|::)(get|post|put|patch|delete|options|head)\s*\(', route[2]):
                    yield method.upper(), path

    if entry not in functions:
        raise ValueError(f"Missing router entry point: {entry}")
    yield from walk(functions[entry], "", {entry})
