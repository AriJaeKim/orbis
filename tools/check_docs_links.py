#!/usr/bin/env python3
"""Check internal Markdown links and heading anchors in the top-level docs.

Stdlib only, no network. Scans README.md, CONTRIBUTING.md, SECURITY.md,
CHANGELOG.md and docs/**/*.md. External links (http, https, mailto, ...) are
skipped; relative file paths and #heading-slug anchors (GitHub-style slugs)
must resolve. Exit status 1 when any link is broken.
"""

import argparse
import json
import os
import re
import stat
import string
import sys
from pathlib import Path
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[1]
TOP_LEVEL = ("README.md", "CONTRIBUTING.md", "SECURITY.md", "CHANGELOG.md")
FENCE = re.compile(r"^\s{0,3}(`{3,}|~{3,})")
HEADING = re.compile(r"^\s{0,3}(#{1,6})[ \t]+(.*?)(?:[ \t]+#+)?[ \t]*$")
QUOTE_PREFIX = re.compile(r"^(?:[ \t]*>[ \t]?)*")
LIST_ITEM = re.compile(r"^[ \t]*(?:[-+*]|\d{1,9}[.)])(?:[ \t]+|$)")
TABLE_DIVIDER = re.compile(r"\s*\|?\s*:?-+:?\s*(?:\|\s*:?-+:?\s*)*\|?\s*")
BLOCK_RULE = re.compile(r"^[ \t]*(?:=+|-+|(?:\*[ \t]*){3,}|(?:_[ \t]*){3,}|(?:-[ \t]*){3,})[ \t]*$")
# Consume escaped backslashes and backticks before considering an opening run.
INLINE_CODE = re.compile(r"\\[\\`]|(?<!`)(`+)(?!`)(.+?)(?<!`)\1(?!`)", re.S)
ESCAPE = re.compile(r"\\([" + re.escape(string.punctuation) + r"])")
INLINE_LINK = re.compile(r"!?\[((?:[^\[\]]|\[[^\]]*\])*)\]\(\s*")
LINK_END = re.compile(r"""(?:\s+(?:"[^"]*"|'[^']*'))?\s*\)""")
REF_DEF = re.compile(r"^\s{0,3}\[[^\]]+\]:\s*(<[^>]*>|\S+)")
HTML_ANCHOR = re.compile(r"""<a\s[^>]*?(?:id|name)\s*=\s*["']([^"']+)["']""", re.I)
SKIP_SCHEME = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*:")  # http:, https:, mailto:, etc.
_REPARSE_ATTR = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)


def _is_link_or_junction(path):
    """Return True for POSIX/Windows symlinks and Windows directory junctions/reparse points."""
    if path.is_symlink() or getattr(path, "is_junction", lambda: False)():
        return True
    try:
        info = path.lstat()
    except FileNotFoundError:
        return False
    return stat.S_ISLNK(info.st_mode) or bool(getattr(info, "st_file_attributes", 0) & _REPARSE_ATTR)


def _has_symlink_component(candidate, resolved_root):
    """Return True if candidate or any parent below resolved_root is a symlink or junction."""
    cur = candidate
    while True:
        try:
            if _is_link_or_junction(cur):
                return True
        except OSError:
            return True
        if cur == resolved_root or cur.parent == cur:
            break
        cur = cur.parent
    return False


def _is_within_root(path, resolved_root, *, allow_symlink=False):
    if not allow_symlink and _has_symlink_component(path, resolved_root):
        return None
    try:
        resolved = path.resolve()
    except OSError:
        return None
    if not resolved.is_relative_to(resolved_root):
        return None
    return resolved


def doc_files(root):
    resolved_root = root.resolve()
    files = []
    for n in TOP_LEVEL:
        p = resolved_root / n
        if not _is_link_or_junction(p) and p.is_file() and _is_within_root(p, resolved_root) is not None:
            files.append(p)
    docs_dir = resolved_root / "docs"
    if docs_dir.is_dir() and not _is_link_or_junction(docs_dir) and _is_within_root(docs_dir, resolved_root) is not None:
        docs_found = []
        for folder, dirs, names in os.walk(docs_dir, followlinks=False):
            folder_path = Path(folder)
            dirs[:] = sorted(d for d in dirs if not _is_link_or_junction(folder_path / d))
            for name in sorted(names):
                if not name.endswith(".md"):
                    continue
                p = folder_path / name
                if not _is_link_or_junction(p) and p.is_file() and _is_within_root(p, resolved_root) is not None:
                    docs_found.append(p)
        files.extend(sorted(docs_found))
    return files


def strip_code(lines):
    """Yield (lineno, text) for lines outside fenced code blocks."""
    fence = None
    for no, line in enumerate(lines, 1):
        m = FENCE.match(line)
        if fence:
            if (
                m
                and m.group(1)[0] == fence[0]
                and len(m.group(1)) >= len(fence)
                and line[m.end() :].strip(" \t") == ""
            ):
                fence = None
            continue
        if m:
            fence = m.group(1)
            continue
        yield no, line


def code_spans(text, *, keep_text=False):
    def replace(match):
        if not match[1]:
            return match[0]
        return match[2] if keep_text else "\n" * match[0].count("\n")

    return INLINE_CODE.sub(replace, text)


def markdown_lines(text):
    """Keep original headings and line numbers while masking code spans within a paragraph."""
    block = []
    previous, quote_depth = 0, 0
    table = False

    def scrub():
        paragraph = "\n".join(line for _, line in block)
        clean = code_spans(paragraph)
        for (no, line), visible in zip(block, clean.split("\n")):
            yield no, line, visible

    for no, line in strip_code(text.splitlines()):
        prefix = QUOTE_PREFIX.match(line)[0]
        depth = prefix.count(">")
        content = line[len(prefix):]
        standalone = HEADING.match(content) or BLOCK_RULE.match(content)
        boundary = (no != previous + 1 or not content.strip() or standalone
                    or depth != quote_depth or LIST_ITEM.match(content))
        if boundary:
            table = False
        elif block and "|" in content and TABLE_DIVIDER.fullmatch(content):
            # A table row is its own inline context, even without outer pipes.
            table = True
        if block and (boundary or table):
            yield from scrub()
            block.clear()
        previous, quote_depth = no, depth
        if standalone or table:
            yield no, line, code_spans(line)
        elif content.strip():
            block.append((no, line))
    if block:
        yield from scrub()


def inline_links(line):
    """Yield the opening match, end offset and complete destination of each link or image."""
    pos = 0
    while match := INLINE_LINK.search(line, pos):
        pos = start = match.end()
        if line.startswith("<", start):
            end = line.find(">", start) + 1
            if not end:
                continue
        else:
            depth = 0
            end = start
            while end < len(line) and not line[end].isspace():
                if escape := ESCAPE.match(line, end):
                    end = escape.end()
                    continue
                if line[end] == "(":
                    depth += 1
                elif line[end] == ")":
                    if not depth:
                        break
                    depth -= 1
                end += 1
            if depth:
                continue
        if closing := LINK_END.match(line, end):
            pos = closing.end()
            yield match, pos, line[start:end]


def slugify(text):
    parts = []
    pos = 0
    for match, end, _ in inline_links(text):
        parts.extend((text[pos:match.start()], match[1]))
        pos = end
    text = "".join(parts) + text[pos:]
    text = code_spans(text, keep_text=True)
    text = re.sub(r"<[^>]+>", "", text)
    text = text.replace("*", "").replace("~", "")
    text = text.strip().lower()
    text = re.sub(r"[^\w\- ]", "", text)
    return text.replace(" ", "-")


def anchors_of(path, cache):
    if path in cache:
        return cache[path]
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        cache[path] = None
        return None
    seen, found = {}, set()
    for _, line, visible in markdown_lines(text):
        m = HEADING.match(line)
        if m:
            slug = slugify(m.group(2))
            n = seen.get(slug, 0)
            seen[slug] = n + 1
            found.add(slug if n == 0 else f"{slug}-{n}")
        found.update(HTML_ANCHOR.findall(visible))
    cache[path] = found
    return found


def extract_links(path):
    out = []
    text = path.read_text(encoding="utf-8")
    for no, _, scrubbed in markdown_lines(text):
        targets = [target for _, _, target in inline_links(scrubbed)]
        ref = REF_DEF.match(scrubbed)
        if ref:
            targets.append(ref.group(1))
        for t in targets:
            if t.startswith("<") and t.endswith(">"):
                t = t[1:-1]
            out.append((no, ESCAPE.sub(r"\1", t)))
    return out


def check_link(src, target, root, cache):
    """Return an error string, or None when the link resolves."""
    if not target:
        return None
    if re.match(r"^[A-Za-z]:", target):
        return "path escapes repository root"
    if SKIP_SCHEME.match(target) or target.startswith("//"):
        return None
    resolved_root = root.resolve()
    base, _, frag = target.partition("#")
    base = unquote(base.partition("?")[0])
    frag = unquote(frag)
    if not base:
        dest = _is_within_root(src, resolved_root)
        if dest is None:
            return "path escapes repository root"
    else:
        if "\\" in base or re.match(r"^[A-Za-z]:", base):
            return "path escapes repository root"
        candidate = (resolved_root / base.lstrip("/")) if base.startswith("/") else (src.parent / base)
        if _has_symlink_component(candidate, resolved_root):
            return "symlink target not allowed"
        dest = _is_within_root(candidate, resolved_root)
        if dest is None:
            return "path escapes repository root"
        if not dest.exists():
            return "file not found"
    if frag and dest.is_file() and dest.suffix.lower() == ".md":
        want = frag.lower()
        if want.startswith("l") and re.fullmatch(r"l\d+(c\d+)?(-l\d+(c\d+)?)?", want):
            return None  # GitHub line-range anchor
        anchors = anchors_of(dest, cache)
        if anchors is None:
            return "unreadable target file"
        if frag not in anchors and want not in anchors:
            return f"anchor #{frag} not found"
    return None


def check(root=ROOT):
    resolved_root = root.resolve()
    cache, broken, total = {}, [], 0
    files = doc_files(resolved_root)
    for src in files:
        try:
            links = extract_links(src)
        except (OSError, UnicodeDecodeError):
            broken.append({"file": src.relative_to(resolved_root).as_posix(), "line": 0, "target": "", "error": "unreadable file"})
            continue
        for no, target in links:
            total += 1
            err = check_link(src, target, resolved_root, cache)
            if err:
                broken.append({"file": src.relative_to(resolved_root).as_posix(), "line": no, "target": target, "error": err})
    return {"files": len(files), "links": total, "broken": broken}


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--json", action="store_true", help="emit machine-readable JSON")
    ap.add_argument("--root", type=Path, default=ROOT, help="repository root (default: this repo)")
    args = ap.parse_args(argv)
    result = check(args.root.resolve())
    if args.json:
        print(json.dumps(result, indent=2))
    else:
        for b in result["broken"]:
            print(f"{b['file']}:{b['line']}: {b['error']}: {b['target']}")
        print(f"checked {result['links']} links in {result['files']} files: {len(result['broken'])} broken")
    return 1 if result["broken"] else 0


if __name__ == "__main__":
    sys.exit(main())
