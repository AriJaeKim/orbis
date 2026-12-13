"""Tokenize relevant JS syntax without evaluating templates or config expressions."""
import re

from .constants import require

TOKEN = re.compile(
    r"""//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|[\w$]+|\.\.\.|\+\+|--|!==?|[^\s]""",
    re.S,
)
REGEX = re.compile(r"/(?:\\[^\n]|\[(?:\\[^\n]|[^\]\\\n])*\]|[^/\\[\n])+/[a-z]*")
REGEX_AFTER = set("([{=,:;!?&|+-*%^~<>") | {
    "!=", "!==", "return", "throw", "case", "yield", "typeof", "void", "else", "do", "await", "delete", "in", "default",
}
BLOCK_AFTER = {";", "else", "do", "try", "finally", "catch"}
CONDITIONS = {"if", "while", "for", "with", "catch", "switch"}
DECLARATION_AFTER = {";", "{", "}", "export", "default"}
RESTRICTED = {"return", "throw", "break", "continue", "yield"}
PAIRS = {"(": ")", "{": "}", "[": "]"}
ESCAPE = re.compile(r"\\(u\{[0-9a-fA-F]+\}|u[0-9a-fA-F]{4}|x[0-9a-fA-F]{2}|.)", re.S)
CONTROLS = {"n": "\n", "r": "\r", "t": "\t", "b": "\b", "f": "\f", "v": "\v", "0": "\0", "\n": ""}


class LineStart(str):
    """A token after a line break, where a statement may end implicitly."""


class FunctionDeclaration(str):
    """A function keyword in statement position."""


def next_token(text, pos, previous):
    start = pos
    while match := TOKEN.search(text, pos):
        pos = match.end()
        word = match[0]
        if word.startswith(("//", "/*")):
            continue
        newline = "\n" in text[start:match.start()]
        if word == "/" and (not previous or previous in REGEX_AFTER):
            regex = REGEX.match(text, match.start())
            if regex:
                return "REGEX", regex.end(), newline
        return word, pos, newline
    return None


def template(text, pos):
    start = pos
    expressions = []
    while pos < len(text):
        if text[pos] == "\\":
            pos += 2
        elif text[pos] == "`":
            literal = '"' + text[start:pos] + '"'
            return (expressions + ["DYNAMIC"] if expressions else [literal]), pos + 1
        elif text.startswith("${", pos):
            inner, pos = scan_tokens(text, pos + len("${"), interpolation=True)
            expressions.extend(["(", *inner, ")"])
        else:
            pos += 1
    raise ValueError("unterminated template literal")


def scan_tokens(text, pos, *, interpolation=False):
    result = []
    conditions = []
    blocks = []
    declarations = set()
    previous = None
    async_statement = False
    while item := next_token(text, pos, previous):
        token, pos, newline = item
        if token == "`":
            nested, pos = template(text, pos)
            result.extend(nested)
            previous = nested[-1]
            continue
        if token == "}" and interpolation and not blocks:
            return result, pos
        depth = len(conditions), len(blocks)
        if token in {"function", "class", "async"}:
            # A line break after an operand permits ASI, but an initializer
            # can continue onto the next line after an operator.
            statement = (not result and not interpolation or previous in DECLARATION_AFTER
                         or newline and (previous in RESTRICTED or previous not in REGEX_AFTER | {".", "/"}))
            if token == "function" and previous == "async" and not newline:
                statement = async_statement
            if token == "async":
                async_statement = statement
            elif statement:
                declarations.add(depth)
                if token == "function":
                    token = FunctionDeclaration(token)
        if token == "{":
            # A statement can start after a block. An object can be a division operand.
            statement = previous is None and (bool(result) or not interpolation)
            nested = previous == "{" and blocks[-1]
            arrow = result[-2:] == ["=", ">"]
            blocks.append(statement or previous in BLOCK_AFTER or depth in declarations or nested or arrow)
            declarations.discard(depth)
        closes_block = token == "}" and blocks and blocks.pop()
        if token == "(":
            control = previous in CONDITIONS and result[-2:-1] != ["."]
            if result[-2:] == ["for", "await"] and result[-3:-2] != ["."]:
                conditions.append("for")
            else:
                conditions.append(previous if control else None)
        for_of = (token == "of" and conditions and conditions[-1] == "for"
                  and previous not in {"(", "let", "const", "var", ".", "="})
        if conditions and conditions[-1] == "for" and (for_of or token == ";"):
            conditions[-1] = "loop"
        closes_condition = token == ")" and conditions and conditions.pop()
        previous = None if closes_condition or closes_block or for_of else token
        if token in REGEX_AFTER and result[-1:] == ["."]:
            previous = "property"
        result.append(LineStart(token) if newline and type(token) is str else token)
    require(not interpolation, "unterminated template interpolation")
    return result, pos


def tokens(text):
    return scan_tokens(text, 0)[0]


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


def decode_escape(match):
    code = match[1]
    if code.startswith(("u", "x")) and len(code) > 1:
        return chr(int(code[1:].strip("{}"), 16))
    return CONTROLS.get(code, code)


def literal(items):
    if len(items) == 1 and items[0].startswith(("'", '"')):
        return ESCAPE.sub(decode_escape, items[0][1:-1])
    return None


def collection(items):
    fields, end = group(items, 0)
    require(end == len(items) - 1, "non-literal collection")
    return fields


def properties(items, *, explicit=False):
    require(items[0] == "{", "expected JS object")
    out = {}
    fields = collection(items)
    if explicit and not all(field[1:2] == [":"] for field in fields):
        return None
    for field in fields:
        key = literal(field[:1]) or field[0]
        out[key] = field[2:] if field[1:2] == [":"] else field
    return out


def grouping(ts, start):
    if not start or ts[start-1] != "(":
        return False
    if start == 1:
        return True
    previous = ts[start-2]
    identifier = previous.replace("$", "_").isidentifier()
    return previous not in {")", "]"} and (not identifier or previous in {"return", "await", "void"})


def declarations(ts):
    """Yield binding positions, ignoring commas nested inside initializers."""
    declaring = [False]
    for i, word in enumerate(ts):
        if word in PAIRS:
            declaring.append(False)
        elif word in PAIRS.values() and len(declaring) > 1:
            declaring.pop()
        elif word == ";":
            declaring[-1] = False
        elif word in {"const", "let", "var"}:
            declaring[-1] = True
            yield i
        elif word == "import" or (word == "," and declaring[-1]):
            yield i


def initializer_end(ts, end):
    if end == len(ts) or ts[end] in {";", ","}:
        return True
    # A newline before a continuation such as +, . or [ does not end the RHS.
    following = ts[end]
    return (isinstance(following, (LineStart, FunctionDeclaration))
            and following.replace("$", "_").isidentifier()
            and following not in {"in", "instanceof", "as", "satisfies"})


def assignment_at(ts, end):
    if ts[end:end+2] in (["<", "="], [">", "="]):
        return False
    while end < len(ts) and ts[end] in "+-*/%&|^<>?":
        end += 1
    return ts[end:end+1] == ["="] and ts[end+1:end+2] != ["="]
