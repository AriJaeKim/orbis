"""Conservative JS/TS, Vite, Node and HTML dependency resolution."""
import json
import re
from html.parser import HTMLParser
from posixpath import basename, dirname

from .constants import JS, require
from .globs import matches, path
from .js_tokens import collection, group, literal, properties, tokens

PLATFORMS = ("", ".ios", ".android", ".native")
ENTRY_KEYS = {"main", "module", "exports", "bin", "browser"}


def strings(value):
    if isinstance(value, str):
        yield value
    elif isinstance(value, (dict, list)):
        for item in value.values() if isinstance(value, dict) else value:
            yield from strings(item)


def ancestors(folder):
    while folder:
        yield folder
        folder = dirname(folder)
    yield "."


def candidates_for(g, target, glob=False):
    if glob or "*" in target:
        return [p for p in g.blobs if matches(p, target)]
    candidates = [target]
    if target.endswith(".js"):
        candidates += [target.removesuffix(".js") + ext for ext in (".ts", ".tsx")]
    if target not in g.blobs:
        for prefix in (target, path(target, "index")):
            candidates.extend(prefix + platform + ext for platform in PLATFORMS for ext in JS)
    return candidates


def inherit_bases(g, registry, script, bases):
    if bases:
        known = registry.setdefault(script, set())
        if not known.issuperset(bases):
            known.update(bases)
            g.pending.add(script)


def resolve(g, target, data=(), glob=False, *, optional=False, bases=()):
    candidates = candidates_for(g, target, glob)
    # A different page may import the same file without the remap.
    if not optional or any(p in g.blobs for p in candidates):
        g.resolve(candidates, data)
        if doc_bases:
            for script in g.blobs.keys() & set(candidates):
                if script.endswith(JS):
                    known = g.document_bases.setdefault(script, set())
                    if not known.issuperset(doc_bases):
                        known.update(doc_bases)
                        g.enqueue(script)


def url_path(g, folder, spec):
    """Normalize a local URL while preserving its query and fragment for import maps."""
    pathname = spec.partition("?")[0].partition("#")[0]
    if pathname.startswith("/"):
        # A served site root owns absolute URLs, as a package root does.
        sites = g.policy.get("site_roots", ())
        folder = next((d for d in ancestors(folder)
                       if d in sites or path(d, "package.json") in g.blobs), ".")
    normalized = path("/", folder, pathname.lstrip("/"))
    if basename(pathname) in {"", ".", ".."} and normalized != "/":
        normalized += "/"
    return normalized + spec[len(pathname):]


def file_path(spec):
    # A leading # can be a package imports alias, not a fragment.
    return spec[:1] + spec[1:].partition("?")[0].partition("#")[0]


def dependency(g, name, spec, *, direct=False, data=(".json",), folder=None):
    if spec is None:
        g.dynamic("JS dependency")
        return
    if spec.startswith(("https:", "http:", "//", "data:", "blob:")):
        return
    doc_bases = {folder} if folder is not None else g.document_bases.get(name, ())
    bases = ((g.document_bases, doc_bases), (g.worker_bases, g.worker_bases.get(name)))
    folder = dirname(name) if folder is None else folder
    mapped_import = False
    if not direct:
        # An HTML import map follows the module graph across directories.
        # Conservatively include all matching maps, relative to their own HTML.
        for key, targets in g.importmaps.items():
            for base, target in targets:
                match, request = key, spec
                if key.startswith(("./", "../", "/")) and spec.startswith(("./", "../", "/")):
                    match = url_path(g, base, key)
                    # Absolute requests share the document's site root even
                    # when the importing module is inside a nested package.
                    request = url_path(g, base if spec.startswith("/") else folder, spec)
                if request == match or match.endswith("/") and request.startswith(match):
                    mapped_import = True
                    if not target.startswith(("http:", "https:", "//", "data:", "blob:")):
                        mapped = url_path(g, base, target + request[len(match):])
                        resolve(g, file_path(mapped).lstrip("/"), data, bases=bases)
    spec = file_path(spec)
    if spec.startswith("/"):
        resolve(g, url_path(g, folder, spec).lstrip("/"), data, optional=mapped_import, bases=bases)
    elif direct or spec.startswith("."):
        resolve(g, path(folder, spec), data, optional=mapped_import, bases=bases)
    else:
        for base in ancestors(folder):
            aliases = sorted(g.aliases.get(base, []),
                             key=lambda alias: ("*" in alias[0], -len(alias[0])))
            for key, targets, prefix in aliases:
                before, star, after = key.partition("*")
                if star and spec.startswith(before) and spec.endswith(after):
                    sub = spec[len(before):len(spec)-len(after)]
                elif spec == key or prefix and spec.startswith(key.rstrip("/") + "/"):
                    sub = spec[len(key):]
                else:
                    continue
                for target in targets:
                    mapped = target.replace("*", sub) if star else target + sub
                    if not mapped.startswith(("http:", "https:", "//")):
                        resolve(g, path(base, mapped), data, bases=bases)
                return
            if spec.startswith("#") and path(base, "package.json") in g.blobs:
                break
        require(mapped_import or not spec.startswith("#"), f"{name}: unresolved {spec}")


def manifest(g, name, source):
    from . import reachability_shell as shell

    base = dirname(name) or "."
    obj = json.loads(source)
    aliases = g.aliases.setdefault(base, [])
    if basename(name) == "tsconfig.json":
        opts = obj.get("compilerOptions", {})
        for key, values in opts.get("paths", {}).items():
            aliases.append((key, [path(opts.get("baseUrl", "."), v) for v in values], False))
    elif basename(name) == "package.json":
        for key, value in obj.get("imports", {}).items():
            targets = [v for v in strings(value) if v.startswith(".")]
            require(targets, f"{name}: unsupported imports target")
            aliases.append((key, targets, False))
        for key in ENTRY_KEYS:
            for target in strings(obj.get(key)):
                resolve(g, path(base, target))
        for script in ("build", *shell.INSTALL):
            shell.npm(g, base, script, required=False)
    else:
        build = obj.get("build", {})
        for key in ("beforeBuildCommand", "beforeDevCommand"):
            step = build.get(key)
            if step:
                cwd = dirname(base) or "."
                if isinstance(step, dict):
                    cwd = path(cwd, step.get("cwd", "."))
                    step = step["script"]
                shell.scan(g, name, step, cwd)


def vite_object(parts):
    """Return the opening brace of a literal default export or callback result."""
    try:
        start = next(i + 1 for i, word in enumerate(parts)
                     if word == "default" and parts[i-1:i] == ["export"])
        stop = len(parts) - int(parts[-1] == ";")
        if parts[start:start+2] == ["defineConfig", "("]:
            args, end = group(parts, start + 1)
            if end + 1 != stop or len(args) != 1:
                return None
            start += 2
            stop = start + len(args[0])
        if parts[start] == "async":
            start += 1
        if parts[start] == "(":
            _, end = group(parts, start)
        else:
            end = start
        if parts[end+1:end+3] == ["=", ">"]:
            start = end + 3
            if parts[start] == "{":
                _, end = group(parts, start)
                if end + 1 != stop or parts[start+1] != "return":
                    return None
                start += 2
                stop = end - int(parts[end-1] == ";")
        while parts[start] == "(":
            _, end = group(parts, start)
            if end + 1 != stop:
                return None
            start += 1
            stop -= 1
        if parts[start] == "{":
            fields, end = group(parts, start)
            if end + 1 == stop and all(field[1:2] == [":"] for field in fields):
                return start
    except (StopIteration, IndexError, ValueError):
        return None
    return None


def vite(g, name, source):
    parts = tokens(source)
    root = dirname(name) or "."
    start = vite_object(parts)
    if start is None:
        g.dynamic("Vite config")
        return
    _, end = group(parts, start)
    config = properties(parts[start:end+1])
    resolve_config = properties(config.get("resolve", ["{", "}"]), explicit=True)
    if resolve_config is None:
        g.dynamic("Vite config")
        return
    if "alias" in resolve_config:
        aliases = resolve_config["alias"]
        if aliases[0] == "[":
            entries = []
            for entry in collection(aliases):
                obj = properties(entry, explicit=True)
                if obj is None:
                    g.dynamic("Vite config")
                    return
                entries.append((literal(obj["find"]), obj["replacement"]))
        else:
            entries = properties(aliases).items()
        for key, expr in entries:
            target = static_path(expr)
            require(key and target, "non-literal Vite alias")
            g.aliases.setdefault(root, []).append((key, [target], True))
    options = config
    for key in ("build", "rollupOptions"):
        options = properties(options.get(key, ["{", "}"]), explicit=True)
        if options is None:
            g.dynamic("Vite config")
            return
    if "input" not in options:
        index = path(root, "index.html")
        if index in g.blobs:
            g.promote(index)
        return
    inputs = options["input"]
    if inputs[0] == "{":
        values = properties(inputs).values()
    elif inputs[0] == "[":
        values = collection(inputs)
    else:
        values = [inputs]
    for expr in values:
        target = static_path(expr)
        if not target:
            g.dynamic("Vite input")
        else:
            resolve(g, path(root, target))


def static_path(expr):
    if (expr[:2] == ["path", "."] and expr[2:3] in (["resolve"], ["join"])
            or expr[:2] in (["resolve", "("], ["join", "("])):
        args, end = group(expr, expr.index("("))
        if end == len(expr) - 1 and args[0] == ["__dirname"]:
            pieces = list(map(literal, args[1:]))
            if pieces and all(pieces):
                return path(*pieces)
    return literal(expr)


def worker(g, name, spec, cwd):
    # Worker strings use the document URL. Keep script-relative
    # candidates too, including bundler and import.meta.url forms.
    origin = cwd or dirname(name)
    folders = {origin} | g.document_bases.get(name, set())
    candidates = [candidate for folder in sorted(folders)
                  for candidate in local_candidates(g, folder, spec)]
    key = (name, origin, spec)
    if any(p in g.blobs for p in candidates):
        g.unresolved_workers.discard(key)
        g.resolve(candidates)
    else:
        g.unresolved_workers.add(key)


def javascript(g, name, source, cwd=None):
    from .node import processes

    ts = tokens(source)
    if basename(name).startswith("vite.config.") and "default" in ts:
        # Vitest-only setup functions can contain executable imports of test helpers.
        start = vite_object(ts)
        if start is not None:
            fields, end = group(ts, start)
            keep = [field for field in fields if (literal(field[:1]) or field[0]) != "test"]
            ts = ts[:start+1] + [t for field in keep for t in field + [","]] + ts[end:]
    processes(g, name, ts)
    for i, word in enumerate(ts):
        following = ts[i+1:i+6]
        if word in {"Worker", "SharedWorker"} and following[:1] == ["("]:
            args, _ = group(ts, i + 1)
            expr = args[0]
            module_url = False
            if expr[:3] == ["new", "URL", "("]:
                expr = group(expr, 2)[0][0]
            spec = literal(expr)
            if spec is None:
                g.dynamic("JS dependency")
            elif not re.match(r"^(?:[a-zA-Z][a-zA-Z0-9+.-]*:|//)", spec):
                g.visit(worker, name, spec, cwd)
        elif (word == "import" and following[:3] == [".", "meta", "."]
              and following[3:4] in (["glob"], ["globEager"])):
            args, _ = group(ts, i + 5)
            for expr in collection(args[0]) if args[0][0] == "[" else [args[0]]:
                spec = literal(expr)
                if spec and spec.startswith("!"):
                    continue
                g.visit(dependency, name, spec, data=(), folder=cwd)
        elif word in {"import", "require"} and following[:1] == ["("]:
            args, _ = group(ts, i + 1)
            g.visit(dependency, name, literal(args[0]), folder=cwd)
        elif word in {"import", "from"} and literal(following[:1]):
            g.visit(dependency, name, literal(following[:1]), folder=cwd)


def local_candidates(g, folder, spec):
    target = file_path(url_path(g, folder, spec)).lstrip("/")
    return candidates_for(g, target)


class Markup(HTMLParser):
    """Keep markup in source order. URL bases and script targets depend on the tree."""
    def parse(self, source):
        self.events = []
        self.feed(source)
        self.close()
        return self.events

    def handle_starttag(self, tag, attrs):
        self.events.append((Page.handle_starttag, tag, attrs))

    def handle_endtag(self, tag):
        self.events.append((Page.handle_endtag, tag))

    def handle_data(self, data):
        self.events.append((Page.handle_data, data))


class Page:
    def __init__(self, g, name, *, maps_only=False):
        self.g, self.name = g, name
        self.kind = None
        self.maps_only = maps_only
        self.folder = dirname(name) or "."
        self.has_base = False

    def parse(self, source):
        events = self.g.fact(self.name, "html", lambda: Markup().parse(source))
        for self.index, (callback, *args) in enumerate(events):
            callback(self, *args)

    def handle_starttag(self, tag, attrs):
        attr = dict(attrs)
        if tag == "base" and not self.has_base and attr.get("href"):
            self.has_base = True
            href = attr["href"]
            if not href.startswith(("https:", "http:", "//")):
                base = url_path(self.g, self.folder, href)
                self.folder = dirname(file_path(base)).lstrip("/") or "."
        if tag == "script":
            self.kind = attr.get("type", "")
            src = attr.get("src")
            if src and not src.startswith(("https:", "http:", "//", "data:", "blob:")):
                candidates = local_candidates(self.g, self.folder, src)
                if self.maps_only:
                    # A script can be scanned before any of its HTML pages.
                    for script in self.g.blobs.keys() & set(candidates):
                        self.g.document_bases.setdefault(script, set()).add(self.folder)
                else:
                    self.g.resolve(candidates)
        if self.maps_only:
            return
        if tag == "link" and ({"stylesheet", "modulepreload"} & set(attr.get("rel", "").split())
                              or attr.get("as") in {"script", "style"}):
            dependency(self.g, self.name, attr["href"], direct=True, data=(), folder=self.folder)

    def handle_endtag(self, tag):
        if tag == "script":
            self.kind = None

    def handle_data(self, data):
        if self.maps_only:
            if self.kind == "importmap":
                mapping = self.g.fact(self.name, ("importmap", self.index), lambda: json.loads(data))
                for entries in (mapping.get("imports", {}), *mapping.get("scopes", {}).values()):
                    for key, target in entries.items():
                        self.g.importmaps.setdefault(key, []).append((self.folder, target))
        elif self.kind in {"", "module", "text/javascript", "application/javascript"}:
            self.g.scan(self.name, javascript, data, self.folder, context=(self.index, self.folder))


def scan(g, name, source):
    if name.endswith(".css"):
        source = re.sub(r"/\*.*?\*/", "", source, flags=re.S)
        for target in re.findall(r"""@import\s+(?:url\(\s*)?['"]?([^'"\s);]+)""", source):
            g.visit(dependency, name, target, direct=True, data=())
    else:
        javascript(g, name, source)
