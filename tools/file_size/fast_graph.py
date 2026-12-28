"""Lazy tree/blob overlays and targeted reachability for the fast path."""
from collections.abc import Mapping
from posixpath import basename, dirname, splitext
import tomllib

from . import reachability_rs as rust
from .constants import JS, REGULAR, WORKFLOWS, require
from .git_io import Tree, decode
from .globs import any_match, matches, path


class LazyBlobs(Mapping):
    """Read-only mapping that fetches blobs from a Tree on first access."""

    def __init__(self, tree):
        self._tree = tree
        self._keys = {p for p, (mode, _) in tree.entries.items() if mode in REGULAR}

    def __contains__(self, key):
        return key in self._keys

    def __getitem__(self, key):
        if key not in self._keys:
            raise KeyError(key)
        return self._tree.blob(key)

    def __iter__(self):
        return iter(self._keys)

    def __len__(self):
        return len(self._keys)

    def keys(self):
        return self._keys


class WorktreeTree(Tree):
    """HEAD tree overlaid with local working-tree modifications and untracked files."""

    def __init__(self, base_head, root, changed, deleted, renames):
        self.oid = base_head.oid
        self._blob_cache = dict(base_head._blob_cache)
        self.entries = dict(base_head.entries)
        self.dirty = set()
        self.deleted = set()
        self.wt_renames = dict(renames)
        for p in deleted:
            if p not in changed:
                self.entries.pop(p, None)
                self.deleted.add(p)
        for p in changed:
            full = root / p
            if full.is_symlink():
                self.entries[p] = ("120000", None)
                self.dirty.add(p)
            elif full.is_file():
                self.entries[p] = ("100644", None)
                self._blob_cache[p] = full.read_bytes()
                self.dirty.add(p)
            else:
                self.entries.pop(p, None)
                self.deleted.add(p)

    @property
    def blobs(self):
        if "_full_blobs" not in self.__dict__:
            self.read_blobs([p for p, (m, _) in self.entries.items() if m in REGULAR])
            self._full_blobs = {
                p: self._blob_cache[p] for p, (m, _) in self.entries.items() if m in REGULAR
            }
        return self._full_blobs

    def renames_from(self, base):
        result = super().renames_from(base)
        for new, old in self.wt_renames.items():
            result[new] = result.pop(old, old)
        return result


def cargo_targets(tree):
    """Compute Rust target roots/builds by reading only Cargo.toml blobs."""
    tomls = [p for p, (m, _) in tree.entries.items() if m in REGULAR and basename(p) == "Cargo.toml"]
    blobs = tree.read_blobs(tomls)
    all_regular = {p for p, (m, _) in tree.entries.items() if m in REGULAR}
    roots, builds, production = set(), set(), set()
    for filename, blob in blobs.items():
        folder = dirname(filename)
        manifest = tomllib.loads(decode(blob))
        if "package" not in manifest:
            continue
        package = manifest["package"]
        build = package.get("build", True)
        if build:
            name = path(folder, "build.rs" if build is True else build)
            if name in all_regular or build is not True:
                builds.add(name)
        for entry in ("src/lib.rs", "src/main.rs"):
            name = path(folder, entry)
            if name in all_regular:
                production.add(name)
        if "path" in manifest.get("lib", {}):
            production.add(path(folder, manifest["lib"]["path"]))
        for kind, subdir in rust.TARGETS.items():
            entries = {path(folder, item["path"]) for item in manifest.get(kind, []) if "path" in item}
            if package.get("auto" + kind + ("es" if kind == "bench" else "s"), True):
                for pattern in ("*.rs", "*/main.rs"):
                    glob = path(folder, subdir, pattern)
                    entries.update(p for p in all_regular if matches(p, glob))
            roots.update(entries)
            if kind != "test":
                production.update(entries)
    production.update(builds)
    return roots | production, builds


def is_rust_test_module(tree, name, rust_roots):
    """Check whether a Rust file is declared via #[cfg(test)] mod ...; in its parent."""
    folder = dirname(name)
    candidates = [
        path(folder, "lib.rs"), path(folder, "main.rs"), path(folder, "mod.rs"),
        folder + ".rs" if folder else "",
    ]
    parent_dir = dirname(folder)
    if parent_dir:
        candidates.extend([
            path(parent_dir, "lib.rs"), path(parent_dir, "main.rs"), path(parent_dir, "mod.rs"),
        ])
    parents = [p for p in dict.fromkeys(candidates) if p and p != name and p in tree.entries
               and tree.entries[p][0] in REGULAR]
    if not parents:
        return False
    blobs = tree.read_blobs(parents)
    for parent, blob in blobs.items():
        for is_test, targets in rust.modules(parent, rust.clean(decode(blob)), rust_roots):
            if is_test and name in targets:
                return True
    return False


def classify_path(tree, name, policy, roots, vendored_prefixes, rust_roots_fn):
    """Return (cap, is_production) for one path in tree; (None, False) if absent/uncapped."""
    entry = tree.entries.get(name)
    if entry is None:
        return None, False
    mode, _ = entry
    if mode not in REGULAR:
        require(name in policy["symlink_allowlist"], f"{name}: forbidden mode {mode}")
        return None, False
    ext = splitext(name)[1]
    cap = policy["caps"].get(ext)
    if vendored_prefixes and name.startswith(vendored_prefixes):
        return None, False
    excluded = any_match(name, policy["exclusions"])
    require(cap or excluded, f"{name}: unknown extension")
    raw = any_match(name, policy["raw_roots"])
    if raw and ext != ".js":
        require(name in policy["raw_resource_allowlist"], f"{name}: non-JS raw resource")
    if not cap:
        return None, False
    if raw or any_match(name, roots) or name in policy["production_overrides"]:
        return cap, True
    if excluded:
        return None, False
    if any_match(name, policy["test_patterns"] + policy["fixture_roots"]):
        return policy["test_cap"], False
    if ext == ".rs" and is_rust_test_module(tree, name, rust_roots_fn()):
        return policy["test_cap"], False
    return cap, True


def count_capped_files(tree, policy, roots, vendored_prefixes):
    """Count total capped files in candidate tree without reading file blobs."""
    caps_map = policy["caps"]
    exclusions = [
        pat for pat in policy["exclusions"]
        if not (pat.startswith("*.") and "/" not in pat and "." not in pat[2:] and pat[1:] not in caps_map)
    ]
    raw_roots = policy["raw_roots"]
    overrides = set(policy["production_overrides"])
    total = 0
    for name, (mode, _) in tree.entries.items():
        if mode not in REGULAR:
            continue
        if vendored_prefixes and name.startswith(vendored_prefixes):
            continue
        if splitext(name)[1] not in caps_map:
            continue
        if (name in overrides or any_match(name, raw_roots)
                or any_match(name, roots) or not any_match(name, exclusions)):
            total += 1
    return total


class TargetedGraph:
    """Reachability and dynamic-load checker scoped to changed production files."""

    def __init__(self, tree, policy, changed_prod, already_prod, rust_roots, rust_builds):
        self.policy = policy
        self.blobs = LazyBlobs(tree)
        self.roots = rust_roots
        self.builds = rust_builds
        vendored_prefixes = tuple(r + "/" for r in policy.get("vendored_roots", {}))
        self.vendored = frozenset(
            p for p in self.blobs if vendored_prefixes and p.startswith(vendored_prefixes)
        )
        caps_map = policy["caps"]
        self.code = {p: caps_map[splitext(p)[1]] for p in self.blobs if splitext(p)[1] in caps_map}
        self.caps = {}
        self.already_prod = already_prod
        self.promoted = set()
        self.pending = set(changed_prod)
        self.seen = set()
        self.scripts = set()
        self.aliases = {}
        self.importmaps = {}
        self.document_bases = {}
        self.unresolved_workers = set()
        self.python_roots = {}
        self.source = "manifest"
        self._load_js_manifests(tree, changed_prod)

    def _load_js_manifests(self, tree, changed_prod):
        if not any(p.endswith(JS + (".css", ".html")) for p in changed_prod):
            return
        from . import reachability_js as js

        manifests = [
            p for p in sorted(self.blobs)
            if basename(p) in {"package.json", "tauri.conf.json", "tsconfig.json"}
            or (basename(p).startswith("vite.config.") and p.endswith(JS))
        ]
        if not manifests:
            return
        tree.read_blobs(manifests)
        for name in manifests:
            self.source = name
            if basename(name) in {"package.json", "tauri.conf.json", "tsconfig.json"}:
                js.manifest(self, name, decode(self.blobs[name]))
            else:
                js.vite(self, name, decode(self.blobs[name]))

    def promote(self, name, data=(), *, python_roots=None):
        require(name in self.blobs, f"{self.source}: missing {name}")
        if data and name.endswith(data):
            return
        require(name in self.code, f"{self.source}: executable non-code {name}")
        if name in self.already_prod:
            return
        self.promoted.add(name)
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
        env_actions = {
            "environment preload", "child_process environment preload",
            "GITHUB_ENV write", "shell eval",
        }
        if action in env_actions:
            pins = mapping.get("environment_sha256")
            require(environment_digest is not None and isinstance(pins, list)
                    and environment_digest in pins, error)
        else:
            require("environment_sha256" not in mapping, error)
        for target in mapping["targets"]:
            self.promote(target)

    def walk(self):
        from . import reachability_js as js, reachability_py as py, reachability_shell as shell

        while self.pending:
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
        if self.unresolved_workers:
            name, _, spec = min(self.unresolved_workers)
            raise ValueError(f"{name}: unresolved worker {spec}")
        return self
