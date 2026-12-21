"""Static production caller audit and shrink-only ratchet for internal modules.

Inspects top-level non-test modules declared in ``fw-daemon``, ``fw-core``, and
``fw-meters`` ``src/lib.rs``, plus top-level non-test ``.tsx`` components in
``desktop/src/components/``.

Caller resolution semantics (fail-closed, zero host/network state):
- Rust: strips line/nested-block comments, string/raw-string/char literals, and
  ``#[cfg(test)]`` / ``#[cfg(all(..., test, ...))]`` items and fields. Excludes
  ``tests/``, ``benches/``, ``examples/``, ``*_test(s).rs`` / ``test(s).rs``, and
  external module files/dirs declared under ``#[cfg(test)]``. A module is
  ``Live & Wired`` iff at least one production ``.rs`` file outside its own files
  and ``src/lib.rs`` references ``crate::<mod>`` (same library crate, including
  exact-depth ``super::`` chains), ``<crate_ident>::<mod>`` (any crate, bin, or
  ``desktop/src-tauri/src``), or a symbol re-exported via ``pub use <mod>::...``.
- Desktop: scans non-test ``.ts``/``.tsx``/``.js``/``.jsx`` under ``desktop/src/``
  (excluding ``*.test.*``, ``*.spec.*``, ``__tests__/``), ignoring comments, string
  decoys, and type-only imports/exports, and resolves relative runtime imports.
"""
import argparse
import hashlib
import json
from pathlib import Path
import re
import sys

if not __package__:
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from tools.wiring_ratchet import (
    LIVE, ROOT, base_inventory, check_shrink_only, check_wiring, wiring_debt,
)

BUILT = "Built / Unwired"
DEBT_BASELINE = ROOT / "docs/internal_module_wiring_debt.json"
DEBT_LABEL = "docs/internal_module_wiring_debt.json"
INITIAL_DEBT_SHA256 = "25fb4cc332cb69d4bcdaf0ec8991c14453cbe0680f568d1678d1463e5072cf50"

RUST_TARGETS = (
    ("fw-daemon", "Rust internal modules (fw-daemon)"),
    ("fw-core", "Rust internal modules (fw-core)"),
    ("fw-meters", "Rust internal modules (fw-meters)"),
)
DESKTOP_SURFACE = "Desktop top-level components"

_RUST_TOKEN_RE = re.compile(
    r"//[^\n]*|/\*"
    r'|\bb?r(?P<hashes>#*)"[\s\S]*?"(?P=hashes)'
    r'|\bb"(?:\\.|[^"\\])*"|"(?:\\.|[^"\\])*"'
    r"|\bb'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\])'"
    r"|'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\])'"
)
_BLOCK_DELIM_RE = re.compile(r"/\*|\*/")
_CFG_START_RE = re.compile(r"#\[\s*cfg\s*\(")
_VIS_RE = re.compile(r"pub(?:\s*\([^)]*\))?\s+")
_IDENT_RE = re.compile(r"[A-Za-z_]\w*")
_PATH_ATTR_RE = re.compile(r'#\[\s*path\s*=\s*"([^"]+)"\s*\]')
_MOD_DECL_RE = re.compile(r"(?m)^\s*(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+(\w+)\s*;")
_REEXPORT_RE = re.compile(r"(?m)^\s*pub(?:\s*\([^)]*\))?\s+use\s+(?:crate::|self::)?(\w+)::([^;]+);")
_SEMI_ITEMS = frozenset({"const", "static", "use", "type"})
_BLOCK_ITEMS = frozenset({
    "mod", "fn", "async", "unsafe", "struct", "enum", "trait", "impl", "extern", "macro_rules",
})
_TEST_RS_RE = re.compile(r"(^|/)(?:tests?|benches|examples|[^/]+_tests?)(?:/|\.rs$)")
_SUPER_CHAIN_RE = re.compile(r"\b((?:super\s*::\s*)+)(\w+)")
_SUPER_GROUP_RE = re.compile(r"\buse\s+((?:super\s*::\s*)+)\{([^;]+)\}\s*;")
_TS_TOKEN_RE = re.compile(
    r"//[^\n]*|/\*[\s\S]*?\*/|'(?:\\.|[^'\\])*'|\"(?:\\.|[^\"\\])*\"|`(?:\\.|[^`\\])*`"
)
_TS_EXTS = (".tsx", ".ts", ".jsx", ".js")


def _balanced_end(text, open_pos, left, right):
    depth, i, n = 0, open_pos, len(text)
    while i < n:
        ch = text[i]
        depth += (ch == left) - (ch == right)
        i += 1
        if depth == 0:
            return i
    return n


def _is_cfg_test_expr(expr):
    cleaned = expr.strip()
    if cleaned == "test":
        return True
    if not (cleaned.startswith("all(") and cleaned.endswith(")")):
        return False
    depth, parts, buf = 0, [], []
    for ch in cleaned[4:-1] + ",":
        if ch in "()":
            depth += 1 if ch == "(" else -1
            buf.append(ch)
        elif ch == "," and depth == 0:
            parts.append("".join(buf).strip())
            buf = []
        else:
            buf.append(ch)
    return "test" in parts


def strip_rust_comments_and_strings(text, *, keep_strings=False):
    out, pos, n = [], 0, len(text)
    while pos < n:
        match = _RUST_TOKEN_RE.search(text, pos)
        if not match:
            out.append(text[pos:])
            break
        out.append(text[pos:match.start()])
        tok = match.group(0)
        if tok == "/*":
            depth, cur = 1, match.end()
            while depth > 0:
                delim = _BLOCK_DELIM_RE.search(text, cur)
                if not delim:
                    cur = n
                    break
                depth += 1 if delim.group(0) == "/*" else -1
                cur = delim.end()
            nl = text[match.start():cur].count("\n")
            out.append("\n" * nl if nl else " ")
            pos = cur
        elif tok.startswith("//"):
            out.append(" ")
            pos = match.end()
        elif keep_strings:
            out.append(tok)
            pos = match.end()
        else:
            out.append('""' + "\n" * tok.count("\n"))
            pos = match.end()
    return "".join(out)


def _skip_stacked_attrs(text, pos):
    n = len(text)
    while pos < n:
        while pos < n and text[pos].isspace():
            pos += 1
        if text[pos:pos + 2] == "#[":
            pos = _balanced_end(text, pos + 1, "[", "]")
        else:
            break
    return pos


def _consume_cfg_item(text, j):
    n = len(text)
    k = vis.end() if (vis := _VIS_RE.match(text, j)) else j
    ident = _IDENT_RE.match(text, k)
    kw = ident.group(0) if ident else ""
    if kw == "const" and ident is not None:
        nxt = _IDENT_RE.match(text[ident.end():].lstrip())
        if nxt and nxt.group(0) in ("fn", "unsafe", "extern"):
            kw = "fn"
    if kw in _SEMI_ITEMS:
        depth = 0
        while j < n:
            ch = text[j]
            depth += (ch in "([{") - (ch in ")]}")
            if ch == ";" and depth <= 0:
                return j + 1
            j += 1
        return n
    if kw in _BLOCK_ITEMS or (j < n and text[j] == "{"):
        depth = 0
        while j < n:
            ch = text[j]
            if ch == "{":
                return _balanced_end(text, j, "{", "}")
            depth += (ch in "([") - (ch in ")]")
            if ch == ";" and depth <= 0:
                return j + 1
            j += 1
        return n
    depth = angle = 0
    while j < n:
        ch = text[j]
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            if depth == 0:
                return j
            depth -= 1
        elif ch == "<" and depth == 0 and (text[j + 1] if j + 1 < n else "") not in ("<", "="):
            angle += 1
        elif ch == ">" and depth == 0 and angle > 0 and (text[j - 1] if j > 0 else "") not in ("-", "="):
            angle -= 1
        elif ch in ",;" and depth == 0 and angle == 0:
            return j + 1
        j += 1
    return n


def strip_cfg_test(text):
    res, pos, n = [], 0, len(text)
    while pos < n:
        match = _CFG_START_RE.search(text, pos)
        if not match:
            res.append(text[pos:])
            break
        attr_end = _balanced_end(text, match.start() + 1, "[", "]")
        paren_end = _balanced_end(text, match.end() - 1, "(", ")")
        if not _is_cfg_test_expr(text[match.end():paren_end - 1]):
            res.append(text[pos:attr_end])
            pos = attr_end
            continue
        res.append(text[pos:match.start()])
        pos = _consume_cfg_item(text, _skip_stacked_attrs(text, attr_end))
    return "".join(res)


def strip_rust(text):
    """Strip comments, string/char literals, and `#[cfg(test)]` regions from Rust source."""
    return strip_cfg_test(strip_rust_comments_and_strings(text))


def _cfg_test_module_exclusions(rs_files):
    ex_files, ex_dirs = set(), set()
    for path in rs_files:
        text = strip_rust_comments_and_strings(path.read_text(encoding="utf-8"), keep_strings=True)
        base = path.parent if path.name in ("lib.rs", "main.rs", "mod.rs") else path.parent / path.stem
        pos = 0
        while match := _CFG_START_RE.search(text, pos):
            attr_end = _balanced_end(text, match.start() + 1, "[", "]")
            paren_end = _balanced_end(text, match.end() - 1, "(", ")")
            pos = attr_end
            if not _is_cfg_test_expr(text[match.end():paren_end - 1]):
                continue
            item_start = _skip_stacked_attrs(text, attr_end)
            mod_match = re.match(r"(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+(\w+)\s*;", text[item_start:])
            if not mod_match:
                continue
            if path_attr := _PATH_ATTR_RE.search(text[attr_end:item_start]):
                ex_files.add((path.parent / path_attr.group(1)).resolve().as_posix())
            else:
                name = mod_match.group(1)
                ex_files.add((base / f"{name}.rs").as_posix())
                ex_dirs.add((base / name).as_posix() + "/")
    return ex_files, ex_dirs


def _is_test_rs_file(path, crate_root, ex_files, ex_dirs):
    rel = path.relative_to(crate_root)
    if rel.parts[0] in ("tests", "benches", "examples") or _TEST_RS_RE.search(rel.as_posix()):
        return True
    path_key = path.as_posix()
    return path_key in ex_files or any(path_key.startswith(prefix) for prefix in ex_dirs)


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
    refs = {(m.group(1), m.group(2)) for m in root_qual_re.finditer(text)}
    for m in root_group_re.finditer(text):
        refs.update((m.group(1), head) for head in _parse_group_heads(m.group(2)))
    if lib_depth > 0:
        for m in _SUPER_CHAIN_RE.finditer(text):
            if m.group(1).count("super") == lib_depth:
                refs.add(("crate", m.group(2)))
        for m in _SUPER_GROUP_RE.finditer(text):
            if m.group(1).count("super") == lib_depth:
                refs.update(("crate", head) for head in _parse_group_heads(m.group(2)))
    return refs


def _parse_lib_declarations(lib_path):
    clean = strip_rust(lib_path.read_text(encoding="utf-8"))
    modules = sorted(set(_MOD_DECL_RE.findall(clean)))
    reexports = {}
    for match in _REEXPORT_RE.finditer(clean):
        mod_name, rhs = match.group(1), match.group(2).strip()
        syms = set()
        for item in re.split(r"[,{}]", rhs):
            item = item.strip()
            if not item or item == "*" or item == "self" or item.endswith("::"):
                continue
            syms.add(item.split(" as ")[-1].strip() if " as " in item else item.split("::")[-1].strip())
        if syms:
            reexports.setdefault(mod_name, set()).update(syms)
    return modules, reexports


def _index_rust_files(root, targets):
    crates_dir = root / "rust/crates"
    idents = sorted({crate.replace("-", "_") for crate, _ in targets})
    prefixes = "|".join(("crate", *(re.escape(i) for i in idents)))
    root_qual_re = re.compile(rf"\b({prefixes})\s*::\s*(\w+)")
    root_group_re = re.compile(rf"\buse\s+({prefixes})\s*::\s*\{{([^;]+)\}}\s*;")
    crate_dirs = sorted(p for p in crates_dir.iterdir() if p.is_dir()) if crates_dir.is_dir() else []
    tauri_root = root / "desktop/src-tauri"
    tauri_src = tauri_root / "src"
    all_rs = [p for c in crate_dirs if (c / "src").is_dir() for p in sorted((c / "src").rglob("*.rs"))]
    if tauri_src.is_dir():
        all_rs.extend(sorted(tauri_src.rglob("*.rs")))
    ex_files, ex_dirs = _cfg_test_module_exclusions(all_rs)

    indexed = []
    for crate_dir in crate_dirs:
        src = crate_dir / "src"
        if not src.is_dir():
            continue
        cident = crate_dir.name.replace("-", "_")
        for path in sorted(src.rglob("*.rs")):
            if _is_test_rs_file(path, crate_dir, ex_files, ex_dirs):
                continue
            rel = path.relative_to(src).parts
            is_bin = rel == ("main.rs",) or rel[0] == "bin"
            depth = 0 if (is_bin or rel == ("lib.rs",)) else (len(rel) - 1 if rel[-1] == "mod.rs" else len(rel))
            refs = _extract_rust_refs(strip_rust(path.read_text(encoding="utf-8")), depth, root_qual_re, root_group_re)
            indexed.append((path.as_posix(), cident, not is_bin, refs))
    if tauri_src.is_dir():
        for path in sorted(tauri_src.rglob("*.rs")):
            if _is_test_rs_file(path, tauri_root, ex_files, ex_dirs):
                continue
            refs = _extract_rust_refs(strip_rust(path.read_text(encoding="utf-8")), 0, root_qual_re, root_group_re)
            indexed.append((path.as_posix(), "tauri_app", False, refs))
    return crates_dir, indexed


def rust_internal_modules(root=ROOT, targets=RUST_TARGETS):
    """Classify top-level declared modules in each target crate as Live & Wired or Built / Unwired."""
    crates_dir, file_refs = _index_rust_files(Path(root).resolve(), targets)
    result = {}
    for crate_name, surface in targets:
        cident = crate_name.replace("-", "_")
        crate_src = crates_dir / crate_name / "src"
        lib_path = crate_src / "lib.rs"
        if not lib_path.is_file():
            result[surface] = {}
            continue
        lib_posix = lib_path.as_posix()
        modules, reexports = _parse_lib_declarations(lib_path)
        statuses = {}
        for mod_name in modules:
            own_file = (crate_src / f"{mod_name}.rs").as_posix()
            own_prefix = (crate_src / mod_name).as_posix() + "/"
            syms = reexports.get(mod_name, ())
            wired = False
            for fposix, fcrate, is_lib, refs in file_refs:
                if fposix == lib_posix or fposix == own_file or fposix.startswith(own_prefix):
                    continue
                same_lib = fcrate == cident and is_lib
                if (same_lib and ("crate", mod_name) in refs) or (cident, mod_name) in refs:
                    wired = True
                    break
                if any((cident, s) in refs or (same_lib and ("crate", s) in refs) for s in syms):
                    wired = True
                    break
            statuses[mod_name] = LIVE if wired else BUILT
        result[surface] = statuses
    return result


def _is_type_only_clause(clause):
    stripped = clause.strip()
    if re.match(r"^type\b", stripped):
        return True
    brace = re.fullmatch(r"\{([\s\S]*)\}", stripped)
    if brace:
        items = [part.strip() for part in brace.group(1).split(",") if part.strip()]
        if items and all(re.match(r"^type\b", item) for item in items):
            return True
    return False


def _ts_runtime_import_specifiers(source):
    masked, strings, pos = [], [], 0
    for match in _TS_TOKEN_RE.finditer(source):
        masked.append(source[pos:match.start()])
        tok = match.group(0)
        if tok.startswith(("//", "/*")):
            masked.append("\n" * tok.count("\n") or " ")
        elif tok.startswith("`"):
            masked.append("``")
        else:
            masked.append(f"__STR_{len(strings)}__")
            strings.append(tok)
        pos = match.end()
    masked.append(source[pos:])
    code = "".join(masked)
    decode = lambda idx: raw if (raw := strings[int(idx)][1:-1]).startswith(".") else None
    specifiers = []
    for match in re.finditer(r"\b(?:import|export)\s+([^;]+?)\s+from\s+__STR_(\d+)__", code):
        if not _is_type_only_clause(match.group(1)) and (rel := decode(match.group(2))):
            specifiers.append(rel)
    for pattern in (r"(?m)(?:^|[;{}])\s*import\s+__STR_(\d+)__", r"\bimport\s*\(\s*__STR_(\d+)__\s*\)"):
        for match in re.finditer(pattern, code):
            if rel := decode(match.group(1)):
                specifiers.append(rel)
    return specifiers


def _resolve_ts_target(importer, rel):
    base = (importer.parent / rel).resolve()
    stem = base.with_suffix("") if base.suffix in _TS_EXTS else base
    for candidate in (stem, base / "index"):
        for ext in _TS_EXTS:
            target = Path(f"{candidate}{ext}")
            if target.is_file():
                return target.resolve()
    return None


def desktop_top_level_components(root=ROOT):
    """Classify top-level non-test `.tsx` files in `desktop/src/components/`."""
    desktop_src = (Path(root) / "desktop/src").resolve()
    comp_dir = desktop_src / "components"
    if not comp_dir.is_dir():
        return {}
    components = sorted(
        p.resolve() for p in comp_dir.glob("*.tsx")
        if p.name != "index.tsx" and not ({"test", "spec"} & set(p.stem.split(".")))
    )
    target_set, called = set(components), set()
    for path in sorted(desktop_src.rglob("*")):
        if (path.suffix not in _TS_EXTS or "__tests__" in path.parts
                or ({"test", "spec"} & set(path.stem.split(".")))):
            continue
        importer = path.resolve()
        for rel in _ts_runtime_import_specifiers(importer.read_text(encoding="utf-8")):
            target = _resolve_ts_target(importer, rel)
            if target in target_set and target != importer:
                called.add(target)
    return {comp.name: LIVE if comp in called else BUILT for comp in components}


def classify(root=ROOT):
    """Return the combined internal-module and desktop-component wiring matrix."""
    return {**rust_internal_modules(root), DESKTOP_SURFACE: desktop_top_level_components(root)}


def check_base_debt(baseline, *, baseline_path=DEBT_BASELINE, initial_sha256=INITIAL_DEBT_SHA256, require_base=False):
    previous = base_inventory(baseline_path, baseline, initial_sha256, require_base=require_base)
    if previous is not None:
        check_shrink_only(baseline, previous, label=DEBT_LABEL)


def check_internal_wiring(matrix=None, baseline=None, *, root=ROOT, baseline_path=DEBT_BASELINE,
                          initial_sha256=INITIAL_DEBT_SHA256, check_base=True):
    """Enforce exact match + shrink-only ratchet for internal modules and desktop components."""
    current = classify(root) if matrix is None else matrix
    expected = json.loads(Path(baseline_path).read_text(encoding="utf-8")) if baseline is None else baseline
    check_wiring(current, expected, label=DEBT_LABEL)
    if check_base:
        check_base_debt(expected, baseline_path=baseline_path, initial_sha256=initial_sha256)
    return current


def debt_digest(debt):
    return hashlib.sha256(json.dumps(debt, sort_keys=True).encode("utf-8")).hexdigest()


def main(argv=None):
    parser = argparse.ArgumentParser(description="Audit internal Rust modules and desktop components.")
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument("--baseline", type=Path, default=DEBT_BASELINE)
    parser.add_argument("--check", action="store_true", help="Fail if current debt differs from baseline or grew.")
    parser.add_argument("--json", action="store_true", help="Print the computed wiring debt JSON.")
    args = parser.parse_args(argv)
    matrix = classify(args.root)
    if args.json:
        print(json.dumps(wiring_debt(matrix), indent=2))
    if args.check:
        check_internal_wiring(matrix, baseline_path=args.baseline, check_base=(args.baseline.resolve() == DEBT_BASELINE.resolve()))
    elif not args.json:
        for surface, items in matrix.items():
            unwired = [k for k, v in items.items() if v != LIVE]
            print(f"{surface}: {len(items) - len(unwired)}/{len(items)} Live & Wired, {len(unwired)} Built / Unwired")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
