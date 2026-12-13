"""Small YAML reader for XcodeGen and Actions. Scalars remain strings."""
import json
import re
from textwrap import dedent

from .constants import require


def split(text, separator):
    quote = ""
    start = 0
    for i, ch in enumerate(text):
        if quote:
            if ch == quote and (quote == "'" or text[i - 1] != "\\"):
                quote = ""
        elif ch in "\"'" and (not i or text[i - 1] in " \t:[,{"):
            quote = ch
        elif ch == separator:
            if ch == "#" and (not i or text[i - 1].isspace()):
                yield text[:i].rstrip()
                return
            if ch == ",":
                yield text[start:i].strip()
                start = i + 1
    require(not quote, f"unterminated YAML quote: {text}")
    yield text[start:].rstrip()


def scalar(text, flow=False):
    text = text.strip()
    if text.startswith('"'):
        return json.loads(text)
    if text.startswith("'"):
        require(text.endswith("'") and len(text) > 1, "invalid YAML quote")
        return text[1:-1].replace("''", "'")
    if text.startswith(("[", "{")):
        mapping = text.startswith("{")
        require(not flow and text.endswith("}" if mapping else "]"), "unsupported YAML flow")
        items = list(split(text[1:-1].strip(), ",")) if text[1:-1].strip() else []
        if not mapping:
            return [scalar(item, True) for item in items]
        out = {}
        for item in items:
            key, sep, val = item.partition(":")
            require(sep and key not in out, "invalid flow map")
            out[key_name(key)] = scalar(val, True)
        return out
    require(not text.startswith(("&", "*", ">", "|", "!", "<<", "?")), f"unsupported YAML: {text}")
    return text


def key_name(key):
    name = scalar(key, True)
    require(name and name != "<<", "invalid YAML key")
    return name


def loads(source):
    rows = []
    lines = source.split("\n")
    i = 0
    while i < len(lines):
        line = lines[i]
        i += 1
        require(not line.lstrip(" ").startswith("\t"), "tab indentation")
        indent = len(line) - len(line.lstrip(" "))
        body = next(split(line.strip(), "#"))
        if not body or body == "---" and not rows:
            continue
        if body.startswith("- "):
            rows.append((indent, "-", None))
            indent += len(body) - len(body[1:].lstrip())
            body = body[1:].lstrip()
        field = re.fullmatch(r"(.+?):(?:\s+(.*))?", body)
        if not field:
            rows.append((indent, None, scalar(body)))
            continue
        key = key_name(field[1])
        value = field[2]
        if value in ("|", "|-", "|+"):
            start = i
            while i < len(lines) and (not lines[i].strip() or lines[i].startswith(" " * (indent + 1))):
                i += 1
            block = dedent("\n".join(lines[start:i]) + ("\n" if i < len(lines) else ""))
            if value != "|+":
                block = block.rstrip("\n") + ("\n" if value == "|" else "")
            value = block
        elif value is not None:
            value = scalar(value)
        rows.append((indent, key, value))

    def read(at):
        level, kind, value = rows[at]
        if kind is None:
            return value, at + 1
        sequence = kind == "-"
        out = [] if sequence else {}
        while at < len(rows) and rows[at][0] == level:
            _, key, value = rows[at]
            at += 1
            require(key is not None and sequence == (key == "-"), "mixed YAML collection")
            if value is None and at < len(rows) and rows[at][0] > level:
                value, at = read(at)
            if sequence:
                out.append(value)
            else:
                require(key not in out, f"duplicate YAML key {key}")
                out[key] = value
        return out, at

    require(rows, "empty YAML")
    result, end = read(0)
    require(end == len(rows), f"unexpected indentation near {rows[end:end+1]}")
    return result
