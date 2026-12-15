"""Steps A-C. Keep known-code exclusions available to the reachability pass."""
from posixpath import dirname, splitext

from .constants import REGULAR, require
from .git_io import decode
from .globs import any_match, path
from .yaml_subset import loads


def production_roots(blobs, policy):
    roots = policy["production_roots"].copy()
    project = policy["ios_project"]
    if project in blobs:
        for target in loads(decode(blobs[project]))["targets"].values():
            if target["type"] in {"bundle.unit-test", "bundle.ui-testing"}:
                continue
            for source in target.get("sources", []):
                name = source if isinstance(source, str) else source["path"]
                root = path(dirname(project), name)
                roots.extend([root, root + "/**"])
    return roots


def classify(tree, policy, rust_tests, vendored=frozenset()):
    roots = production_roots(tree.blobs, policy)
    caps = {}
    code = {}
    production = set()
    for name, (mode, _) in tree.entries.items():
        if mode not in REGULAR:
            require(name in policy["symlink_allowlist"], f"{name}: forbidden mode {mode}")
            continue
        ext = splitext(name)[1]
        cap = policy["caps"].get(ext)
        if name in vendored:
            # Pinned by digest. Still code, so its imports are followed when reached.
            if cap:
                code[name] = cap
            continue
        excluded = any_match(name, policy["exclusions"])
        require(cap or excluded, f"{name}: unknown extension")
        raw = any_match(name, policy["raw_roots"])
        if raw and ext != ".js":
            require(name in policy["raw_resource_allowlist"], f"{name}: non-JS raw resource")
        if not cap:
            continue
        code[name] = cap
        if raw or any_match(name, roots) or name in policy["production_overrides"]:
            production.add(name)
        elif excluded:
            continue
        elif name in rust_tests or any_match(name, policy["test_patterns"] + policy["fixture_roots"]):
            caps[name] = policy["test_cap"]
        else:
            production.add(name)
    return caps, code, production
