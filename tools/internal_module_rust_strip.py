"""Rust comment/string stripping and test-code (`#[cfg(test)]`, `#[test]`, `#![cfg(test)]`) removal."""
import re

_RUST_TOKEN_RE = re.compile(
    r"//[^\n]*|/\*"
    r'|\b(?:b|c)?r(?P<hashes>#*)"[\s\S]*?"(?P=hashes)'
    r'|\b(?:b|c)"(?:\\[\s\S]|[^"\\])*"'
    r'|"(?:\\[\s\S]|[^"\\])*"'
    r"|\bb'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|[\s\S])|[^'\\])'"
    r"|'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|[\s\S])|[^'\\])'"
)
_BLOCK_DELIM_RE = re.compile(r"/\*|\*/")
_VIS_RE = re.compile(r"pub(?:\s*\([^)]*\))?\s+")
_IDENT_RE = re.compile(r"[A-Za-z_]\w*")
_TEST_MACRO_RE = re.compile(r"^(?:::\s*)?(?:[A-Za-z_]\w*\s*::\s*)*test(?:\s*\([\s\S]*\))?$")
_SEMI_ITEMS = frozenset({"const", "static", "use", "type"})
_BLOCK_ITEMS = frozenset({
    "mod", "fn", "struct", "enum", "union", "trait", "impl", "extern", "macro_rules",
})
_QUALIFIERS = frozenset({"default", "const", "async", "unsafe", "extern"})
_CONTROL_BLOCKS = frozenset({"while", "for", "loop", "match"})


def _balanced_end(text, open_pos, left, right):
    depth, i, n = 0, open_pos, len(text)
    while i < n:
        ch = text[i]
        depth += (ch == left) - (ch == right)
        i += 1
        if depth == 0:
            return i
    return n


def _skip_ws(text, pos):
    n = len(text)
    while pos < n and text[pos].isspace():
        pos += 1
    return pos


def _split_cfg_args(inner):
    depth, parts, buf = 0, [], []
    for ch in inner + ",":
        if ch in "()":
            depth += 1 if ch == "(" else -1
            buf.append(ch)
        elif ch == "," and depth == 0:
            if part := "".join(buf).strip():
                parts.append(part)
            buf = []
        else:
            buf.append(ch)
    return parts


def _is_cfg_test_expr(expr):
    cleaned = expr.strip()
    if cleaned == "test":
        return True
    match = re.match(r"^(all|any)\s*\(", cleaned)
    if match and cleaned.endswith(")") and _balanced_end(cleaned, match.end() - 1, "(", ")") == len(cleaned):
        parts = _split_cfg_args(cleaned[match.end():-1])
        if match.group(1) == "all":
            return any(_is_cfg_test_expr(part) for part in parts)
        return bool(parts) and all(_is_cfg_test_expr(part) for part in parts)
    return False


def _is_cfg_test_attr(body):
    cleaned = body.strip()
    match = re.match(r"^cfg\s*\(", cleaned)
    if match and cleaned.endswith(")") and _balanced_end(cleaned, match.end() - 1, "(", ")") == len(cleaned):
        return _is_cfg_test_expr(cleaned[match.end():-1])
    return False


def _is_test_attr_body(body):
    cleaned = body.strip()
    return _is_cfg_test_attr(cleaned) or bool(_TEST_MACRO_RE.fullmatch(cleaned))


def _decode_rust_string(tok):
    start, end = tok.find('"'), tok.rfind('"')
    if start < 0 or end <= start:
        return ""
    raw = tok[start + 1:end]
    return raw if (start > 0 and "r" in tok[:start]) else raw.replace(r"\\", "\\").replace(r'\"', '"')


def _strip_comments_and_strings(text, *, keep_strings=False, placeholders=None):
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
        elif placeholders is not None and '"' in tok:
            idx = len(placeholders)
            placeholders.append(_decode_rust_string(tok))
            out.append(f'"__S{idx}__"' + "\n" * tok.count("\n"))
            pos = match.end()
        else:
            out.append(('""' if '"' in tok else "''") + "\n" * tok.count("\n"))
            pos = match.end()
    return "".join(out)


def strip_rust_comments_and_strings(text, *, keep_strings=False):
    return _strip_comments_and_strings(text, keep_strings=keep_strings)


def _match_attr_at(text, pos):
    """If text[pos:] begins with `#[...]` or `#![...]`, return (is_inner, body, end)."""
    n = len(text)
    if pos >= n or text[pos] != "#":
        return None
    i = _skip_ws(text, pos + 1)
    is_inner = False
    if i < n and text[i] == "!":
        is_inner = True
        i = _skip_ws(text, i + 1)
    if i >= n or text[i] != "[":
        return None
    end = _balanced_end(text, i, "[", "]")
    return is_inner, text[i + 1:end - 1], end


def _skip_qualifiers(text, pos):
    """Advance past visibility and item qualifiers, returning (kw, kw_start, kw_end, is_pub)."""
    n, k, is_pub = len(text), _skip_ws(text, pos), False
    if vis := _VIS_RE.match(text, k):
        is_pub = True
        k = _skip_ws(text, vis.end())
    while k < n:
        ident = _IDENT_RE.match(text, k)
        if not ident:
            return "", k, k, is_pub
        kw = ident.group(0)
        if kw not in _QUALIFIERS:
            return kw, ident.start(), ident.end(), is_pub
        nxt_pos = _skip_ws(text, ident.end())
        if kw == "extern" and nxt_pos < n and text[nxt_pos] == '"':
            end_str = text.find('"', nxt_pos + 1)
            nxt_pos = _skip_ws(text, (end_str + 1) if end_str >= 0 else n)
        if kw == "extern" and nxt_pos < n and text[nxt_pos] == "{":
            return "extern", ident.start(), ident.end(), is_pub
        nxt = _IDENT_RE.match(text, nxt_pos)
        nxt_kw = nxt.group(0) if nxt else ""
        if kw == "const" and nxt_kw not in ("fn", "unsafe", "extern"):
            return "const", ident.start(), ident.end(), is_pub
        if kw == "async" and nxt_kw not in ("fn", "unsafe", "extern", "move"):
            return "async", ident.start(), ident.end(), is_pub
        if kw == "unsafe" and nxt_kw not in ("fn", "extern", "trait", "impl"):
            return "unsafe", ident.start(), ident.end(), is_pub
        k = nxt_pos
    return "", k, k, is_pub


def _matching_angle_end(text, start):
    n, depth, angle, i = len(text), 0, 1, start + 1
    while i < n:
        ch = text[i]
        if ch == "{" and depth == 0:
            prev = i - 1
            while prev > start and text[prev].isspace():
                prev -= 1
            if text[prev] not in ("<", ",", "="):
                return None
            depth += 1
        elif ch in "([{":
            depth += 1
        elif ch in ")]}":
            if depth == 0:
                return None
            depth -= 1
        elif depth == 0:
            if ch == ";" or (ch == "=" and i + 1 < n and text[i + 1] in (">", "=")):
                return None
            if ch in ("&", "|") and i + 1 < n and text[i + 1] == ch:
                return None
            if ch == "<" and (i + 1 >= n or text[i + 1] not in ("<", "=")):
                angle += 1
            elif ch == ">" and text[i - 1] not in ("-", "="):
                angle -= 1
                if angle == 0:
                    return i + 1
        i += 1
    return None


def _consume_block_header_and_body(text, j, *, allow_generics=True):
    """Scan a block item header (respecting parens/brackets/const-generic `{}`) and consume `{...}` or `;`."""
    n, pb_depth = len(text), 0
    while j < n:
        ch = text[j]
        if ch in "([":
            pb_depth += 1
        elif ch in ")]":
            pb_depth = max(0, pb_depth - 1)
        elif ch == "<" and pb_depth == 0 and (j + 1 >= n or text[j + 1] not in ("<", "=")):
            end = _matching_angle_end(text, j)
            if end is not None:
                is_turbofish = text[:j].rstrip().endswith("::")
                is_qpath = text[_skip_ws(text, end):].startswith("::")
                if allow_generics or is_turbofish or is_qpath:
                    j = end
                    continue
        elif ch == "{":
            end = _balanced_end(text, j, "{", "}")
            if pb_depth == 0:
                return end
            j = end
            continue
        elif ch == ";" and pb_depth == 0:
            return j + 1
        j += 1
    return n


def _consume_control_expr(text, j, kw):
    n = len(text)
    if kw in ("if", "while"):
        nxt = _IDENT_RE.match(text, _skip_ws(text, j + len(kw)))
        if nxt and nxt.group(0) == "let":
            cur, depth = nxt.end(), 0
            while cur < n:
                ch = text[cur]
                if ch in "([{":
                    depth += 1
                elif ch in ")]}":
                    depth = max(0, depth - 1)
                elif ch == "=" and depth == 0 and (cur + 1 >= n or text[cur + 1] not in ("=", ">")):
                    j = cur + 1
                    break
                cur += 1
    end = _consume_block_header_and_body(text, j, allow_generics=False)
    if kw != "if":
        return end
    nxt = _IDENT_RE.match(text, _skip_ws(text, end))
    if not nxt or nxt.group(0) != "else":
        return end
    after_else = _skip_ws(text, nxt.end())
    maybe_if = _IDENT_RE.match(text, after_else)
    if maybe_if and maybe_if.group(0) == "if":
        return _consume_control_expr(text, after_else, "if")
    if after_else < n and text[after_else] == "{":
        return _balanced_end(text, after_else, "{", "}")
    return end


def _consume_semi_stmt(text, j):
    n, depth = len(text), 0
    while j < n:
        ch = text[j]
        depth += (ch in "([{") - (ch in ")]}")
        if ch == ";" and depth <= 0:
            return j + 1
        j += 1
    return n


def _consume_cfg_item(text, j):
    n = len(text)
    j = _skip_ws(text, j)
    if j >= n:
        return n
    if text[j] == "{":
        return _balanced_end(text, j, "{", "}")
    kw, kw_start, kw_end, _ = _skip_qualifiers(text, j)
    if kw in _SEMI_ITEMS or kw == "let":
        return _consume_semi_stmt(text, j)
    if kw == "macro_rules":
        cur = _skip_ws(text, kw_end)
        if cur < n and text[cur] == "!":
            cur = _skip_ws(text, cur + 1)
            if ident := _IDENT_RE.match(text, cur):
                cur = _skip_ws(text, ident.end())
            if cur < n and text[cur] in "([{":
                end = _balanced_end(text, cur, text[cur], {"(": ")", "[": "]", "{": "}"}[text[cur]])
                nxt = _skip_ws(text, end)
                return nxt + 1 if text[cur] != "{" and nxt < n and text[nxt] == ";" else end
    if kw in _BLOCK_ITEMS:
        return _consume_block_header_and_body(text, kw_start)
    if kw in ("unsafe", "async"):
        cur = _skip_ws(text, kw_end)
        if kw == "async" and (mv := _IDENT_RE.match(text, cur)) and mv.group(0) == "move":
            cur = _skip_ws(text, mv.end())
        if cur < n and text[cur] == "{":
            return _balanced_end(text, cur, "{", "}")
    if kw == "if" or kw in _CONTROL_BLOCKS:
        return _consume_control_expr(text, kw_start, kw)
    depth = angle = 0
    while j < n:
        ch = text[j]
        if ch in "([{":
            if ch == "{" and depth == 0 and j > 0 and text[:j].rstrip().endswith("!"):
                end = _balanced_end(text, j, "{", "}")
                nxt = _skip_ws(text, end)
                return nxt + 1 if nxt < n and text[nxt] == ";" else end
            depth += 1
        elif ch in ")]}":
            if depth == 0:
                return j
            depth -= 1
        elif ch == "=" and depth == 0 and j + 1 < n and text[j + 1] == ">":
            angle = 0
            arm_start = _skip_ws(text, j + 2)
            if arm_start < n and text[arm_start] == "{":
                end = _balanced_end(text, arm_start, "{", "}")
                nxt = _skip_ws(text, end)
                return nxt + 1 if nxt < n and text[nxt] == "," else end
            arm_kw = _IDENT_RE.match(text, arm_start)
            if arm_kw and (arm_kw.group(0) == "if" or arm_kw.group(0) in _CONTROL_BLOCKS):
                end = _consume_control_expr(text, arm_start, arm_kw.group(0))
                nxt = _skip_ws(text, end)
                return nxt + 1 if nxt < n and text[nxt] == "," else end
            j += 2
            continue
        elif ch == "<" and depth == 0 and (j + 1 >= n or text[j + 1] not in ("<", "=")):
            if _matching_angle_end(text, j) is not None:
                angle += 1
        elif ch == ">" and depth == 0 and angle > 0 and (j == 0 or text[j - 1] not in ("-", "=")):
            angle -= 1
        elif ch == ";" and depth == 0:
            return j + 1
        elif ch == "," and depth == 0 and angle == 0:
            return j + 1
        j += 1
    return n


def _mask_preserving_newlines(segment):
    return "".join("\n" if ch == "\n" else " " for ch in segment)


def strip_cfg_test(text, *, preserve_offsets=False):
    """Strip `#![cfg(test)]` files/blocks, `#[cfg(test)]` items, and `#[...test]` functions.

    When preserve_offsets is True, removed spans are replaced with spaces/newlines so every
    character offset and line number matches the original text.
    """
    res, brace_marks, pos, n = [], [], 0, len(text)
    while pos < n:
        ch = text[pos]
        if ch == "{":
            brace_marks.append(len(res))
            res.append(ch)
            pos += 1
            continue
        if ch == "}":
            if brace_marks:
                brace_marks.pop()
            res.append(ch)
            pos += 1
            continue
        if ch == "#" and (attr := _match_attr_at(text, pos)) is not None:
            is_inner, body, end = attr
            if is_inner:
                if _is_cfg_test_attr(body):
                    if not brace_marks:
                        return _mask_preserving_newlines(text) if preserve_offsets else ""
                    mark = brace_marks.pop()
                    prefix = "".join(res[:mark])
                    if mod_m := re.search(
                        r"(?:^|[;{}])\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+[A-Za-z_]\w*\s*$",
                        prefix,
                    ):
                        keep = mod_m.start() + (1 if prefix[mod_m.start()] in ";{}" else 0)
                        if preserve_offsets:
                            tail_len = len(prefix) - keep
                            idx = mark - 1
                            while tail_len > 0 and idx >= 0:
                                chunk = res[idx]
                                if len(chunk) <= tail_len:
                                    res[idx] = _mask_preserving_newlines(chunk)
                                    tail_len -= len(chunk)
                                else:
                                    split = len(chunk) - tail_len
                                    res[idx] = chunk[:split] + _mask_preserving_newlines(chunk[split:])
                                    tail_len = 0
                                idx -= 1
                            for idx in range(mark, len(res)):
                                res[idx] = _mask_preserving_newlines(res[idx])
                        else:
                            res[:] = [prefix[:keep]]
                    else:
                        if preserve_offsets:
                            for idx in range(mark + 1, len(res)):
                                res[idx] = _mask_preserving_newlines(res[idx])
                        else:
                            del res[mark + 1:]
                    depth, cur = 1, end
                    while cur < n and depth > 0:
                        depth += (text[cur] == "{") - (text[cur] == "}")
                        cur += 1
                    if preserve_offsets:
                        if not mod_m and depth == 0 and cur > pos and text[cur - 1] == "}":
                            res.append(_mask_preserving_newlines(text[pos:cur - 1]) + "}")
                        else:
                            res.append(_mask_preserving_newlines(text[pos:cur]))
                    elif not mod_m:
                        res.append("}")
                    pos = cur
                    continue
                res.append(text[pos:end])
                pos = end
                continue
            stack_start, bodies, cur = pos, [body], end
            while True:
                nxt_attr = _match_attr_at(text, _skip_ws(text, cur))
                if nxt_attr is None or nxt_attr[0]:
                    break
                bodies.append(nxt_attr[1])
                cur = nxt_attr[2]
            if any(_is_test_attr_body(b) for b in bodies):
                end_item = _consume_cfg_item(text, cur)
                if preserve_offsets:
                    res.append(_mask_preserving_newlines(text[stack_start:end_item]))
                pos = end_item
                continue
            res.append(text[stack_start:cur])
            pos = cur
            continue
        res.append(ch)
        pos += 1
    return "".join(res)


def strip_rust(text):
    """Strip comments, string/char literals, and test-only regions from Rust source."""
    return strip_cfg_test(strip_rust_comments_and_strings(text))
