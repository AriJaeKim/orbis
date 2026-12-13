"""Transitive production closure. No code from a candidate is imported or executed."""
from hashlib import sha256
from posixpath import basename, dirname

from . import reachability_rs as rust
from .classify import classify
from .constants import JS, WORKFLOWS, require
from .git_io import count, decode


class Graph:
    def __init__(self, tree, policy):
        self.policy = policy
        self.blobs = tree.blobs
        self.roots, self.builds, cargo = rust.targets(self.blobs)
        tests = rust.test_modules(self.blobs, self.roots)
        self.caps, self.code, self.pending = classify(tree, policy, tests)
        self.seen = set()
        self.scripts = set()
        self.aliases = {}
        self.importmaps = {}
        self.document_bases = {}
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

    def dynamic(self, action):
        mapping = self.policy["dynamic_loads"].get(self.source)
        # A pre-existing runtime environment is not a blanket exception for
        # the module. Changed blobs and other dynamic operations need review.
        if mapping is not None and "environment_sha256" in mapping:
            digest = sha256(self.blobs[self.source]).hexdigest()
            if action != "environment preload" or digest not in mapping["environment_sha256"]:
                mapping = None
        require(mapping is not None, f"{self.source}: unmapped dynamic {action}")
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
        while self.pending:
            name = self.source = self.pending.pop()
            self.seen.add(name)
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
            name, _, spec = min(self.unresolved_workers)
            raise ValueError(f"{name}: unresolved worker {spec}")
        self.lines = {p: count(decode(self.blobs[p])) for p in self.caps}
        return self
