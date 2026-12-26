"""Transitive production closure. No code from a candidate is imported or executed."""
from posixpath import basename, dirname

from . import reachability_rs as rust, vendored
from .classify import classify
from .constants import JS, WORKFLOWS, require
from .git_io import count, decode


class Graph:
    def __init__(self, tree, policy):
        self.policy = policy
        self.blobs = tree.blobs
        self.roots, self.builds, cargo = rust.targets(self.blobs)
        tests = rust.test_modules(self.blobs, self.roots)
        self.vendored = vendored.verify(tree, policy)
        self.caps, self.code, self.pending = classify(tree, policy, tests, self.vendored)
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
        for name in cargo:
            self.promote(name)

    def promote(self, name, data=(), *, python_roots=None):
        require(name in self.blobs, f"{self.source}: missing {name}")
        if data and name.endswith(data):
            return
        require(name in self.code, f"{self.source}: executable non-code {name}")
        if python_roots:
            known = self.python_roots.setdefault(name, set())
            if not python_roots <= known:
                known.update(python_roots)
                self.pending.add(name)
        if name not in self.seen:
            self.pending.add(name)

    def resolve(self, candidates, data=(), *, python_roots=None):
        hits = set(candidates).intersection(self.blobs)
        require(hits, f"{self.source}: unresolved {candidates[:2]}")
        for hit in hits:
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
        while self.pending or self.deferred_worker_imports:
            if not self.pending:
                # Only standalone classic scripts need a script-relative fallback.
                # A worker may have reached a previously scanned helper in the meantime.
                for name in self.deferred_worker_imports - self.worker_bases.keys():
                    self.worker_bases[name] = {dirname(name)}
                    self.pending.add(name)
                self.deferred_worker_imports.clear()
                continue
            name = self.source = self.pending.pop()
            self.seen.add(name)
            if name not in self.vendored:
                self.caps[name] = self.code[name]
            source = decode(self.blobs[name])
            if name.endswith(".rs"):
                rust.scan(self, name, source)
            elif name.endswith(".py"):
                py.scan(self, name, source)
            elif name.endswith(JS + (".css", ".html")):
                js.scan(self, name, source)
            elif name.endswith((".sh", *shell.BATCH, ".ps1")):
                shell.scan(self, name, source, dirname(name) or ".")
            elif name.startswith(WORKFLOWS) and name.endswith((".yml", ".yaml")):
                shell.workflow(self, name, source)
        # Modules may be visited before their importing documents are known.
        if self.unresolved_workers:
            name, _, spec, *_ = min(self.unresolved_workers)
            raise ValueError(f"{name}: unresolved worker {spec}")
        self.lines = {p: count(decode(self.blobs[p])) for p in self.caps}
        return self
