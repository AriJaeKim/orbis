"""Offline release metadata and documentation checks (Python 3.11+)."""

import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import plistlib
import re
import subprocess
import sys
import tomllib
import xml.etree.ElementTree as ET

if __package__:
    from . import check_docs_links as links
else:
    _TOOLS_DIR = str(Path(__file__).resolve().parent)
    if _TOOLS_DIR not in sys.path:
        sys.path.insert(0, _TOOLS_DIR)
    import check_docs_links as links

ROOT = Path(__file__).resolve().parents[1]
VERSION = r"\d+\.\d+\.\d+(?:-[\w.-]+)?"
ANDROID_NS = "{http://schemas.android.com/apk/res/android}"
NATIVE_ANDROID_MANIFEST = "android/fw-app/AndroidManifest.xml"
NATIVE_IOS_PROJECT = "ios/FleetWatchApp/project.yml"
NATIVE_IOS_PLIST = "ios/FleetWatchApp/Info.plist"
CURRENT = re.compile(
    rf"(?:\bOrbis\s+|\b(?:current|latest)\s+(?:release|version)[: ]+(?:is )?|"
    rf"^#+\s+(?:architecture|design)\s+)v?({VERSION})", re.I | re.M)
OLD_NAME = re.compile(r"\b(?:Fleet Watch|Claude Usage Watch|claude-usage-watch)\b", re.I)
ADVISORY_URL = "https://github.com/AriJaeKim/orbis/security/advisories/new"
SECURITY_TXT = "docs/.well-known/security.txt"
DISCLOSURE_DAYS = 90
USES = re.compile(r"""(?:^[ \t]*(?:-[ \t]*)?|[{,][ \t]*)["']?uses["']?[ \t]*:[ \t]*["']?([^\s"'#,}]+)""", re.M)
PINNED = re.compile(r"[\w.-]+/[\w./-]+@[0-9a-f]{40}|docker://[^@]+@sha256:[0-9a-f]{64}")


def has_notes(text, version, strict):
    sections = re.split(r"^##[ \t]+(.+)$", text, flags=re.M)
    for title, body in zip(sections[1::2], sections[2::2]):
        if not title.strip():
            continue
        label = title.split()[0].strip("[]").removeprefix("v")
        if label != version and (strict or label != "Unreleased"):
            continue
        body = re.sub(r"<!--.*?-->", "", body, flags=re.S)
        for line in body.splitlines():
            line = line.strip()
            if line.startswith(("#", "Changes on `main` since")):
                continue
            if re.search(r"\w", line) and line.lower().strip("- .") not in {"tbd", "todo"}:
                return True
    return False


def _semver_key(tag):
    clean = tag.removeprefix("v")
    match = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)(?:-([\w.-]+))?", clean)
    if not match:
        return None
    major, minor, patch, pre = match.groups()
    # Final releases sort after any prerelease of the same X.Y.Z.
    identifiers = tuple((0, int(part)) if part.isascii() and part.isdigit() else (1, part)
                        for part in pre.split(".")) if pre else ()
    return (int(major), int(minor), int(patch), pre is None, identifiers)


def select_preceding_tag(tags, candidate_tag):
    """Return the highest published v* tag strictly preceding candidate_tag."""
    cand_key = _semver_key(candidate_tag) if candidate_tag else None
    candidates = []
    for raw in tags:
        tag = raw.strip()
        if not tag or tag == candidate_tag or not tag.startswith("v"):
            continue
        key = _semver_key(tag)
        if key is None:
            continue
        if cand_key is not None and key >= cand_key:
            continue
        candidates.append((key, tag))
    if not candidates:
        return None
    return max(candidates, key=lambda item: item[0])[1]


def parse_native_versions(manifest_xml, project_yml, info_plist_bytes=None):
    """Parse Android/iOS native version names, build counters, and Info.plist bindings."""
    errors = []
    android_name = android_code = ios_name = ios_code = None
    try:
        manifest = ET.fromstring(manifest_xml)
    except ET.ParseError as exc:
        errors.append(f"{NATIVE_ANDROID_MANIFEST}: invalid XML ({exc})")
    else:
        android_name = manifest.get(ANDROID_NS + "versionName")
        if not android_name:
            errors.append(f"{NATIVE_ANDROID_MANIFEST}: missing android:versionName")
        raw_code = manifest.get(ANDROID_NS + "versionCode", "")
        if not re.fullmatch(r"[0-9]+", raw_code) or int(raw_code) < 1:
            errors.append(f"{NATIVE_ANDROID_MANIFEST}: invalid android:versionCode {raw_code!r}")
        else:
            android_code = int(raw_code)

    names = re.findall(r'^ +MARKETING_VERSION: "([^"]+)"$', project_yml, re.M)
    if len(names) != 1:
        errors.append(f"{NATIVE_IOS_PROJECT}: expected exactly one MARKETING_VERSION, found {len(names)}")
    else:
        ios_name = names[0]
    builds = re.findall(r'^ +CURRENT_PROJECT_VERSION: "([0-9]+)"$', project_yml, re.M)
    if len(builds) != 1 or int(builds[0]) < 1:
        errors.append(f"{NATIVE_IOS_PROJECT}: expected one positive CURRENT_PROJECT_VERSION, found {builds!r}")
    else:
        ios_code = int(builds[0])

    if info_plist_bytes is not None:
        try:
            plist = plistlib.loads(info_plist_bytes)
        except Exception as exc:
            errors.append(f"{NATIVE_IOS_PLIST}: invalid plist ({exc})")
        else:
            if plist.get("CFBundleShortVersionString") != "$(MARKETING_VERSION)":
                errors.append(f"{NATIVE_IOS_PLIST}: CFBundleShortVersionString must be $(MARKETING_VERSION)")
            if plist.get("CFBundleVersion") != "$(CURRENT_PROJECT_VERSION)":
                errors.append(f"{NATIVE_IOS_PLIST}: CFBundleVersion must be $(CURRENT_PROJECT_VERSION)")
    return (android_name, android_code, ios_name, ios_code), errors


def _default_git(root, *args):
    return subprocess.check_output(["git", *args], cwd=root, encoding="utf-8", errors="replace", timeout=30)


def check_native_versions(root=ROOT, expected_version=None, *, baseline_ref=None, strict=False,
                          candidate_tag="", git_runner=None):
    """Check Android/iOS native version parity against VERSION and monotonic build counters."""
    root = Path(root)
    if expected_version is None:
        expected_version = (root / "VERSION").read_text(encoding="utf-8").strip()
    errors = []
    for rel in (NATIVE_ANDROID_MANIFEST, NATIVE_IOS_PROJECT, NATIVE_IOS_PLIST):
        if not (root / rel).is_file():
            errors.append(f"{rel}: missing")
    if errors:
        return errors

    (android_name, android_code, ios_name, ios_code), parse_errors = parse_native_versions(
        (root / NATIVE_ANDROID_MANIFEST).read_text(encoding="utf-8"),
        (root / NATIVE_IOS_PROJECT).read_text(encoding="utf-8"),
        (root / NATIVE_IOS_PLIST).read_bytes(),
    )
    errors.extend(parse_errors)
    if android_name is not None and android_name != expected_version:
        errors.append(f"{NATIVE_ANDROID_MANIFEST}: expected {expected_version}, found {android_name!r}")
    if ios_name is not None and ios_name != expected_version:
        errors.append(f"{NATIVE_IOS_PROJECT}: expected {expected_version}, found {ios_name!r}")

    if strict or baseline_ref is not None:
        run_git = git_runner or (lambda *args: _default_git(root, *args))
        ref = baseline_ref
        if ref is None:
            try:
                tags = run_git("tag", "--list", "v*").splitlines()
            except (OSError, subprocess.SubprocessError) as exc:
                errors.append(f"native version baseline unavailable: {exc}")
                return errors
            ref = select_preceding_tag(tags, candidate_tag or ("v" + expected_version))
        if not ref:
            if baseline_ref is None:
                try:
                    shallow = run_git("rev-parse", "--is-shallow-repository").strip() == "true"
                except (OSError, subprocess.SubprocessError) as exc:
                    errors.append(f"cannot determine repository depth: {exc}")
                    return errors
                if shallow:
                    print("WARNING: shallow checkout has no preceding tag. Skipping only the native "
                          "build counter comparison. Fetch tags or supply --baseline-ref.", file=sys.stderr)
                    return errors
            errors.append("native version baseline tag is missing (cannot verify increasing build numbers)")
            return errors
        try:
            base_manifest = run_git("show", f"{ref}:{NATIVE_ANDROID_MANIFEST}")
            base_project = run_git("show", f"{ref}:{NATIVE_IOS_PROJECT}")
        except (OSError, subprocess.SubprocessError) as exc:
            errors.append(f"native version baseline {ref!r} unreadable: {exc}")
            return errors
        (_, base_android, _, base_ios), base_errors = parse_native_versions(base_manifest, base_project)
        errors.extend(f"baseline {ref}: {msg}" for msg in base_errors)
        if android_code is not None and base_android is not None and android_code <= base_android:
            errors.append(
                f"{NATIVE_ANDROID_MANIFEST}: android:versionCode {android_code} must exceed "
                f"{ref} ({base_android})"
            )
        if ios_code is not None and base_ios is not None and ios_code <= base_ios:
            errors.append(
                f"{NATIVE_IOS_PROJECT}: CURRENT_PROJECT_VERSION {ios_code} must exceed "
                f"{ref} ({base_ios})"
            )
    return errors


def check(root=ROOT, strict=False, tag="", *, baseline_ref=None):
    errors = []

    def read(path):
        return (root / path).read_text(encoding="utf-8")

    version = read("VERSION").strip()
    if not re.fullmatch(VERSION, version):
        errors.append("Invalid VERSION")
    if tag and tag != "v" + version:
        errors.append(f"Release tag must be v{version}")

    def compare(path, value):
        if value != version:
            errors.append(f"{path}: expected {version}, found {value!r}")

    workspace = tomllib.loads(read("rust/Cargo.toml"))["workspace"]
    compare("rust/Cargo.toml", workspace["package"]["version"])
    manifests = [Path("desktop/src-tauri/Cargo.toml")]
    for member in workspace["members"]:
        paths = sorted((root / "rust").glob(member + "/Cargo.toml"))
        if not paths:
            errors.append(f"Missing Cargo manifest for {member}")
        manifests.extend(path.relative_to(root) for path in paths)
    for path in manifests:
        value = tomllib.loads(read(path))["package"]["version"]
        if value != {"workspace": True} or path.parts[0] != "rust":
            compare(path, value)

    for folder in ("desktop", "mobile"):
        for name in ("package.json", "package-lock.json"):
            path = f"{folder}/{name}"
            data = json.loads(read(path))
            compare(path, data["version"])
            if name == "package-lock.json":
                compare(path, data["packages"][""]["version"])
    compare("mobile/app.json", json.loads(read("mobile/app.json"))["expo"]["version"])
    config = "desktop/src-tauri/tauri.conf.json"
    compare(config, json.loads(read(config))["version"])

    if not has_notes(read("CHANGELOG.md"), version, strict):
        errors.append(f"CHANGELOG.md: missing release notes for {version}")

    docs = root / "docs"
    pages = {root / "README.md", docs / "ARCHITECTURE.md"}
    pages.update(p for p in docs.rglob("*.md")
                 if re.search("architecture|design", p.relative_to(docs).as_posix(), re.I))
    template = docs / "custom-core-template.md"
    schema = docs / "custom-core.schema.json"
    if template.exists() != schema.exists():
        errors.append("Custom core requires both template and schema")
    elif template.exists():
        pages.add(template)
        data = json.loads(read(schema))
        if not isinstance(data, dict) or not data:
            errors.append(f"{schema.name}: expected a non-empty JSON object")

    for page in sorted(pages):
        text = read(page)
        name = page.relative_to(root)
        if not text.strip() or (page == template and not re.search(r"^# +\S", text, re.M)):
            errors.append(f"{name}: missing Markdown content or template title")
        if OLD_NAME.search(text):
            errors.append(f"{name}: obsolete product name")
        for badge in re.findall(r"badge/v(\d+\.\d+\.\d+)-", text):
            compare(name, badge)
        for match in CURRENT.finditer(text):
            compare(name, match[1])
    for issue in links.check(root)["broken"]:
        errors.append("{file}:{line}: {target}: {error}".format(**issue))
    errors.extend(check_native_versions(
        root, version, baseline_ref=baseline_ref, strict=strict, candidate_tag=tag,
    ))
    return errors


def check_security(root=ROOT, now=None):
    """Validate SECURITY.md and the RFC 9116 security.txt."""
    missing = [p for p in ("VERSION", "SECURITY.md", SECURITY_TXT) if not (root / p).is_file()]
    if missing:
        return [f"{path}: missing" for path in missing]
    errors = []
    policy = (root / "SECURITY.md").read_text(encoding="utf-8")
    series = ".".join((root / "VERSION").read_text(encoding="utf-8").strip().split(".")[:2]) + ".x"
    if not re.search(rf"^\|[ \t]*`{re.escape(series)}`[^|]*\|[ \t]*Yes\b", policy, re.M):
        errors.append(f"SECURITY.md: {series} is not listed as supported")
    for label, pattern in (("private advisory link", re.escape(ADVISORY_URL)),
                           (f"{DISCLOSURE_DAYS}-day disclosure window", rf"\b{DISCLOSURE_DAYS}-day window"),
                           ("response targets", r"^## Response targets"),
                           ("safe harbor", r"^## Safe harbor")):
        if not re.search(pattern, policy, re.M | re.I):
            errors.append(f"SECURITY.md: missing {label}")

    fields = {}
    for line in (root / SECURITY_TXT).read_text(encoding="utf-8").splitlines():
        if not line.strip() or line.startswith("#"):
            continue
        name, found, value = line.partition(":")
        if not found or not value.strip():
            errors.append(f"{SECURITY_TXT}: malformed line {line!r}")
            continue
        fields.setdefault(name.strip().lower(), []).append(value.strip())
    for name in ("Contact", "Expires", "Preferred-Languages", "Policy", "Canonical"):
        if name.lower() not in fields:
            errors.append(f"{SECURITY_TXT}: missing {name}")
    for name in ("Expires", "Preferred-Languages"):
        if len(fields.get(name.lower(), [])) > 1:
            errors.append(f"{SECURITY_TXT}: {name} must appear once")
    for name in ("contact", "policy", "canonical"):
        for value in fields.get(name, []):
            if not value.startswith("https://"):
                errors.append(f"{SECURITY_TXT}: {name} must be an https URL (no personal email)")
    if "contact" in fields and ADVISORY_URL not in fields["contact"]:
        errors.append(f"{SECURITY_TXT}: Contact must include {ADVISORY_URL}")
    for value in fields.get("expires", []):
        try:
            expires = datetime.fromisoformat(value.replace("Z", "+00:00").replace("z", "+00:00"))
        except ValueError:
            expires = None
        if expires is None or expires.tzinfo is None:
            errors.append(f"{SECURITY_TXT}: Expires is not an RFC 3339 date-time")
        elif expires <= (now or datetime.now(timezone.utc)):
            errors.append(f"{SECURITY_TXT}: expired on {value}")
    return errors


def check_workflow_pins(root=ROOT):
    """Require a full commit SHA (or image digest) on every non-local action."""
    folder = root / ".github" / "workflows"
    paths = sorted([*folder.glob("*.yml"), *folder.glob("*.yaml")])
    if not paths:
        return [".github/workflows: no workflow files found"]
    errors = []
    for path in paths:
        text = path.read_text(encoding="utf-8")
        for match in USES.finditer(text):
            ref = match[1]
            start = text.rfind("\n", 0, match.start(1)) + 1
            if text[start:].lstrip().startswith("#") or ref.startswith("./"):
                continue
            if not PINNED.fullmatch(ref):
                line = text.count("\n", 0, start) + 1
                errors.append(f"{path.relative_to(root).as_posix()}:{line}: unpinned action {ref}")
    return errors


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--strict-release", action="store_true")
    parser.add_argument("--tag", default="")
    parser.add_argument("--baseline-ref", default=None, help="Baseline git tag/ref for native build-number checks")
    args = parser.parse_args()
    try:
        errors = check(strict=args.strict_release, tag=args.tag, baseline_ref=args.baseline_ref)
        errors += check_security() + check_workflow_pins()
    except (OSError, ValueError, KeyError, TypeError) as exc:
        errors = [f"Invalid release input: {exc}"]
    for error in errors:
        print(error)
    if not errors:
        print("Release documentation OK")
    return int(bool(errors))


if __name__ == "__main__":
    raise SystemExit(main())
