"""Audit the serde direction policy for persisted stores: strict on the way in, tolerant on disk.

An inbound HTTP request is checked with #[serde(deny_unknown_fields)] so a typo is refused. A persisted store
(toggles.json, schedules.json, config.json, balance_input.json) must not be: a newer release may add a field,
and after a downgrade the older reader would refuse the whole file and fail to start.

The audit reads the Rust sources without compiling them. From each store's declared roots (the type the file
deserializes into, or the function that reads it) it follows every type name used in a body and reports each
reachable type that denies unknown fields. tests/fixtures/store_compat/policy.json lists the ones that already
existed; that list may only shrink, row by row, against the merge base (allowlist_growth). A name that several
types share resolves to the same file first, then the same crate, then every crate, and `use path::Row as Stored`
makes Stored lead to every Row, so the audit over-reports rather than misses.

    python -I -X utf8 tools/serde_compat.py [--json]

Exit 0 when the strict persisted types are exactly the allowlisted ones, 1 otherwise.
"""
import sys

sys.dont_write_bytecode = True

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
try:
    from tools.ratchet_history import matches_pin
finally:
    sys.path.pop(0)

POLICY_PATH = "tests/fixtures/store_compat/policy.json"
POLICY_FILE = ROOT / POLICY_PATH
# SHA-256 of the allowlist the policy was adopted with (allowlist_sha256). It stands in for the base only on
# the branch that adds the policy file; afterwards the merge base holds the list to compare with.
INITIAL_SHA256 = "98bb45ae54bfe0679c26e86d492d58d79218bf5540218e129cbe53ac77412b9c"
BASE_REFS = ("origin/dev", "origin/main", "dev", "main")
REF = re.compile(r"[A-Za-z0-9_][\w./-]{0,199}", re.ASCII)
SOURCE_ROOTS = ("rust/crates", "desktop/src-tauri/src")
DENY = "deny_unknown_fields"
ITEM = re.compile(r"\b(struct|enum|type|fn)\s+([A-Za-z_]\w*)")
NAME = re.compile(r"\b[A-Z]\w*")
OWNER = re.compile(r"([A-Za-z_]\w*)\s*::\s*$")
# Visibility and qualifiers between an item's attributes and its keyword (literals are blank by then).
PREFIX = re.compile(r"(?:\bpub(?:\([^)]*\))?\s+)?(?:\b(?:const|async|unsafe|extern)\s+)*\Z")
# Rust allows whitespace between the tokens of an attribute: `# [serde(deny_unknown_fields)]`.
ATTRIBUTE = re.compile(r"#\s*\[")
USE = re.compile(r"\buse\s+(?=[\w:{*])([^;]*);")
RENAME = re.compile(r"\b(?:r#)?([A-Za-z_]\w*)\s+as\s+(?:r#)?([A-Za-z_]\w*)")
FIELD = re.compile(r"(?:^|[{,])\s*(?:pub(?:\([^)]*\))?\s+)?(?:r#)?([a-z_]\w*)\s*:(?!:)")


class AuditError(Exception):
    """The policy file or the sources do not have the shape the audit needs."""


# The start of a comment or string, or a whole char literal (a lifetime has no closing quote).
TOKEN = re.compile(r"""//|/\*|\bb?r\#*"|"|'(?:\\[^']*|[^'\\])'""", re.X)
BLOCK_EDGE = re.compile(r"/\*|\*/")
STRING_REST = re.compile(r'(?:\\.|[^"\\])*"', re.S)


def _blank(literal):
    return "".join(c if c == "\n" else " " for c in literal)


def strip_comments(text):
    """Rust source with comments and string and char literals blanked, same length, so offsets still line up
    and a brace inside a literal cannot unbalance the item it sits in."""
    out, pos, size = [], 0, len(text)
    while True:
        token = TOKEN.search(text, pos)
        if not token:
            out.append(text[pos:])
            return "".join(out)
        start, kind = token.start(), token.group()
        if kind == "//":
            end = text.find("\n", start)
            end = size if end < 0 else end
        elif kind == "/*":
            depth, end = 1, token.end()
            while depth:
                edge = BLOCK_EDGE.search(text, end)
                if not edge:
                    end = size
                    break
                depth += 1 if edge.group() == "/*" else -1
                end = edge.end()
        elif kind == '"':
            closed = STRING_REST.match(text, token.end())
            end = closed.end() if closed else size
        elif kind.endswith('"'):
            close = text.find('"' + "#" * kind.count("#"), token.end())
            end = size if close < 0 else close + 1 + kind.count("#")
        else:
            end = token.end()
        out.append(text[pos:start])
        out.append(_blank(text[start:end]))
        pos = end


def _matching(text, start, opener, closer):
    """Offset just past the bracket that closes the one at start (literals are already blank)."""
    depth, i = 0, start
    while i < len(text):
        ch = text[i]
        if ch == opener:
            depth += 1
        elif ch == closer:
            depth -= 1
            if depth == 0:
                return i + 1
        i += 1
    raise AuditError("unbalanced %s" % opener)


def _attributes(text):
    """Every outer attribute as (start, end), in order."""
    spans, i = [], 0
    while True:
        found = ATTRIBUTE.search(text, i)
        if not found:
            return spans
        i = _matching(text, found.end() - 1, "[", "]")
        spans.append((found.start(), i))


def _renames(text):
    """Every `use path::Name as Alias;` as (alias, name, offset). `Name::{self as Alias}` names Name."""
    for clause in USE.finditer(text):
        tree = clause.group(1)
        for match in RENAME.finditer(tree):
            name, alias = match.groups()
            if name == "self":
                depth, i, name = 0, match.start(), None
                while i and name is None:
                    i -= 1
                    depth += {"}": 1, "{": -1}.get(tree[i], 0)
                    if depth < 0:
                        owner = OWNER.search(tree, 0, i)
                        name = owner.group(1) if owner else ""
            if name and alias != "_":
                yield alias, name, clause.start(1) + match.start()


def _body(text, kind, after):
    """The text that can name other types: a braced or tuple body, an alias target, or a function with its
    signature. Stops at the end of the item."""
    if kind == "type":
        end = text.find(";", after)
        return text[after:len(text) if end < 0 else end]
    i = after
    while i < len(text):
        ch = text[i]
        if ch == "{":
            return text[after:_matching(text, i, "{", "}")]
        if ch == "(" and kind != "fn":
            return text[after:_matching(text, i, "(", ")")]
        if ch == ";":
            return text[after:i]
        if ch == "(":
            i = _matching(text, i, "(", ")")
            continue
        i += 1
    return text[after:]


def parse_source(path, text):
    """Items of one file: {"file", "crate", "kind", "name", "strict", "body", "line", "modules"}. A renamed
    import is an item of kind "use" whose body is the imported name. Raises AuditError when a
    deny_unknown_fields is not in an attribute attached to a struct or enum, so a parsing gap cannot hide one."""
    text = strip_comments(text)
    try:
        return _parse(path, text)
    except AuditError as error:
        raise AuditError("%s: %s" % (path, error)) from None


def _parse(path, text):
    attrs = _attributes(text)
    strict_attrs = {span for span in attrs if DENY in text[span[0]:span[1]]}
    used, by_end = set(), {}
    renames = list(_renames(text))
    # Aliases of a module: `Alias::Row` names a type, where `Enum::Variant` does not.
    modules = frozenset(alias for alias, name, _ in renames if not name[0].isupper())
    items = [{"file": path, "crate": _crate(path), "kind": "use", "name": alias, "strict": False, "body": name,
              "line": text.count("\n", 0, at) + 1, "modules": modules} for alias, name, at in renames]
    for span in attrs:
        by_end[span[1]] = span
    for match in ITEM.finditer(text):
        kind, name = match.groups()
        # Walk back over visibility and the attributes that sit directly above the item.
        head = match.start()
        window = max(0, head - 120)
        cursor = PREFIX.search(text, window, head).start()
        strict = False
        while True:
            while cursor and text[cursor - 1].isspace():
                cursor -= 1
            span = by_end.get(cursor)
            if span is None:
                break
            if span in strict_attrs:
                strict = True
                used.add(span)
            cursor = span[0]
        if strict and kind not in ("struct", "enum"):
            raise AuditError("deny_unknown_fields on %s %s" % (kind, name))
        items.append({"file": path, "crate": _crate(path), "kind": kind, "name": name, "strict": strict,
                      "body": _body(text, kind, match.end()), "line": text.count("\n", 0, head) + 1,
                      "modules": modules})
    stray = [span[0] for span in strict_attrs - used]
    stray += [at.start() for at in re.finditer(DENY, text)
              if not any(start <= at.start() < end for start, end in strict_attrs)]
    if stray:
        line = text.count("\n", 0, min(stray)) + 1
        raise AuditError("line %d: deny_unknown_fields is not attached to a struct or enum" % line)
    return items


def _crate(path):
    parts = path.split("/")
    return "/".join(parts[:3]) if parts[:2] == ["rust", "crates"] else "/".join(parts[:2])


def _is_test_file(path):
    name = path.rsplit("/", 1)[-1]
    return "/tests/" in path or "/benches/" in path or name == "tests.rs" or name.endswith("_tests.rs")


def load_index(root=ROOT):
    """Every struct, enum, alias and function in the shipped Rust sources."""
    items = []
    for base in SOURCE_ROOTS:
        for file in sorted((Path(root) / base).rglob("*.rs")):
            path = file.relative_to(root).as_posix()
            if "/target/" in path or _is_test_file(path):
                continue
            items.extend(parse_source(path, file.read_text(encoding="utf-8")))
    return items


def _resolve(name, origin, by_name):
    found = [item for item in by_name.get(name.lstrip(":"), ()) if item["kind"] != "fn"]
    if origin["kind"] == "use" or name.startswith("::"):
        # An import or a path names a type in another module, so the file it is used in gets no preference.
        return [item for item in found if item is not origin]
    for same in (lambda item: item["file"] == origin["file"], lambda item: item["crate"] == origin["crate"]):
        near = [item for item in found if same(item)]
        if near:
            return near
    return found


def _without_variants(body):
    """An enum body with each variant's own name removed, so only the types its variants carry remain."""
    out, depth, expect, i = [], 0, False, 0
    while i < len(body):
        ch = body[i]
        if ch in "{(<[":
            depth += 1
            expect = depth == 1 and ch == "{"
        elif ch in "})>]":
            depth -= 1
        elif ch == "," and depth == 1:
            expect = True
        elif expect and (ch.isalpha() or ch == "_"):
            while i < len(body) and (body[i].isalnum() or body[i] == "_"):
                i += 1
            expect = False
            continue
        elif not ch.isspace():
            expect = False
        out.append(ch)
        i += 1
    return "".join(out)


def used_names(item):
    """Capitalised names an item's body uses as types. Attributes, an enum's own variant names and the
    `Variant` in `Enum::Variant` are left out, since none of them names a type that is deserialized. A name
    reached through a module path (`rows::Row`) comes back as `::Row`."""
    body, modules = item["body"], item.get("modules", ())
    for start, end in reversed(_attributes(body)):
        body = body[:start] + " " * (end - start) + body[end:]
    if item["kind"] == "enum":
        body = _without_variants(body)
    names = set()
    for match in NAME.finditer(body):
        owner = OWNER.search(body, max(0, match.start() - 80), match.start())
        if not (owner and owner.group(1)[0].isupper() and owner.group(1) not in modules):
            names.add(("::" if owner and owner.group(1) != "self" else "") + match.group())
    return sorted(names)


def reachable(roots, index):
    """Types reachable from roots through the names their bodies use (roots included when they are types),
    following renamed imports. Each returned item carries "via", the chain of names that led to it."""
    by_name = {}
    for item in index:
        by_name.setdefault(item["name"], []).append(item)
    seen, queue, order = set(), [(item, item["name"]) for item in roots], []
    while queue:
        item, via = queue.pop(0)
        key = (item["file"], item["kind"], item["name"], item["line"])
        if key in seen:
            continue
        seen.add(key)
        if item["kind"] not in ("fn", "use"):
            order.append(dict(item, via=via))
        for name in used_names(item):
            queue.extend((found, via + " > " + name.lstrip(":")) for found in _resolve(name, item, by_name))
    return order


def find_item(index, file, name, kinds):
    found = [item for item in index if item["file"] == file and item["name"] == name and item["kind"] in kinds]
    if len(found) != 1:
        raise AuditError("%s: expected one %s named %s, found %d" % (file, "/".join(kinds), name, len(found)))
    return found[0]


def field_names(item):
    """Field names declared in a struct body (serde renames are not applied)."""
    body = item["body"]
    inner = body[body.find("{") + 1:body.rfind("}")]
    # Blank attributes and nested generics so only `name: Type` pairs remain.
    for start, end in reversed(_attributes(inner)):
        inner = inner[:start] + " " * (end - start) + inner[end:]
    return FIELD.findall(inner)


def load_policy(path=POLICY_FILE):
    try:
        return _policy(Path(path).read_text(encoding="utf-8"))
    except OSError as error:
        raise AuditError("policy unreadable: %s" % error) from None


def _policy(text):
    try:
        policy = json.loads(text)
    except ValueError as error:
        raise AuditError("policy unreadable: %s" % error) from None
    if not isinstance(policy, dict) or policy.get("schema_version") != 1 \
            or not isinstance(policy.get("stores"), dict) or not policy["stores"] \
            or not isinstance(policy.get("strict_persisted_allowlist"), list) \
            or not isinstance(policy.get("strict_request_dtos"), list):
        raise AuditError("policy has an unexpected shape")
    return policy


def allowlist_keys(policy):
    return sorted({(str(row.get("store")), str(row.get("file")), str(row.get("type")))
                   for row in policy["strict_persisted_allowlist"] if isinstance(row, dict)})


def allowlist_sha256(policy):
    return hashlib.sha256(json.dumps(allowlist_keys(policy), separators=(",", ":")).encode("ascii")).hexdigest()


def allowlist_growth(policy, base):
    """Allowlist rows of policy that the base policy lacks; any makes the list grow. Membership is compared,
    not the count, so swapping one exception for another is growth too. base None means the base has no policy
    file: then the list must be the adopted one (INITIAL_SHA256) and anything else raises AuditError."""
    keys = allowlist_keys(policy)
    if base is None:
        if allowlist_sha256(policy) != INITIAL_SHA256:
            raise AuditError("the base has no policy and the allowlist is not the adopted one")
        return []
    old = set(allowlist_keys(base))
    return [key for key in keys if key not in old]


def base_policy(root=ROOT, ref=None):
    """The policy at the merge base of HEAD and the target branch, or None when that commit has no policy file.
    The branch is ref, else SERDE_POLICY_BASE_REF, else origin/GITHUB_BASE_REF, else the first of BASE_REFS
    that exists. AuditError when git or every candidate ref is missing, which CI must treat as a failure."""
    ref = ref or os.environ.get("SERDE_POLICY_BASE_REF")
    target = os.environ.get("GITHUB_BASE_REF")
    refs = [ref] if ref else ["origin/" + target] if target else list(BASE_REFS)

    def git(*args):
        try:
            done = subprocess.run(["git", "-C", str(root), *args], capture_output=True, text=True,
                                  encoding="utf-8", timeout=60)
        except (OSError, subprocess.SubprocessError) as error:
            raise AuditError("git unavailable: %s" % error) from None
        return done.returncode, done.stdout

    for ref in refs:
        code, base = git("merge-base", "HEAD", ref) if REF.fullmatch(ref) else (1, "")
        if code == 0 and base.strip():
            break
    else:
        raise AuditError("no merge base with %s; fetch the base branch or set SERDE_POLICY_BASE_REF"
                         % " or ".join(refs))
    code, listed = git("ls-tree", base.strip(), "--", POLICY_PATH)
    if code != 0:
        raise AuditError("cannot read the tree of %s" % base.strip())
    if not listed.strip():
        # A rollup can adopt and then shrink the policy before it lands on the base.
        # Only a pinned historical inventory may establish the starting point.
        code, commits = git("log", "--format=%H", "HEAD", "--", POLICY_PATH)
        if code:
            raise AuditError("cannot read policy history")
        for commit in commits.splitlines():
            code, text = git("show", "%s:%s" % (commit, POLICY_PATH))
            if not code:
                initial = _policy(text)
                if matches_pin(commit, POLICY_PATH, allowlist_sha256(initial), INITIAL_SHA256):
                    return initial
        return None
    code, text = git("show", "%s:%s" % (base.strip(), POLICY_PATH))
    if code != 0:
        raise AuditError("cannot read the policy at %s" % base.strip())
    return _policy(text)


def _key(store, item):
    return (store, item["file"], item["name"])


def audit(policy=None, index=None, root=ROOT):
    """Compare the strict types reachable from each persisted store with the allowlist.

    Returns {"ok", "new_strict", "stale_allowlist", "loose_request_dtos", "persisted_request_dtos",
    "strict_roots", "found"}; each list holds {"store", "file", "type"} rows (no store for request DTOs)."""
    policy = load_policy() if policy is None else policy
    index = load_index(root) if index is None else index
    found, strict_roots, persisted = {}, {}, {}
    for store, spec in sorted(policy["stores"].items()):
        roots = []
        for entry in spec.get("roots", ()):
            kinds = ("fn",) if "fn" in entry else ("struct", "enum", "type")
            roots.append(find_item(index, entry["file"], entry.get("fn") or entry["type"], kinds))
        if not roots:
            raise AuditError("%s: no roots declared" % store)
        strict_roots[store] = any(item["strict"] for item in roots)
        for item in reachable(roots, index):
            persisted.setdefault((item["file"], item["name"]), store)
            if item["strict"]:
                found[_key(store, item)] = {"store": store, "file": item["file"], "type": item["name"],
                                            "via": item["via"]}
    allowed = {}
    for row in policy["strict_persisted_allowlist"]:
        key = (row.get("store"), row.get("file"), row.get("type"))
        if key in allowed or not all(isinstance(part, str) and part for part in key):
            raise AuditError("allowlist entry is malformed or repeated: %r" % (row,))
        allowed[key] = {"store": key[0], "file": key[1], "type": key[2]}
    loose, crossed = [], []
    for row in policy["strict_request_dtos"]:
        item = find_item(index, row["file"], row["type"], ("struct", "enum"))
        if not item["strict"]:
            loose.append({"file": row["file"], "type": row["type"]})
        if (row["file"], row["type"]) in persisted:
            crossed.append({"file": row["file"], "type": row["type"], "store": persisted[row["file"], row["type"]]})
    result = {
        "new_strict": [found[key] for key in sorted(found) if key not in allowed],
        "stale_allowlist": [allowed[key] for key in sorted(allowed) if key not in found],
        "loose_request_dtos": loose, "persisted_request_dtos": crossed,
        "strict_roots": strict_roots, "found": [found[key] for key in sorted(found)],
    }
    result["ok"] = not (result["new_strict"] or result["stale_allowlist"] or loose or crossed)
    return result


def main(argv=None):
    ap = argparse.ArgumentParser(description="Audit deny_unknown_fields on persisted store types.")
    ap.add_argument("--json", action="store_true", help="print the whole result as JSON")
    a = ap.parse_args(argv)
    try:
        result = audit()
    except AuditError as error:
        print("serde_compat: %s" % error, file=sys.stderr)
        return 1
    if a.json:
        print(json.dumps(result, indent=2, sort_keys=True))
    else:
        for label, rows in (("new strict persisted type (drop deny_unknown_fields)", result["new_strict"]),
                            ("allowlist entry no longer needed (remove it)", result["stale_allowlist"]),
                            ("request DTO lost deny_unknown_fields", result["loose_request_dtos"]),
                            ("request DTO is also persisted", result["persisted_request_dtos"])):
            for row in rows:
                print("%s: %s %s" % (label, row["file"], row["type"]))
        print("serde direction policy: %s (%d baselined strict persisted type(s))" % (
            "ok" if result["ok"] else "FAILED", len(result["found"])))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
