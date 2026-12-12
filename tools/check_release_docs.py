"""Offline release metadata and documentation checks (Python 3.11+)."""

import argparse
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--strict-release", action="store_true")
    parser.add_argument("--tag", default="")
    args = parser.parse_args()
    try:
        errors = check(strict=args.strict_release, tag=args.tag)
    except (OSError, ValueError, KeyError, TypeError) as exc:
        errors = [f"Invalid release input: {exc}"]
    for error in errors:
        print(error)
    if not errors:
        print("Release documentation OK")
    return int(bool(errors))


if __name__ == "__main__":
    raise SystemExit(main())
