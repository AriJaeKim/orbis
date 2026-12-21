"""Declared Rust module-tree walker, reference extractor, and internal module classifier."""
from pathlib import Path
import re
import tomllib

from tools.internal_module_rust_strip import (
    _IDENT_RE,
    _balanced_end,
    _consume_cfg_item,
    _consume_semi_stmt,
    _match_attr_at,
    _skip_qualifiers,
    _skip_ws,
    _strip_comments_and_strings,
    strip_cfg_test,
    strip_rust,
    strip_rust_comments_and_strings,
)
from tools.wiring_ratchet import LIVE, ROOT

BUILT = "Built / Unwired"
RUST_TARGETS = (
    ("fw-daemon", "Rust internal modules (fw-daemon)"),
    ("fw-core", "Rust internal modules (fw-core)"),
    ("fw-meters", "Rust internal modules (fw-meters)"),
)

_PATH_ATTR_RE = re.compile(r'^path\s*=\s*"([^"]+)"$')
_INCLUDE_RE = re.compile(r'\binclude\s*!\s*\(\s*"([^"]+)"\s*,?\s*\)')
_INLINE_MOD_RE = re.compile(r"(?<!r#)\bmod\s+([A-Za-z_]\w*)\s*\{")
_SUPER_CHAIN_RE = re.compile(r"(?<!\w)(?<!::)((?:super\s*::\s*)+)(\w+)")
_SUPER_GROUP_RE = re.compile(r"\buse\s+((?:super\s*::\s*)+)\{([^;]+)\}\s*;")
_PUB_ITEM_KINDS = frozenset({"fn", "struct", "enum", "union", "trait", "type", "const", "static"})

__all__ = [
    "BUILT",
    "RUST_TARGETS",
    "rust_internal_modules",
    "strip_cfg_test",
    "strip_rust",
    "strip_rust_comments_and_strings",
]


def _resolve_placeholder(val, strings):
    if strings is not None and val.startswith("__S") and val.endswith("__"):
        idx = int(val[3:-2])
        if 0 <= idx < len(strings):
            return strings[idx]
    return val


def _scan_rust_mod_scope(scope_text, strings=None):
    """Scan top-level items of a Rust module scope after test stripping."""
    ext_mods, inline_mods, pub_uses, pub_items = [], [], [], set()
    pos, n = 0, len(scope_text)
    while pos < n:
        pos = _skip_ws(scope_text, pos)
        if pos >= n:
            break
        if scope_text[pos] == ";":
            pos += 1
            continue
        attrs = []
        while pos < n and scope_text[pos] == "#":
            attr = _match_attr_at(scope_text, pos)
            if attr is None:
                break
            is_inner, body, end = attr
            if not is_inner:
                attrs.append(body.strip())
            pos = _skip_ws(scope_text, end)
        if pos >= n:
            break
        path_attr = None
        has_macro_export = False
        for body in attrs:
            if m := _PATH_ATTR_RE.match(body):
                path_attr = _resolve_placeholder(m.group(1), strings)
            if body == "macro_export":
                has_macro_export = True
        kw, kw_start, kw_end, is_pub = _skip_qualifiers(scope_text, pos)
        if kw == "mod":
            name_pos = _skip_ws(scope_text, kw_end)
            if name_m := _IDENT_RE.match(scope_text, name_pos):
                mod_name = name_m.group(0)
                after = _skip_ws(scope_text, name_m.end())
                if is_pub:
                    pub_items.add(mod_name)
                if after < n and scope_text[after] == ";":
                    ext_mods.append((mod_name, path_attr))
                    pos = after + 1
                    continue
                if after < n and scope_text[after] == "{":
                    end = _balanced_end(scope_text, after, "{", "}")
                    inline_mods.append((mod_name, path_attr, scope_text[after + 1:end - 1]))
                    pos = end
                    continue
        elif kw == "use":
            end = _consume_semi_stmt(scope_text, kw_start)
            if is_pub:
                tree = scope_text[kw_end:end].rstrip().rstrip(";").strip()
                if tree:
                    pub_uses.append(tree)
            pos = end
            continue
        elif kw == "macro_rules":
            cur = _skip_ws(scope_text, kw_end)
            if cur < n and scope_text[cur] == "!":
                cur = _skip_ws(text=scope_text, pos=cur + 1)
                if (name_m := _IDENT_RE.match(scope_text, cur)) and has_macro_export:
                    pub_items.add(name_m.group(0))
            pos = _consume_cfg_item(scope_text, pos)
            continue
        elif kw in _PUB_ITEM_KINDS and is_pub:
            name_pos = _skip_ws(scope_text, kw_end)
            if kw == "static" and (mut_m := _IDENT_RE.match(scope_text, name_pos)) and mut_m.group(0) == "mut":
                name_pos = _skip_ws(scope_text, mut_m.end())
            if name_m := _IDENT_RE.match(scope_text, name_pos):
                pub_items.add(name_m.group(0))
        next_pos = _consume_cfg_item(scope_text, pos)
        pos = next_pos if next_pos > pos else pos + 1
    return ext_mods, inline_mods, pub_uses, pub_items


def _parse_group_heads(body):
    heads, depth, tok = set(), 0, []
    for ch in body + ",":
        if ch == "{":
            if depth == 0:
                head = "".join(tok).strip().rstrip(":").strip().split("::")[0].split(" as ")[0].strip()
                if head and head != "self":
                    heads.add(head)
                tok = []
            depth += 1
        elif ch == "}":
            depth -= 1
        elif ch == "," and depth == 0:
            head = "".join(tok).strip().split("::")[0].split(" as ")[0].strip()
            tok = []
            if head and head != "self":
                heads.add(head)
        elif depth == 0:
            tok.append(ch)
    return heads


def _extract_rust_refs(text, lib_depth, root_qual_re, root_group_re):
    outer_parts, inline_bodies, pos, n = [], [], 0, len(text)
    while pos < n:
        match = _INLINE_MOD_RE.search(text, pos)
        if not match:
            outer_parts.append(text[pos:])
            break
        outer_parts.append(text[pos:match.start()])
        brace_pos = match.end() - 1
        end = _balanced_end(text, brace_pos, "{", "}")
        inline_bodies.append(text[brace_pos + 1:end - 1])
        outer_parts.append(" ")
        pos = end
    outer = "".join(outer_parts)
    refs = {(m.group(1), m.group(2)) for m in root_qual_re.finditer(outer)}
    for m in root_group_re.finditer(outer):
        refs.update((m.group(1), head) for head in _parse_group_heads(m.group(2)))
    if lib_depth > 0:
        for m in _SUPER_CHAIN_RE.finditer(outer):
            if m.group(1).count("super") == lib_depth and m.group(2) not in ("super", "self", "crate"):
                refs.add(("crate", m.group(2)))
        for m in _SUPER_GROUP_RE.finditer(outer):
            if m.group(1).count("super") == lib_depth:
                refs.update(("crate", head) for head in _parse_group_heads(m.group(2)))
    for body in inline_bodies:
        refs.update(_extract_rust_refs(body, lib_depth + 1, root_qual_re, root_group_re))
    return refs


def _split_top_level_commas(text):
    items, depth, buf = [], 0, []
    for ch in text + ",":
        if ch == "{":
            depth += 1
            buf.append(ch)
        elif ch == "}":
            depth -= 1
            buf.append(ch)
        elif ch == "," and depth == 0:
            if item := "".join(buf).strip():
                items.append(item)
            buf = []
        else:
            buf.append(ch)
    return items


def _expand_use_tree(tree, prefix=()):
    for item in _split_top_level_commas(tree):
        brace = item.find("{")
        if brace >= 0:
            end = _balanced_end(item, brace, "{", "}")
            head = item[:brace].strip().rstrip(":").strip()
            segs = prefix + tuple(s.strip() for s in head.split("::") if s.strip())
            yield from _expand_use_tree(item[brace + 1:end - 1], segs)
            continue
        if " as " in item:
            path_part, alias = (part.strip() for part in item.rsplit(" as ", 1))
        else:
            path_part, alias = item.strip(), None
        segs = prefix + tuple(s.strip() for s in path_part.split("::") if s.strip())
        if not segs:
            continue
        if segs[-1] == "*":
            yield segs[:-1], "glob", None
        elif segs[-1] == "self":
            if len(segs) >= 2 and alias != "_":
                yield segs[:-1], "item", alias or segs[-2]
        elif alias != "_":
            yield segs, "item", alias or segs[-1]


def _resolve_child_mod_file(name, path_attr, path_attr_base, child_mod_base):
    if path_attr:
        candidate = (path_attr_base / path_attr).resolve()
        return candidate if candidate.is_file() else None
    for candidate in (child_mod_base / f"{name}.rs", child_mod_base / name / "mod.rs"):
        if candidate.is_file():
            return candidate.resolve()
    return None


def _crate_entrypoints(crate_dir):
    """Return (lib_entry_or_none, bin_entries) for a Rust crate."""
    lib_entry, bins, autobins = None, [], True
    manifest_path = crate_dir / "Cargo.toml"
    if manifest_path.is_file():
        try:
            manifest = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        except Exception:
            manifest = {}
        autobins = manifest.get("package", {}).get("autobins", True)
        if "path" in manifest.get("lib", {}):
            candidate = (crate_dir / manifest["lib"]["path"]).resolve()
            if candidate.is_file():
                lib_entry = candidate
        for item in manifest.get("bin", []):
            if "path" in item:
                candidate = (crate_dir / item["path"]).resolve()
                if candidate.is_file():
                    bins.append(candidate)
    if lib_entry is None and (crate_dir / "src/lib.rs").is_file():
        lib_entry = (crate_dir / "src/lib.rs").resolve()
    if autobins:
        if (crate_dir / "src/main.rs").is_file():
            bins.append((crate_dir / "src/main.rs").resolve())
        bin_dir = crate_dir / "src/bin"
        if bin_dir.is_dir():
            bins.extend(p.resolve() for p in sorted(bin_dir.glob("*.rs")))
            bins.extend(p.resolve() for p in sorted(bin_dir.glob("*/main.rs")))
    return lib_entry, sorted(set(bins))


def _walk_crate_tree(crate_dir, cident, root_qual_re, root_group_re, *, include_lib_as_lib=True):
    """Walk only declared non-test Rust modules starting from crate entrypoints."""
    lib_entry, bin_entries = _crate_entrypoints(crate_dir)
    indexed, visited, mod_exports_info = [], set(), {}
    lib_info = ([], [])

    def walk_scope(scope_text, strings, path_attr_base, child_mod_base, *,
                   is_lib, depth, owner_mod, mod_path, record_lib=False):
        ext_mods, inline_mods, pub_uses, pub_items = _scan_rust_mod_scope(scope_text, strings)
        if is_lib and mod_path:
            mod_exports_info[mod_path] = (pub_items, pub_uses)
        if record_lib:
            lib_info[0].extend(name for name, _ in ext_mods)
            lib_info[0].extend(name for name, _, _ in inline_mods)
            lib_info[1].extend(pub_uses)
        for name, path_attr in ext_mods:
            next_owner = name if (is_lib and owner_mod is None) else owner_mod
            child = _resolve_child_mod_file(name, path_attr, path_attr_base, child_mod_base)
            if child is not None:
                walk_file(child, is_crate_root=False, is_lib=is_lib, depth=depth + 1,
                          owner_mod=next_owner, mod_path=(*mod_path, name))
        for name, path_attr, body in inline_mods:
            next_owner = name if (is_lib and owner_mod is None) else owner_mod
            if record_lib:
                refs = _extract_rust_refs(body, depth + 1, root_qual_re, root_group_re)
                indexed.append((f"{lib_entry.as_posix()}::inline::{name}", cident, True, next_owner, refs))
            next_base = (path_attr_base / path_attr).resolve() if path_attr else (child_mod_base / name)
            walk_scope(body, strings, next_base, next_base, is_lib=is_lib,
                       depth=depth + 1, owner_mod=next_owner, mod_path=(*mod_path, name))

    def walk_file(path, *, is_crate_root, is_lib, depth, owner_mod, mod_path):
        path_key = path.as_posix()
        key = (path_key, is_lib, owner_mod, depth)
        if key in visited:
            return
        visited.add(key)
        strings = []
        masked = _strip_comments_and_strings(path.read_text(encoding="utf-8"), placeholders=strings)
        clean = strip_cfg_test(masked)
        if not clean.strip():
            return
        record_lib = is_lib and is_crate_root
        if not record_lib:
            refs = _extract_rust_refs(clean, depth, root_qual_re, root_group_re)
            indexed.append((path_key, cident, is_lib, owner_mod, refs))
        for m in _INCLUDE_RE.finditer(clean):
            inc_rel = _resolve_placeholder(m.group(1), strings)
            inc_path = (path.parent / inc_rel).resolve()
            if inc_path.is_file():
                walk_file(inc_path, is_crate_root=False, is_lib=is_lib, depth=depth,
                          owner_mod=owner_mod, mod_path=mod_path)
        path_attr_base = path.parent
        child_mod_base = path.parent if (is_crate_root or path.name == "mod.rs") else path.parent / path.stem
        walk_scope(clean, strings, path_attr_base, child_mod_base, is_lib=is_lib,
                   depth=depth, owner_mod=owner_mod, mod_path=mod_path, record_lib=record_lib)

    if lib_entry is not None:
        walk_file(lib_entry, is_crate_root=True, is_lib=include_lib_as_lib, depth=0, owner_mod=None, mod_path=())
    for bin_entry in bin_entries:
        walk_file(bin_entry, is_crate_root=True, is_lib=False, depth=0, owner_mod=None, mod_path=())
    return indexed, sorted(set(lib_info[0])), lib_info[1], mod_exports_info


def _resolve_glob_exports(mod_path, mod_exports_info, seen=None):
    seen = set() if seen is None else seen
    if mod_path in seen or mod_path not in mod_exports_info:
        return set()
    seen.add(mod_path)
    pub_items, pub_uses = mod_exports_info[mod_path]
    exported = set(pub_items)
    for tree in pub_uses:
        for segs, kind, alias in _expand_use_tree(tree):
            if not segs:
                continue
            if segs[0] == "crate":
                target = segs[1:]
            elif segs[0] == "self":
                target = (*mod_path, *segs[1:])
            elif segs[0] == "super":
                ups = 0
                while ups < len(segs) and segs[ups] == "super":
                    ups += 1
                target = (*mod_path[:-ups], *segs[ups:]) if ups <= len(mod_path) else ()
            else:
                target = (*mod_path, *segs)
            if kind == "glob":
                exported.update(_resolve_glob_exports(target, mod_exports_info, seen))
            elif alias:
                exported.add(alias)
    return exported


def _compute_lib_reexports(pub_uses, mod_exports_info):
    reexports = {}
    for tree in pub_uses:
        for segs, kind, alias in _expand_use_tree(tree):
            if segs and segs[0] in ("crate", "self"):
                segs = segs[1:]
            if not segs:
                continue
            top_mod = segs[0]
            if kind == "glob":
                if syms := _resolve_glob_exports(segs, mod_exports_info):
                    reexports.setdefault(top_mod, set()).update(syms)
            elif len(segs) >= 2 and alias:
                reexports.setdefault(top_mod, set()).add(alias)
    return reexports


def rust_internal_modules(root=ROOT, targets=RUST_TARGETS):
    """Classify top-level declared modules in each target crate as Live & Wired or Built / Unwired."""
    root = Path(root).resolve()
    crates_dir = root / "rust/crates"
    idents = sorted({crate.replace("-", "_") for crate, _ in targets})
    prefixes = "|".join(("crate", *(re.escape(i) for i in idents)))
    root_qual_re = re.compile(rf"(?<!\w)(?<!::)(?:::\s*)?({prefixes})\s*::\s*(\w+)")
    root_group_re = re.compile(rf"\buse\s+(?:::\s*)?({prefixes})\s*::\s*\{{([^;]+)\}}\s*;")

    target_crates = {crate for crate, _ in targets}
    crate_dirs = sorted(p for p in crates_dir.iterdir() if p.is_dir()) if crates_dir.is_dir() else []
    file_refs, crate_libs = [], {}
    for crate_dir in crate_dirs:
        cident = crate_dir.name.replace("-", "_")
        indexed, mods, pub_uses, mod_exports = _walk_crate_tree(
            crate_dir, cident, root_qual_re, root_group_re,
            include_lib_as_lib=(crate_dir.name in target_crates),
        )
        file_refs.extend(indexed)
        crate_libs[crate_dir.name] = (mods, _compute_lib_reexports(pub_uses, mod_exports))

    tauri_root = root / "desktop/src-tauri"
    if (tauri_root / "src").is_dir():
        indexed, _, _, _ = _walk_crate_tree(
            tauri_root, "tauri_app", root_qual_re, root_group_re, include_lib_as_lib=False,
        )
        file_refs.extend(indexed)

    result = {}
    for crate_name, surface in targets:
        if crate_name not in crate_libs:
            result[surface] = {}
            continue
        cident = crate_name.replace("-", "_")
        modules, reexports = crate_libs[crate_name]
        statuses = {}
        for mod_name in modules:
            syms = reexports.get(mod_name, ())
            wired = False
            for _path_key, fcrate, is_lib, owner_mod, refs in file_refs:
                same_lib = fcrate == cident and is_lib
                if same_lib and owner_mod == mod_name:
                    continue
                if (same_lib and ("crate", mod_name) in refs) or (cident, mod_name) in refs:
                    wired = True
                    break
                if any((cident, s) in refs or (same_lib and ("crate", s) in refs) for s in syms):
                    wired = True
                    break
            statuses[mod_name] = LIVE if wired else BUILT
        result[surface] = statuses
    return result
