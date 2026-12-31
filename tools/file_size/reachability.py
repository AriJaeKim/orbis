"""Transitive production closure. No code from a candidate is imported or executed."""
import heapq
from posixpath import basename, dirname

from . import reachability_rs as rust, vendored
from .classify import classify
from .constants import JS, WORKFLOWS, require
from .git_io import count, decode


class Graph:
    def __init__(self, tree, policy):
        self.cache = getattr(tree, "cache", None)
        self.entries = tree.entries
        self.policy = policy
        self.blobs = tree.blobs
        self.roots, self.builds, cargo = rust.targets(self.blobs)
        self.rust_sources = {}
        tests = set()
        for name in self.blobs:
            if not name.endswith(".rs"):
                continue
            text = self.fact(name, "rust", lambda: rust.clean(decode(self.blobs[name])))
            declarations = self.fact(name, ("modules", name in self.roots),
                                     lambda: tuple(rust.modules(name, text, self.roots)))
            self.rust_sources[name] = text, declarations
            for test, candidates in declarations:
                if test:
                    tests.update(p for p in candidates if p in self.blobs)
        self.vendored = vendored.verify(tree, policy)
        self.caps, self.code, self.pending = classify(tree, policy, tests, self.vendored)
        # Stable traversal also makes the first diagnostic independent of set order.
        self.queue = list(self.pending)
        heapq.heapify(self.queue)
        self.directories = set()
        for name in self.blobs:
            while "/" in name:
                name = dirname(name)
                self.directories.add(name)
        self.seen = set()
        self.scripts = set()
        self.aliases = {}
        self.importmaps = {}
        self.document_bases = {}
        self.worker_bases = {}
        self.deferred_worker_imports = set()
        self.unresolved_workers = set()
        self.python_roots = {}
        self.source = "manifest"
        for name in sorted(cargo):
            self.promote(name)

    def enqueue(self, name):
        if name not in self.pending:
            self.pending.add(name)
            heapq.heappush(self.queue, name)

    def fact(self, name, key, parse):
        if self.cache is None:
            return parse()
        facts = self.cache.for_blob(name, self.entries[name][1])
        if key not in facts:
            facts[key] = parse()
        return facts[key]

    def visit(self, resolve, *args, **kwargs):
        resolve(self, *args, **kwargs)

    def scan(self, name, parser, *args, context=(), **kwargs):
        if self.cache is None:
            parser(self, name, *args, **kwargs)
        else:
            self.cache.scan(self, name, parser, context, args, kwargs)

    def promote(self, name, data=(), *, python_roots=None):
        require(name in self.blobs, f"{self.source}: missing {name}")
        if data and name.endswith(data):
            return
        require(name in self.code, f"{self.source}: executable non-code {name}")
        if python_roots:
            known = self.python_roots.setdefault(name, set())
            if not python_roots <= known:
                known.update(python_roots)
                self.enqueue(name)
        if name not in self.seen:
            self.enqueue(name)

    def resolve(self, candidates, data=(), *, python_roots=None):
        hits = {p for p in candidates if p in self.blobs}
        require(hits, f"{self.source}: unresolved {candidates[:2]}")
        for hit in sorted(hits):
            self.promote(hit, data, python_roots=python_roots)

    def dynamic(self, action, *, environment_digest=None):
        mapping = self.policy["dynamic_loads"].get(self.source)
        error = f"{self.source}: unmapped dynamic {action}"
        require(mapping is not None, error)
        # Environment exceptions and general dynamic loads are disjoint.
        if action in {"environment preload", "child_process environment preload", "GITHUB_ENV write", "shell eval"}:
            pins = mapping.get("environment_sha256")
            require(environment_digest is not None and isinstance(pins, list) and environment_digest in pins, error)
        else:
            require("environment_sha256" not in mapping, error)
        for target in mapping["targets"]:
            self.promote(target)

    def walk(self):
        from . import reachability_js as js, reachability_py as py, reachability_shell as shell

        for name in sorted(self.code):
            if name.endswith(".html"):
                js.Page(self, name, maps_only=True).parse(decode(self.blobs[name]))
        for name in sorted(self.blobs):
            self.source = name
            if basename(name) in {"package.json", "tauri.conf.json", "tsconfig.json"}:
                js.manifest(self, name, decode(self.blobs[name]))
            if basename(name).startswith("vite.config.") and name.endswith(JS):
                js.vite(self, name, decode(self.blobs[name]))
        while self.queue or self.deferred_worker_imports:
            if not self.queue:
                # Only fall back to the script directory after all workers have been discovered.
                for name in self.deferred_worker_imports - self.worker_bases.keys():
                    self.worker_bases[name] = {dirname(name)}
                    self.enqueue(name)
                self.deferred_worker_imports.clear()
                continue
            name = self.source = heapq.heappop(self.queue)
            self.pending.remove(name)
            self.seen.add(name)
            if name not in self.vendored:
                self.caps[name] = self.code[name]
            if name.endswith(".rs"):
                build = name in self.builds or name == "build.rs"
                self.scan(name, rust.scan, *self.rust_sources[name], build,
                          context=(name in self.roots, build))
                continue
            source = decode(self.blobs[name])
            if name.endswith(".py"):
                roots = self.python_roots.get(name, set()).copy()
                self.scan(name, py.scan, source, inherited=roots, context=frozenset(roots))
            elif name.endswith(".html"):
                js.Page(self, name).parse(source)
            elif name.endswith(JS + (".css",)):
                self.scan(name, js.scan, source)
            elif name.endswith((".sh", *shell.BATCH, ".ps1")):
                self.scan(name, shell.scan, source, dirname(name) or ".")
            elif name.startswith(WORKFLOWS) and name.endswith((".yml", ".yaml")):
                self.scan(name, shell.workflow, source)
        # Modules may be visited before their importing documents are known.
        if self.unresolved_workers:
            name, _, spec, *_ = min(self.unresolved_workers)
            raise ValueError(f"{name}: unresolved worker {spec}")
        self.lines = {p: self.fact(p, "lines", lambda: count(decode(self.blobs[p]))) for p in self.caps}
        return self
