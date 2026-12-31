"""Hash-pinned upstream files. The trusted policy pins each manifest, which pins each file."""
import hashlib
import json
import re
from posixpath import normpath

from .constants import REGULAR, require
from .git_io import decode

MANIFEST = "MANIFEST.json"
DIGEST = re.compile(r"[0-9a-f]{64}")


def digest(blob):
    return hashlib.sha256(blob).hexdigest()


def relative(name):
    return (isinstance(name, str) and name not in {"", "."} and normpath(name) == name
            and not name.startswith(("/", "../")) and name != ".." and "\\" not in name)


def listed(root, manifest):
    """Map every manifest entry to its pinned digest."""
    files = manifest.get("files") if isinstance(manifest, dict) else None
    require(isinstance(files, list) and files, f"{root}: invalid vendored manifest")
    pins = {}
    for entry in files:
        require(isinstance(entry, dict), f"{root}: invalid vendored manifest entry")
        name, pin = entry.get("name"), entry.get("sha256")
        require(relative(name) and name != MANIFEST, f"{root}: invalid vendored name {name!r}")
        require(isinstance(pin, str) and DIGEST.fullmatch(pin), f"{root}/{name}: invalid SHA-256")
        require(f"{root}/{name}" not in pins, f"{root}/{name}: duplicate vendored entry")
        pins[f"{root}/{name}"] = pin
    return pins


def verify(tree, policy):
    """Return the files that are exempt from source caps. Any deviation fails closed."""
    roots = policy.get("vendored_roots", {})
    require(isinstance(roots, dict), "invalid vendored roots")
    vendored = set()
    for root, rule in sorted(roots.items()):
        require(relative(root) and "*" not in root, f"{root}: invalid vendored root")
        allowed = rule.get("manifest_sha256") if isinstance(rule, dict) else None
        require(isinstance(allowed, list) and allowed
                and all(isinstance(pin, str) and DIGEST.fullmatch(pin) for pin in allowed),
                f"{root}: invalid vendored manifest pins")
        present = {p for p in tree.entries if p.startswith(root + "/")}
        if not present:
            # A parent tree that predates the vendoring exempts nothing.
            continue
        for name in sorted(present):
            require(tree.entries[name][0] in REGULAR, f"{name}: forbidden vendored mode")
        manifest = f"{root}/{MANIFEST}"
        require(manifest in present, f"{root}: missing vendored manifest")
        blob = tree.blobs[manifest]
        require(digest(blob) in allowed, f"{manifest}: SHA-256 is not pinned by the policy")
        pins = listed(root, json.loads(decode(blob)))
        files = present - {manifest}
        for name in sorted(files - pins.keys()):
            raise ValueError(f"{name}: unlisted file under vendored root")
        for name, pin in sorted(pins.items()):
            require(name in files, f"{name}: missing vendored file")
            require(digest(tree.blobs[name]) == pin, f"{name}: vendored SHA-256 mismatch")
        vendored |= files
    return frozenset(vendored)
