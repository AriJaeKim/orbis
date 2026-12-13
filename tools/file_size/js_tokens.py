"""Tokenize relevant JS syntax without evaluating templates or config expressions."""
import re

from .constants import require

TOKEN = re.compile(
    r"""//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|[\w$]+|[^\s]""",
    re.S,
)
REGEX = re.compile(r"/(?:\\[^\n]|\[(?:\\[^\n]|[^\]\\\n])*\]|[^/\\[\n])+/[a-z]*")
REGEX_AFTER = set("([{=,:;!?&|+-*%^~<>") | {"return", "throw", "case", "yield", "typeof", "void"}
PAIRS = {"(": ")", "{": "}", "[": "]"}


def next_token(text, pos, previous):
    while match := TOKEN.search(text, pos):
        pos = match.end()
        word = match[0]
        if word.startswith(("//", "/*")):
            continue
        if word == "/" and (not previous or previous in REGEX_AFTER):
            regex = REGEX.match(text, match.start())
            if regex:
                return "REGEX", regex.end()
        return word, pos
    return None


def tokens(text):
    result = []
    pos = 0
    while item := next_token(text, pos, result[-1] if result else None):
        token, pos = item
        if token == "`":
            start = pos
            dynamic = False
            while pos < len(text):
                if text[pos] == "\\":
                    pos += 2
                    continue
                if text[pos] == "`":
                    break
                if text.startswith("${", pos):
                    dynamic = True
                    end = expression_end(text, pos + 2)
                    result.extend(["(", *tokens(text[pos + 2:end]), ")"])
                    pos = end
                pos += 1
            token = "DYNAMIC" if dynamic else '"' + text[start:pos] + '"'
            pos += 1
        result.append(token)
    return result


def expression_end(text, pos):
    depth = 1
    previous = None
    while item := next_token(text, pos, previous):
        previous, pos = item
        depth += (previous == "{") - (previous == "}")
        if not depth:
            return pos - 1
    raise ValueError("unterminated template interpolation")


def group(items, start):
    stack = [PAIRS[items[start]]]
    result = []
    arg = []
    for i in range(start + 1, len(items)):
        t = items[i]
        if t == stack[-1]:
            stack.pop()
            if not stack:
                if arg:
                    result.append(arg)
                return result, i
        elif t in PAIRS:
            stack.append(PAIRS[t])
        if t == "," and len(stack) == 1:
            result.append(arg)
            arg = []
        else:
            arg.append(t)
    raise ValueError(f"unclosed group near {items[start:start+4]}")


def literal(items):
    if len(items) == 1 and items[0].startswith(("'", '"')):
        return items[0][1:-1]
    return None


def collection(items):
    fields, end = group(items, 0)
    require(end == len(items) - 1, "non-literal collection")
    return fields


def properties(items):
    require(items[0] == "{", "expected JS object")
    out = {}
    for field in collection(items):
        key = literal(field[:1]) or field[0]
        out[key] = field[2:] if field[1:2] == [":"] else field
    return out
