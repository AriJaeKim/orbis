"""Offline release packaging and integrity manifest for the Fleet Watch Tauri v2 Windows build.

    python -I -B -X utf8 tools/tauri_release_package.py --check
    python -I -B -X utf8 tools/tauri_release_package.py --stage-dir DIR [--artifacts-dir SRC] [--dry-run]
    python -I -B -X utf8 tools/tauri_release_package.py --verify-dir DIR

--check validates desktop/src-tauri/tauri.conf.json for a commercial Windows release: every invariant of
tools/check_tauri_bundle_config.py (identity and one semver across tauri.conf.json, package.json and
Cargo.toml, icons, strict local CSP without unsafe-eval, no updater, no telemetry, MIT licenses),
plus release-only rules: a commercial-neutral productName and window titles, bundle.targets builds both
NSIS and MSI, any bundle.windows.nsis / bundle.windows.wix section is an object, and no devCsp ships.

--stage-dir assembles a release directory: with --artifacts-dir it copies the built installers/binaries
found under SRC (recursively, keeping their relative paths) into DIR, otherwise it uses what DIR already
holds. It then writes DIR/release-manifest.json: version, product, identifier, target triple, signing
status, build metadata and per-file size + SHA-256, sorted and serialized deterministically. It needs no
signing key (signing.status is "unsigned"), never runs cargo, npm or tauri, never opens a window or the
network. --dry-run validates and prints the manifest without copying or writing anything. Build metadata
carries no absolute path, host or user name: the commit is a 40-hex SHA or null, and the timestamp comes
only from --source-date-epoch / SOURCE_DATE_EPOCH (null otherwise) so reruns are byte-identical.

--verify-dir checks DIR against its manifest and fails closed on malformed JSON or schema, a missing file,
any extra file, a size or SHA-256 mismatch, a symlink, an absolute / drive / backslash / .. path, or a
duplicate entry.

Exit 0 on success, 1 on any validation or verification failure, 2 on bad arguments.
"""
import argparse
import json
import os
import re
import shutil
import stat
import sys
from pathlib import Path, PurePosixPath

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_tauri_bundle_config as bundle_gate  # noqa: E402

from release_checksums import checksums, sha256_file  # noqa: E402

SUMS = "SHA256SUMS.txt"
MANIFEST_NAME = "release-manifest.json"
MANIFEST_VERSION = 1
MANIFEST_KIND = "fleet-watch-tauri-release"
DEFAULT_TARGET = "x86_64-pc-windows-msvc"
TARGET_TRIPLE_RE = re.compile(r"^[a-z0-9_]+-[a-z0-9_]+-[a-z0-9_]+(?:-[a-z0-9_]+)?$")
WINDOWS_TARGET_MARKER = "-windows-"
COMMIT_RE = re.compile(r"^[0-9a-f]{40}$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
SOURCE_DATE_EPOCH_ENV = "SOURCE_DATE_EPOCH"
JSON_INDENT = 2

# Files a Windows Tauri release may carry. Anything else in a stage dir is unexpected (fail closed).
ARTIFACT_SUFFIXES = frozenset({".exe", ".msi", ".zip", ".sig"})
REQUIRED_INSTALLER_SUFFIXES = (".exe", ".msi")

# bundle.targets must produce both Windows installers; "all" builds every platform target.
REQUIRED_BUNDLE_TARGETS = frozenset({"nsis", "msi"})
ALL_BUNDLE_TARGETS = "all"
WINDOWS_BUNDLE_SECTIONS = ("nsis", "wix")
# Words that mark a template, demo or vendor-branded name rather than the commercial product name.
NON_NEUTRAL_NAME_MARKERS = ("tauri", "example", "demo", "sample", "template", "untitled", "my app", "hello",
                            "test", "debug", "dev build", "todo", "placeholder", "lorem")
DEV_CSP_KEY = "devCsp"
UNSAFE_EVAL = "'unsafe-eval'"

MANIFEST_KEYS = frozenset({"kind", "manifest_version", "product", "identifier", "version", "target",
                           "signing", "build", "files"})
FILE_KEYS = frozenset({"path", "size", "sha256"})
PRIVATE_KEY_MARKER = "PRIVATE KEY"
# Redaction guard: a serialized manifest matching any of these (drive path, home dir, UNC share) is refused.
ABS_PATH_PATTERNS = (re.compile(r"(?i)(?<![A-Za-z0-9])[A-Z]:[\\/]"),
                     re.compile(r"(?<![\w.:-])/(?:home|Users|root|tmp)/"),
                     re.compile(r"\\\\[^\s\\]+\\"))


class ReleaseError(Exception):
    pass


# ---------- config validation ----------

def _release_problems(conf):
    problems = []
    names = [("productName", conf.get("productName"))]
    windows = conf.get("app", {}).get("windows", []) if isinstance(conf.get("app"), dict) else []
    for index, window in enumerate(windows if isinstance(windows, list) else []):
        if isinstance(window, dict) and "title" in window:
            names.append((f"app.windows[{index}].title", window.get("title")))
    for where, value in names:
        if not isinstance(value, str) or not value.strip():
            problems.append(f"{where} must be a non-empty string")
            continue
        low = value.lower()
        hits = [m for m in NON_NEUTRAL_NAME_MARKERS if re.search(rf"(?<![a-z]){re.escape(m)}(?![a-z])", low)]
        if hits:
            problems.append(f"{where} {value!r} is not commercial-neutral ({', '.join(hits)})")
    bundle = conf.get("bundle")
    if not isinstance(bundle, dict):
        return problems + [f"bundle must be an object, got {bundle_gate._type_name(bundle)}"]
    if bundle.get("active") is not True:
        problems.append("bundle.active must be true")
    targets = bundle.get("targets")
    if targets != ALL_BUNDLE_TARGETS:
        listed = {targets} if isinstance(targets, str) else set(targets) if isinstance(targets, list) else set()
        missing = sorted(REQUIRED_BUNDLE_TARGETS - {t for t in listed if isinstance(t, str)})
        if missing:
            problems.append(f"bundle.targets {targets!r} does not build {', '.join(missing)}")
    win = bundle.get("windows", {})
    if not isinstance(win, dict):
        problems.append(f"bundle.windows must be an object, got {bundle_gate._type_name(win)}")
    else:
        for key in WINDOWS_BUNDLE_SECTIONS:
            if key in win and not isinstance(win[key], dict):
                problems.append(f"bundle.windows.{key} must be an object, got {bundle_gate._type_name(win[key])}")
    security = conf.get("app", {}).get("security", {}) if isinstance(conf.get("app"), dict) else {}
    if isinstance(security, dict):
        if security.get(DEV_CSP_KEY) is not None:
            problems.append(f"app.security.{DEV_CSP_KEY} must not ship in a release config")
        if UNSAFE_EVAL in json.dumps(security.get("csp")).lower():
            problems.append(f"app.security.csp allows {UNSAFE_EVAL}")
    return problems


def validate(root):
    """Return (report, conf). report carries the bundle-gate checks plus a 'release' check."""
    root = Path(root)
    report = bundle_gate.run(root)
    conf = None
    if not any(c["check"] == "load" for c in report["checks"]):
        conf = bundle_gate._load_json(root / bundle_gate.TAURI_CONF)
        report["checks"].append(bundle_gate._result("release", _release_problems(conf)))
        report["ok"] = all(c["ok"] for c in report["checks"])
    return report, conf


# ---------- paths and hashing ----------

def _safe_rel(rel):
    """Return rel as a normalized relative POSIX path; ReleaseError for absolute, drive, backslash or .. paths."""
    if not isinstance(rel, str) or not rel or "\\" in rel or "\0" in rel or "\n" in rel or "\r" in rel or ":" in rel:
        raise ReleaseError(f"unsafe path {rel!r}")
    posix = PurePosixPath(rel)
    if posix.is_absolute() or any(part in ("", ".", "..") for part in rel.split("/")):
        raise ReleaseError(f"unsafe path {rel!r}")
    return posix.as_posix()


def _is_link(path):
    try:
        mode = os.lstat(path).st_mode
    except OSError:
        return False
    if stat.S_ISLNK(mode):
        return True
    is_junction = getattr(os.path, "isjunction", None)
    return bool(is_junction and is_junction(path))


def _walk_files(base):
    """Sorted relative POSIX paths of every regular file under base; ReleaseError on any link or special file."""
    base = Path(base)
    if _is_link(base) or not base.is_dir():
        raise ReleaseError(f"{base.name or base} is not a plain directory")
    out = []
    for dirpath, dirnames, filenames in os.walk(base, followlinks=False):
        for name in sorted(dirnames + filenames):
            full = Path(dirpath) / name
            rel = full.relative_to(base).as_posix()
            if _is_link(full):
                raise ReleaseError(f"symlink or junction not allowed: {rel}")
            if name in filenames:
                if not stat.S_ISREG(os.lstat(full).st_mode):
                    raise ReleaseError(f"not a regular file: {rel}")
                out.append(_safe_rel(rel))
        dirnames.sort()
    return sorted(out)


def _require_installers(entries):
    """Recognize nonempty Tauri bundle outputs, excluding standalone executables."""
    suffixes = set()
    for name, size in entries:
        path = PurePosixPath(name.lower())
        if size and len(path.parts) == 2 and path.match("nsis/*-setup.exe"):
            suffixes.add(".exe")
        if size and len(path.parts) == 2 and path.match("msi/*.msi"):
            suffixes.add(".msi")
    missing = [s for s in REQUIRED_INSTALLER_SUFFIXES if s not in suffixes]
    if missing:
        raise ReleaseError("missing installer types: " + ", ".join(missing))


def _artifact_paths(base):
    files = [p for p in _walk_files(base) if p not in (MANIFEST_NAME, SUMS)]
    unexpected = [p for p in files if PurePosixPath(p).suffix.lower() not in ARTIFACT_SUFFIXES]
    if unexpected:
        raise ReleaseError("unexpected files (not release artifacts): " + ", ".join(unexpected))
    if not files:
        raise ReleaseError("no release artifacts found")
    _require_installers((p, (Path(base) / p).stat().st_size) for p in files)
    return files


# ---------- manifest ----------

def _source_date_epoch(value):
    if value is None:
        value = os.environ.get(SOURCE_DATE_EPOCH_ENV)
    if value in (None, ""):
        return None
    if isinstance(value, bool):
        raise ReleaseError(f"source date epoch {value!r} must be a non-negative integer")
    text = str(value)
    if not text.isascii() or not text.isdigit():
        raise ReleaseError(f"source date epoch {value!r} must be a non-negative integer")
    return int(text)


def build_manifest(conf, tauri_dir, base, files, target, commit=None, source_date_epoch=None):
    """Manifest dict: version read via tauri_dir, sizes and hashes of files under base."""
    if not isinstance(target, str) or not TARGET_TRIPLE_RE.match(target) or WINDOWS_TARGET_MARKER not in target:
        raise ReleaseError(f"target {target!r} is not a Windows target triple")
    if commit is not None and (not isinstance(commit, str) or not COMMIT_RE.match(commit)):
        raise ReleaseError("commit must be a 40-hex lowercase SHA")
    version = bundle_gate._resolve_version(conf, Path(tauri_dir))
    if not isinstance(version, str) or not bundle_gate.SEMVER_RE.match(version):
        raise ReleaseError(f"version {version!r} is not semver")
    entries = []
    for rel in files:
        path = Path(base) / rel
        entries.append({"path": rel, "size": path.stat().st_size, "sha256": sha256_file(path)})
    return {
        "kind": MANIFEST_KIND,
        "manifest_version": MANIFEST_VERSION,
        "product": conf.get("productName"),
        "identifier": conf.get("identifier"),
        "version": version,
        "target": target,
        "signing": {"required": False, "status": "unsigned"},
        "build": {"commit": commit, "source_date_epoch": _source_date_epoch(source_date_epoch)},
        "files": entries,
    }


def _check_redaction(text):
    if PRIVATE_KEY_MARKER in text:
        raise ReleaseError("manifest would carry private key material")
    for pattern in ABS_PATH_PATTERNS:
        if pattern.search(text):
            raise ReleaseError("manifest would carry an absolute path")


def serialize(manifest):
    text = json.dumps(manifest, indent=JSON_INDENT, sort_keys=True, ensure_ascii=True) + "\n"
    _check_redaction(text)
    return text


def stage(root, stage_dir, artifacts_dir=None, target=DEFAULT_TARGET, commit=None, source_date_epoch=None,
          dry_run=False):
    """Validate, optionally copy artifacts, and write (or, with dry_run, return only) the manifest text."""
    report, conf = validate(root)
    if not report["ok"]:
        failed = [f"{c['check']}: {p}" for c in report["checks"] if not c["ok"] for p in c["problems"]]
        raise ReleaseError("config validation failed: " + "; ".join(failed))
    stage_dir = Path(stage_dir)
    tauri_dir = Path(root) / bundle_gate.TAURI_DIR
    if artifacts_dir is not None:
        source = Path(artifacts_dir)
        files = _artifact_paths(source)
        if not dry_run:
            if stage_dir.exists() and (_is_link(stage_dir) or any(stage_dir.iterdir())):
                raise ReleaseError("stage dir must be new or empty when --artifacts-dir is given")
            for rel in files:
                dest = stage_dir / rel
                dest.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(source / rel, dest)
        base = source if dry_run else stage_dir
    else:
        files = _artifact_paths(stage_dir)
        base = stage_dir
    manifest = build_manifest(conf, tauri_dir, base, files, target, commit, source_date_epoch)
    text = serialize(manifest)
    if not dry_run:
        (stage_dir / SUMS).write_bytes(checksums({f["path"]: f["sha256"] for f in manifest["files"]}))
        (stage_dir / MANIFEST_NAME).write_text(text, encoding="utf-8", newline="\n")
    return text


# ---------- verify ----------

def _parse_strict_json_object(pairs):
    obj = {}
    for key, value in pairs:
        if key in obj:
            raise ReleaseError(f"duplicate JSON key: {key}")
        obj[key] = value
    return obj


def _check_schema(manifest):
    if not isinstance(manifest, dict):
        raise ReleaseError("manifest must be a JSON object")
    keys = set(manifest)
    if keys != MANIFEST_KEYS:
        raise ReleaseError(f"manifest keys differ: missing {sorted(MANIFEST_KEYS - keys)}, extra {sorted(keys - MANIFEST_KEYS)}")
    if manifest["kind"] != MANIFEST_KIND or manifest["manifest_version"] != MANIFEST_VERSION:
        raise ReleaseError("manifest kind or version is not supported")
    for field in ("product", "identifier"):
        val = manifest[field]
        if not isinstance(val, str) or not val.strip():
            raise ReleaseError(f"manifest {field} must be a non-empty string")
    if not isinstance(manifest["version"], str) or not bundle_gate.SEMVER_RE.match(manifest["version"]):
        raise ReleaseError("manifest version is not semver")
    target = manifest["target"]
    if not isinstance(target, str) or not TARGET_TRIPLE_RE.match(target) or WINDOWS_TARGET_MARKER not in target:
        raise ReleaseError("manifest target is not a Windows target triple")
    signing = manifest["signing"]
    if (
        not isinstance(signing, dict)
        or set(signing) != {"required", "status"}
        or signing["required"] is not False
        or signing["status"] != "unsigned"
    ):
        raise ReleaseError("manifest signing must be unsigned with required=false")
    build = manifest["build"]
    if not isinstance(build, dict) or set(build) != {"commit", "source_date_epoch"}:
        raise ReleaseError("manifest build metadata keys are invalid")
    commit = build["commit"]
    if commit is not None and (not isinstance(commit, str) or not COMMIT_RE.match(commit)):
        raise ReleaseError("manifest build.commit must be null or 40-hex lowercase SHA")
    epoch = build["source_date_epoch"]
    if epoch is not None and (not isinstance(epoch, int) or isinstance(epoch, bool) or epoch < 0):
        raise ReleaseError("manifest build.source_date_epoch must be null or non-negative integer")
    files = manifest["files"]
    if not isinstance(files, list) or not files:
        raise ReleaseError("manifest files must be a non-empty array")
    seen = set()
    for index, entry in enumerate(files):
        if not isinstance(entry, dict) or set(entry) != FILE_KEYS:
            raise ReleaseError(f"files[{index}] must have exactly {sorted(FILE_KEYS)}")
        rel = _safe_rel(entry["path"])
        if rel != entry["path"] or rel == MANIFEST_NAME:
            raise ReleaseError(f"files[{index}] path {entry['path']!r} is not allowed")
        suffix = PurePosixPath(rel).suffix.lower()
        if suffix not in ARTIFACT_SUFFIXES:
            raise ReleaseError(f"files[{index}] suffix {suffix!r} is not an allowed release artifact type")
        if rel.lower() in seen:
            raise ReleaseError(f"duplicate path {rel}")
        seen.add(rel.lower())
        size = entry["size"]
        if not isinstance(size, int) or isinstance(size, bool) or size < 0:
            raise ReleaseError(f"files[{index}] size is not a non-negative integer")
        if not isinstance(entry["sha256"], str) or not SHA256_RE.match(entry["sha256"]):
            raise ReleaseError(f"files[{index}] sha256 is not 64 lowercase hex")
    _require_installers((item["path"], item["size"]) for item in files)


def verify(verify_dir):
    """Return a list of problems (empty when the directory matches its manifest exactly)."""
    base = Path(verify_dir)
    try:
        manifest_path = base / MANIFEST_NAME
        if _is_link(manifest_path) or not manifest_path.is_file():
            raise ReleaseError(f"{MANIFEST_NAME} is missing or not a regular file")
        try:
            raw_text = manifest_path.read_text(encoding="utf-8")
            manifest = json.loads(raw_text, object_pairs_hook=_parse_strict_json_object)
        except ReleaseError:
            raise
        except (OSError, UnicodeDecodeError, ValueError) as error:
            raise ReleaseError(f"{MANIFEST_NAME} is malformed: {error}") from None
        _check_schema(manifest)
        _check_redaction(raw_text)
        present = set(_walk_files(base)) - {MANIFEST_NAME, SUMS}
        expected = checksums({f["path"]: f["sha256"] for f in manifest["files"]})
        if (base / SUMS).read_bytes() != expected:
            return ["SHA256SUMS.txt mismatch"]
    except (ReleaseError, OSError) as error:
        return [str(error)]
    problems = []
    listed = {entry["path"] for entry in manifest["files"]}
    for entry in manifest["files"]:
        rel = entry["path"]
        if rel not in present:
            problems.append(f"missing file: {rel}")
            continue
        path = base / rel
        if path.stat().st_size != entry["size"]:
            problems.append(f"size mismatch: {rel}")
        elif sha256_file(path) != entry["sha256"]:
            problems.append(f"sha256 mismatch: {rel}")
    for rel in sorted(present - listed):
        problems.append(f"unexpected file: {rel}")
    return problems


# ---------- cli ----------

def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--root", default=str(Path(__file__).resolve().parents[1]), help="repo root")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check", action="store_true", help="validate the release config only")
    mode.add_argument("--stage-dir", help="assemble DIR and write its release manifest")
    mode.add_argument("--verify-dir", help="verify DIR against its release manifest")
    parser.add_argument("--artifacts-dir", help="copy built artifacts from this directory into --stage-dir")
    parser.add_argument("--dry-run", action="store_true", help="with --stage-dir: print the manifest, write nothing")
    parser.add_argument("--target", default=DEFAULT_TARGET, help=f"target triple (default {DEFAULT_TARGET})")
    parser.add_argument("--commit", help="40-hex source commit recorded in build metadata")
    parser.add_argument("--source-date-epoch", help=f"build timestamp (default ${SOURCE_DATE_EPOCH_ENV}, else null)")
    parser.add_argument("--json", action="store_true", help="with --check: print the JSON report")
    args = parser.parse_args(argv)
    if (args.artifacts_dir or args.dry_run) and not args.stage_dir:
        parser.error("--artifacts-dir and --dry-run need --stage-dir")
    if args.check:
        report, _ = validate(args.root)
        print(json.dumps(report, indent=JSON_INDENT, sort_keys=True) if args.json else bundle_gate.render_text(report))
        return 0 if report["ok"] else 1
    if args.verify_dir:
        problems = verify(args.verify_dir)
        for problem in problems:
            print(f"FAIL  {problem}")
        print("RESULT: " + ("FAIL" if problems else "PASS"))
        return 1 if problems else 0
    try:
        text = stage(args.root, args.stage_dir, args.artifacts_dir, args.target, args.commit,
                     args.source_date_epoch, args.dry_run)
    except (ReleaseError, OSError) as error:
        print(f"FAIL  {error}")
        return 1
    if args.dry_run:
        sys.stdout.write(text)
    else:
        print(f"wrote {MANIFEST_NAME}\nRESULT: PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
