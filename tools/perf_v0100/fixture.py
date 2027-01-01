"""Install a pinned synthetic primary in a new, private temporary directory."""
import hashlib
import json
from pathlib import Path
import stat
import tempfile

SOURCE = Path(__file__).with_name("fixtures")
PREFIX = "orbis-perf-"
SHARED = Path.home() / "Documents" / "Skills" / "usage-ledger" / "daemon"
FILES = {"config.json": "config.json", "toggles.json": "daemon/toggles.json"}


def regular(path):
    info = path.lstat()
    if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1
            or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
        raise ValueError("fixture requires plain files")
    return path.read_bytes()


def payload():
    manifest = regular(SOURCE / "manifest.json")
    files = {dest: regular(SOURCE / src) for src, dest in FILES.items()}
    if {src: hashlib.sha256(files[dest]).hexdigest()
            for src, dest in FILES.items()} != json.loads(manifest):
        raise ValueError("fixture hash mismatch")
    return {**files, "manifest.json": manifest}


def check_root(root):
    temp = Path(tempfile.gettempdir()).resolve()
    if (not root.is_absolute() or root.parent != temp or not root.name.startswith(PREFIX)
            or root.resolve() != root or root.is_relative_to(SHARED.resolve())
            or root.name.rstrip(" .") != root.name or ":" in root.name):
        raise ValueError("expected a fresh orbis-perf-* directory directly under system temp")


def install(target=None):
    files = payload()
    if target is None:
        temp = Path(tempfile.gettempdir()).resolve()
        if temp.is_relative_to(SHARED.resolve()):
            raise ValueError("refusing live state")
        root = Path(tempfile.mkdtemp(prefix=PREFIX, dir=temp)).resolve()
        check_root(root)
    else:
        root = Path(target)
        check_root(root)
        root.mkdir(mode=0o700, exist_ok=False)
    state = root / "daemon"
    state.mkdir(mode=0o700)
    for name, data in files.items():
        with (root / name).open("xb") as f:
            f.write(data)
    return {"state_dir": str(state), "config": str(root / "config.json"),
            "manifest_sha256": hashlib.sha256(files["manifest.json"]).hexdigest()}


def verify(state):
    state = Path(state)
    root = state.parent
    check_root(root)
    if state.name != "daemon" or state.resolve(strict=True) != state:
        raise ValueError("invalid fixture state directory")
    for directory in (root, state):
        if getattr(directory.lstat(), "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise ValueError("fixture reparse point")
    if any((state / name).exists() for name in ("service.json", "local-api.staging.json")):
        raise ValueError("registered or shared state is not an isolated primary")
    files = payload()
    # The daemon owns its mutable toggles after startup.
    for name in ("manifest.json", "config.json"):
        if regular(root / name) != files[name]:
            raise ValueError("unrecognized fixture")
    regular(state / "toggles.json")
    return state
