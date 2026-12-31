"""TypeScript/TSX runtime import extraction and barrel-aware desktop component wiring."""
from collections import deque
from pathlib import Path
import re

from tools.wiring_ratchet import LIVE, ROOT

BUILT = "Built / Unwired"
DESKTOP_SURFACE = "Desktop top-level components"
_TS_EXTS = (".tsx", ".ts", ".jsx", ".js")

_TS_PRE_STR_KEYWORDS = frozenset({
    "as", "await", "case", "default", "delete", "do", "else", "export", "extends",
    "from", "import", "in", "of", "return", "satisfies", "throw", "type", "typeof", "void", "yield",
})
_REGEX_AFTER = frozenset("([{=,:;!?&|+-*%^~>") | frozenset({
    "return", "throw", "case", "yield", "typeof", "void", "else", "do", "await", "delete", "in", "of", "default",
})
_TYPE_CONT_PREV = frozenset({
    "|", "&", "=", "?", ":", ",", "(", "[", "{", "<", "=>",
    "extends", "infer", "keyof", "typeof", "readonly", "unique",
})
_TYPE_CONT_NEXT = frozenset({"|", "&", "?", ":", "extends", ".", "[", "}", ")", "]"})
_TYPE_QUERY_PREV = frozenset({"as", "satisfies", "extends", "implements", "typeof", "keyof"})
_VAR_DECL_KW = frozenset({"const", "let", "var", "readonly", "public", "private", "protected"})
_PROMISE_METHODS = frozenset({"then", "catch", "finally"})
_HTML_SCRIPT_SRC_RE = re.compile(r'<script\b[^>]*\bsrc\s*=\s*["\']([^"\']+)["\']', re.I)
_JSX_OPEN_RE = re.compile(r"<([A-Za-z_$][\w$.-]*)(?=[\s/>]|<(?!<))")
_JSX_CLOSE_RE = re.compile(r"</\s*([A-Za-z_$][\w$.-]*)?\s*>")


def _scan_quoted(source, start, quote):
    """Scan single- or double-quoted string without crossing unescaped newlines."""
    i, n, buf = start + 1, len(source), []
    while i < n:
        ch = source[i]
        if ch == "\n":
            return None
        if ch == "\\":
            if i + 1 >= n:
                return None
            nxt = source[i + 1]
            if nxt == "\r" and i + 2 < n and source[i + 2] == "\n":
                i += 3
            elif nxt == "\n":
                i += 2
            else:
                buf.append(nxt); i += 2
            continue
        if ch == quote:
            return "".join(buf), i + 1
        buf.append(ch); i += 1
    return None


def _scan_regex(source, start):
    i, n, in_class = start + 1, len(source), False
    while i < n:
        ch = source[i]
        if ch == "\n":
            return None
        if ch == "\\":
            if i + 1 >= n or source[i + 1] == "\n":
                return None
            i += 2; continue
        if ch == "[":
            in_class = True
        elif ch == "]":
            in_class = False
        elif ch == "/" and not in_class:
            i += 1
            while i < n and source[i].isalpha():
                i += 1
            return i
        i += 1
    return None


def _scan_jsx_tag(source, pos, is_jsx):
    """Scan a JSX element or fragment at `<`. Returns (expr_tokens, next_pos) or None."""
    n, expr_toks, self_closing = len(source), [], False
    if source[pos:pos + 2] == "<>":
        tag, cur = "", pos + 2
    else:
        if not (m := _JSX_OPEN_RE.match(source, pos)): return None
        tag, cur, angle = m.group(1), m.end(), 0
        while cur < n:
            ch = source[cur]
            if ch == "/" and angle == 0 and source[cur:cur + 2] == "/>":
                self_closing, cur = True, cur + 2; break
            if ch == ">":
                if angle == 0: cur += 1; break
                angle -= 1
            elif ch == "<": angle += 1
            elif ch in ("'", '"'):
                if (scanned := _scan_quoted(source, cur, ch)) is None: return None
                _, cur = scanned; continue
            elif ch == "/" and cur + 1 < n and source[cur + 1] in ("/", "*"):
                end = source.find("\n" if source[cur + 1] == "/" else "*/", cur + 2)
                cur = n if end < 0 else (end if source[cur + 1] == "/" else end + 2); continue
            elif ch == "{":
                inner, cur = _scan_ts_tokens(source, cur + 1, stop_on_rbrace=True, is_jsx=is_jsx)
                expr_toks.extend([("PUNCT", "(", False), *inner, ("PUNCT", ")", False)]); continue
            elif ch in ";(," and angle == 0: return None
            cur += 1
        else: return None
    if self_closing: return expr_toks, cur
    while cur < n:
        ch = source[cur]
        if ch == "{":
            inner, cur = _scan_ts_tokens(source, cur + 1, stop_on_rbrace=True, is_jsx=is_jsx)
            expr_toks.extend([("PUNCT", "(", False), *inner, ("PUNCT", ")", False)])
        elif ch == "<":
            if source[cur:cur + 2] == "</":
                cm = _JSX_CLOSE_RE.match(source, cur)
                return (expr_toks, cm.end()) if (cm and (cm.group(1) or "") == tag) else None
            if (nested := _scan_jsx_tag(source, cur, is_jsx)) is None: return None
            nested_toks, cur = nested; expr_toks.extend(nested_toks)
        else: cur += 1
    return None


def _scan_ts_tokens(source, pos=0, *, stop_on_rbrace=False, is_jsx=True):
    toks, n, newline, brace_depth = [], len(source), False, 0
    prev_kind, prev_val = None, None
    while pos < n:
        ch = source[pos]
        if ch in " \t\r\f\v":
            pos += 1
            continue
        if ch == "\n":
            newline, pos = True, pos + 1
            continue
        if ch == "/" and pos + 1 < n and source[pos + 1] in ("/", "*"):
            if source[pos + 1] == "/":
                nl = source.find("\n", pos + 2)
                pos = n if nl < 0 else nl
            else:
                end = source.find("*/", pos + 2)
                end = n if end < 0 else end + 2
                newline = newline or ("\n" in source[pos:end])
                pos = end
            continue
        if is_jsx and ch == "<" and (prev_val is None or prev_val in _REGEX_AFTER or prev_val == "=>"):
            if (jsx := _scan_jsx_tag(source, pos, is_jsx)) is not None:
                jsx_toks, pos = jsx
                toks.extend(jsx_toks)
                toks.append(("IDENT", "__jsx__", newline))
                prev_kind, prev_val, newline = "IDENT", "__jsx__", False
                continue
        if ch == "/" and (prev_val is None or prev_val in _REGEX_AFTER) and not (pos > 0 and source[pos - 1] == "<"):
            if (end := _scan_regex(source, pos)) is not None:
                toks.append(("REGEX", "/.../", newline))
                prev_kind, prev_val, newline, pos = "REGEX", "/.../", False, end
                continue
        if ch in ("'", '"'):
            is_contraction = (
                ch == "'" and pos > 0 and (source[pos - 1].isalnum() or source[pos - 1] in "_$")
                and not (prev_kind == "IDENT" and prev_val in _TS_PRE_STR_KEYWORDS)
            )
            if not is_contraction and (scanned := _scan_quoted(source, pos, ch)) is not None:
                val, pos = scanned
                toks.append(("STR", val, newline))
                prev_kind, prev_val, newline = "STR", val, False
                continue
            toks.append(("PUNCT", ch, newline))
            prev_kind, prev_val, newline, pos = "PUNCT", ch, False, pos + 1
            continue
        if ch == "`":
            toks.append(("TPL", "`", newline))
            prev_kind, prev_val, newline, pos = "TPL", "`", False, pos + 1
            while pos < n:
                if source[pos] == "\\":
                    pos += 2
                elif source[pos] == "`":
                    pos += 1
                    break
                elif source[pos:pos + 2] == "${":
                    inner, pos = _scan_ts_tokens(source, pos + 2, stop_on_rbrace=True, is_jsx=is_jsx)
                    toks.extend([("PUNCT", "(", False), *inner, ("PUNCT", ")", False)])
                else:
                    pos += 1
            continue
        if ch.isalpha() or ch in "_$":
            end = pos + 1
            while end < n and (source[end].isalnum() or source[end] in "_$"):
                end += 1
            word = source[pos:end]
            toks.append(("IDENT", word, newline))
            prev_kind, prev_val, newline, pos = "IDENT", word, False, end
            continue
        if stop_on_rbrace and ch == "}":
            if brace_depth == 0:
                return toks, pos + 1
            brace_depth -= 1
        elif stop_on_rbrace and ch == "{":
            brace_depth += 1
        sym = "=>" if source[pos:pos + 2] == "=>" else ch
        toks.append(("PUNCT", sym, newline))
        prev_kind, prev_val, newline, pos = "PUNCT", sym, False, pos + len(sym)
    return toks, pos


def _tok_balanced_end(toks, start, left, right):
    depth, i, n = 0, start, len(toks)
    while i < n:
        if toks[i][0] == "PUNCT":
            depth += (toks[i][1] == left) - (toks[i][1] == right)
            if depth == 0:
                return i + 1
        i += 1
    return n


def _is_named_group_all_type(toks, open_idx, close_idx):
    """Return True iff `{ ... }` has >= 1 binding and every binding is `type ...`."""
    items, cur = [], []
    for kind, val, _ in toks[open_idx + 1:close_idx - 1]:
        if (kind, val) == ("PUNCT", ","):
            if cur:
                items.append(cur); cur = []
        else:
            cur.append((kind, val))
    if cur:
        items.append(cur)
    return bool(items) and all(
        len(item) >= 2 and item[0] == ("IDENT", "type") and item[1] != ("IDENT", "as") for item in items
    )


def _skip_import_attributes(toks, i):
    n = len(toks)
    if i < n and toks[i][0] == "IDENT" and toks[i][1] in ("with", "assert"):
        if i + 1 < n and toks[i + 1][:2] == ("PUNCT", "{"):
            i = _tok_balanced_end(toks, i + 1, "{", "}")
    return i + 1 if i < n and toks[i][:2] == ("PUNCT", ";") else i


def _skip_type_alias(toks, eq_idx):
    """Advance past a TypeScript `type X = ...` RHS without crossing into the next statement."""
    n, i, depth, angle = len(toks), eq_idx + 1, 0, 0
    while i < n:
        kind, val, nl = toks[i]
        if depth == 0 and angle == 0:
            if (kind, val) == ("PUNCT", ";"): return i + 1
            if nl and i > eq_idx + 1 and toks[i - 1][1] not in _TYPE_CONT_PREV and val not in _TYPE_CONT_NEXT:
                return i
        if kind == "PUNCT":
            if val in "([{": depth += 1
            elif val in ")]}":
                if depth == 0: return i
                depth -= 1
            elif val == "<" and depth == 0: angle += 1
            elif val == ">" and depth == 0 and angle > 0: angle -= 1
        i += 1
    return n


def _is_ternary_colon(toks, colon_idx):
    """Return True if `:` at `colon_idx` pairs with an enclosing ternary `?` at depth 0."""
    k, depth, colons = colon_idx - 1, 0, 0
    while k >= 0:
        kind, val, _ = toks[k]
        if kind == "PUNCT":
            if val in ")]}": depth += 1
            elif val in "([{":
                if depth == 0: return False
                depth -= 1
            elif depth == 0:
                if val == ";": return False
                if val == ":": colons += 1
                elif val == "?" and (k == 0 or toks[k - 1][:2] != ("PUNCT", "?")) and (
                    k + 1 >= len(toks) or toks[k + 1][:2] not in (("PUNCT", "."), ("PUNCT", "?"))
                ):
                    if colons == 0: return True
                    colons -= 1
        k -= 1
    return False


def _is_dynamic_import_type_query(toks, i, close_idx):
    """Return True if `import("...")` at token `i` is a TypeScript type query, not a runtime import."""
    n = len(toks)
    if close_idx + 1 < n and toks[close_idx][:2] == ("PUNCT", ".") and toks[close_idx + 1][0] == "IDENT":
        if toks[close_idx + 1][1] not in _PROMISE_METHODS:
            return True
    p = i - 1
    while p >= 0 and toks[p][:2] in (("PUNCT", "("), ("PUNCT", "|"), ("PUNCT", "&")):
        p -= 1
    if p >= 0 and toks[p][:2] == ("PUNCT", "<") and close_idx < n and toks[close_idx][:2] in (
        ("PUNCT", ">"), ("PUNCT", ","), ("PUNCT", "|"), ("PUNCT", "&"),
    ):
        return True
    while p >= 1 and toks[p][0] == "IDENT" and toks[p - 1][:2] in (("PUNCT", "|"), ("PUNCT", "&")):
        p -= 2
        while p >= 0 and toks[p][:2] in (("PUNCT", "("), ("PUNCT", "|"), ("PUNCT", "&")):
            p -= 1
    if p >= 0 and toks[p][0] == "IDENT" and toks[p][1] in _TYPE_QUERY_PREV:
        return True
    if p >= 0 and toks[p][:2] == ("PUNCT", ":"):
        if p >= 1 and toks[p - 1][:2] == ("PUNCT", ")"):
            return (close_idx < n and toks[close_idx][:2] in (("PUNCT", "=>"), ("PUNCT", "{"))) or not _is_ternary_colon(toks, p)
        if _is_ternary_colon(toks, p):
            return False
        name_idx = p - 2 if (p >= 1 and toks[p - 1][:2] == ("PUNCT", "?")) else p - 1
        if name_idx >= 1 and toks[name_idx][0] == "IDENT":
            before = toks[name_idx - 1]
            if before[0] == "IDENT" and before[1] in _VAR_DECL_KW:
                return True
            if before[:2] in (("PUNCT", "("), ("PUNCT", ",")):
                scan, d = name_idx - 1, 0
                while scan >= 0:
                    if toks[scan][0] == "PUNCT":
                        ch = toks[scan][1]
                        if ch in ")]}": d += 1
                        elif ch in "([{":
                            if d == 0: return ch == "("
                            d -= 1
                    scan -= 1
    return False


def _parse_static_import(toks, i):
    """Parse an `import ...` statement at token `i`. Returns (relative_spec_or_none, next_i, is_type_only)."""
    n = len(toks)
    if i + 1 >= n:
        return None, i + 1, False
    if toks[i + 1][0] == "STR":
        spec = toks[i + 1][1]
        return (spec if spec.startswith(".") else None), _skip_import_attributes(toks, i + 2), False
    j, is_type_only = i + 1, False
    if toks[j][:2] == ("IDENT", "type") and j + 1 < n and toks[j + 1][:2] not in (
        ("IDENT", "from"), ("PUNCT", ","), ("IDENT", "as"),
    ):
        is_type_only, j = True, j + 1
    has_runtime_binding = has_named_group = named_all_type = False
    if j < n and toks[j][0] == "IDENT" and toks[j][1] != "from":
        has_runtime_binding, j = True, j + 1
        if j < n and toks[j][:2] == ("PUNCT", ","):
            j += 1
    if j < n and toks[j][:2] == ("PUNCT", "*"):
        has_runtime_binding, j = True, j + 1
        if j < n and toks[j][:2] == ("IDENT", "as"):
            j += 2
    elif j < n and toks[j][:2] == ("PUNCT", "{"):
        end_brace = _tok_balanced_end(toks, j, "{", "}")
        has_named_group, named_all_type, j = True, _is_named_group_all_type(toks, j, end_brace), end_brace
    if j + 1 < n and toks[j][:2] == ("IDENT", "from") and toks[j + 1][0] == "STR":
        spec = toks[j + 1][1]
        type_only = is_type_only or (has_named_group and named_all_type and not has_runtime_binding)
        return (None if type_only or not spec.startswith(".") else spec), _skip_import_attributes(toks, j + 2), type_only
    return None, i + 1, False


def _parse_static_export(toks, i):
    """Parse an `export ...` statement at token `i`. Returns (relative_spec_or_none, next_i, is_reexport_or_type)."""
    n = len(toks)
    if i + 1 >= n:
        return None, i + 1, False
    j, is_type_only = i + 1, False
    if toks[j][:2] == ("IDENT", "type"):
        if j + 1 < n and toks[j + 1][0] == "IDENT":
            k = _tok_balanced_end(toks, j + 2, "<", ">") if (j + 2 < n and toks[j + 2][:2] == ("PUNCT", "<")) else j + 2
            if k < n and toks[k][:2] == ("PUNCT", "="):
                return None, _skip_type_alias(toks, k), True
        is_type_only, j = True, j + 1
    if j < n and toks[j][:2] == ("IDENT", "interface"):
        k = j + 1
        while k < n and toks[k][:2] != ("PUNCT", "{"):
            k += 1
        return None, (_tok_balanced_end(toks, k, "{", "}") if k < n else n), True
    if j < n and toks[j][:2] == ("PUNCT", "*"):
        k = j + 3 if (j + 2 < n and toks[j + 1][:2] == ("IDENT", "as")) else j + 1
        if k + 1 < n and toks[k][:2] == ("IDENT", "from") and toks[k + 1][0] == "STR":
            spec = toks[k + 1][1]
            return (None if is_type_only or not spec.startswith(".") else spec), _skip_import_attributes(toks, k + 2), True
        return None, i + 1, False
    if j < n and toks[j][:2] == ("PUNCT", "{"):
        end_brace = _tok_balanced_end(toks, j, "{", "}")
        named_all_type = _is_named_group_all_type(toks, j, end_brace)
        if end_brace + 1 < n and toks[end_brace][:2] == ("IDENT", "from") and toks[end_brace + 1][0] == "STR":
            spec = toks[end_brace + 1][1]
            type_only = is_type_only or named_all_type
            return (None if type_only or not spec.startswith(".") else spec), _skip_import_attributes(toks, end_brace + 2), True
        return None, end_brace, is_type_only
    return None, i + 1, False


def analyze_ts_file(source, *, is_jsx=True):
    """Return (runtime_relative_specifiers, is_reexport_only_barrel) for a TS/TSX source file."""
    toks, _ = _scan_ts_tokens(source, is_jsx=is_jsx)
    specifiers, depth, has_reexport, has_runtime_body = [], 0, False, False
    i, n = 0, len(toks)
    while i < n:
        kind, val, nl = toks[i]
        at_stmt = i == 0 or nl or toks[i - 1][:2] in (("PUNCT", ";"), ("PUNCT", "{"), ("PUNCT", "}"))
        if kind == "IDENT" and val == "type" and at_stmt and i + 1 < n and toks[i + 1][0] == "IDENT":
            k = _tok_balanced_end(toks, i + 2, "<", ">") if (i + 2 < n and toks[i + 2][:2] == ("PUNCT", "<")) else i + 2
            if k < n and toks[k][:2] == ("PUNCT", "="):
                i = _skip_type_alias(toks, k)
                continue
        if kind == "IDENT" and val == "interface" and at_stmt and i + 1 < n and toks[i + 1][0] == "IDENT":
            k = i + 2
            while k < n and toks[k][:2] != ("PUNCT", "{"):
                k += 1
            i = _tok_balanced_end(toks, k, "{", "}") if k < n else n
            continue
        if depth == 0 and kind == "IDENT" and val == "import" and at_stmt:
            if not (i + 1 < n and toks[i + 1][:2] in (("PUNCT", "("), ("PUNCT", "."))):
                spec, nxt, is_type_only = _parse_static_import(toks, i)
                if spec is not None:
                    specifiers.append(spec)
                has_runtime_body = has_runtime_body or not is_type_only
                i = nxt
                continue
        if depth == 0 and kind == "IDENT" and val == "export" and at_stmt:
            spec, nxt, is_reexport_or_type = _parse_static_export(toks, i)
            if spec is not None:
                specifiers.append(spec)
                has_reexport = True
            has_runtime_body = has_runtime_body or not is_reexport_or_type
            i = nxt
            continue
        if (kind == "IDENT" and val == "import" and (i == 0 or toks[i - 1][:2] != ("PUNCT", "."))
                and i + 3 < n and toks[i + 1][:2] == ("PUNCT", "(")
                and toks[i + 2][0] == "STR" and toks[i + 3][:2] == ("PUNCT", ")")):
            spec = toks[i + 2][1]
            if spec.startswith(".") and not _is_dynamic_import_type_query(toks, i, i + 4):
                specifiers.append(spec)
            i += 4
            continue
        if depth == 0 and not (kind == "PUNCT" and val == ";"):
            has_runtime_body = True
        if kind == "PUNCT":
            depth = depth + 1 if val in "([{" else (max(0, depth - 1) if val in ")]}" else depth)
        i += 1
    return specifiers, (has_reexport and not has_runtime_body)


def _resolve_ts_target(importer, rel):
    base = (importer.parent / rel).resolve()
    stem = base.with_suffix("") if base.suffix in _TS_EXTS else base
    for candidate in (stem, base / "index"):
        for ext in _TS_EXTS:
            target = Path(f"{candidate}{ext}")
            if target.is_file():
                return target.resolve()
    return None


def _html_entry_scripts(desktop_dir):
    index_html = desktop_dir / "index.html"
    if not index_html.is_file():
        return set()
    entries = set()
    for src in _HTML_SCRIPT_SRC_RE.findall(index_html.read_text(encoding="utf-8")):
        if not src.startswith(("http:", "https:", "//")):
            if (candidate := (desktop_dir / src.lstrip("/")).resolve()).is_file():
                entries.add(candidate)
    return entries


def desktop_top_level_components(root=ROOT):
    """Classify top-level non-test `.tsx` files in `desktop/src/components/`."""
    desktop_dir = (Path(root) / "desktop").resolve()
    desktop_src = desktop_dir / "src"
    comp_dir = desktop_src / "components"
    if not comp_dir.is_dir():
        return {}
    components = sorted(
        p.resolve() for p in comp_dir.glob("*.tsx")
        if p.name != "index.tsx" and not ({"test", "spec"} & set(p.stem.split(".")))
    )
    target_set, html_entries = set(components), _html_entry_scripts(desktop_dir)
    edges, is_barrel = {}, {}
    for path in sorted(desktop_src.rglob("*")):
        if (path.suffix not in _TS_EXTS or "__tests__" in path.parts
                or ({"test", "spec"} & set(path.stem.split(".")))):
            continue
        importer = path.resolve()
        specs, reexport_only = analyze_ts_file(
            importer.read_text(encoding="utf-8"),
            is_jsx=importer.suffix in (".tsx", ".jsx"),
        )
        edges[importer] = {
            t for rel in specs if (t := _resolve_ts_target(importer, rel)) is not None and t != importer
        }
        is_barrel[importer] = (importer not in html_entries) and (importer.stem == "index" or reexport_only)

    seeds = [f for f in edges if not is_barrel[f] and f not in target_set]
    reached, queue = set(seeds), deque(seeds)
    while queue:
        for nxt in edges.get(queue.popleft(), ()):
            if nxt not in reached:
                reached.add(nxt)
                queue.append(nxt)
    return {comp.name: LIVE if comp in reached else BUILT for comp in components}
