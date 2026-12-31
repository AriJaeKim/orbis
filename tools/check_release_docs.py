"""Offline release metadata and documentation checks (Python 3.11+)."""

import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import re
import sys
import tomllib

if __package__:
    from . import check_docs_links as links
else:
    _TOOLS_DIR = str(Path(__file__).resolve().parent)
    if _TOOLS_DIR not in sys.path:
        sys.path.insert(0, _TOOLS_DIR)
    import check_docs_links as links

ROOT = Path(__file__).resolve().parents[1]
VERSION = r"\d+\.\d+\.\d+(?:-[\w.-]+)?"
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


def check(root=ROOT, strict=False, tag=""):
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
    args = parser.parse_args()
    try:
        errors = check(strict=args.strict_release, tag=args.tag)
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
