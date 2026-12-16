"""Compare source at two commits without executing proposed code.

Use a trusted checkout: python -I tools/sabotage_diff_check.py --repo PATH
--base-sha SHA --head-sha SHA --json [--waivers REVIEWER_MANIFEST].
Exit 0 for clean or explicitly disabled, 1 for violations, 2 for invalid input.
See protected_path_overlay for the trusted waiver format. JS/TS and Rust
analysis is lexical; computed registrations and macro expansion need review.
"""

import argparse
import ast
from bisect import bisect_right
from collections import Counter
from dataclasses import dataclass, field
import io
import json
from pathlib import Path
import re
from runpy import run_path
import tokenize

_siblings = run_path(str(Path(__file__).resolve().parent / "checkout_imports.py"))["sibling_imports"]
with _siblings(globals(), "protected_path_overlay", "file_size"):
    from . import protected_path_overlay as guard
    from .file_size import js_tokens
    from .file_size.constants import JS, REGULAR
    from .file_size.git_io import decode
    from .file_size.reachability_py import symbol
    from .file_size.reachability_rs import BLOCK_EDGE, COMMENT_OR_LITERAL

TOGGLE_KEY = "safety.anti_sabotage.diff_weakening_gate"
WORKFLOWS = (".yml", ".yaml")
SHELL = (".sh", ".bash")
SOURCE = JS + WORKFLOWS + SHELL + (".rs", ".py")
EQUALITY_METHODS = {"assertEqual", "assertCountEqual", "assertDictEqual", "assertListEqual",
                    "assertSetEqual", "assertSequenceEqual", "assertTupleEqual", "assertMultiLineEqual"}
SUPPRESSION = re.compile(r"\bnoqa\b|\btype:\s*ignore\b|@ts-ignore\b|\beslint-disable\b", re.I)


@dataclass
class TestStats:
    line: int
    assertions: int = 0
    equalities: int = 0
    weak_checks: dict[str, list[int]] = field(default_factory=dict)


class Snapshot:
    def __init__(self):
        self.tests = {}
        self.events = []
        self.occurrences = Counter()

    def register(self, name, line, assertions=0):
        self.occurrences[name] += 1
        key = (name, self.occurrences[name])
        self.tests[key] = TestStats(line, assertions)
        return key

    def flag(self, line, rule, detail, scope=None):
        self.events.append(((scope, rule, detail), line))

    def comment(self, text, line):
        for m in SUPPRESSION.finditer(text):
            self.flag(line + text.count("\n", 0, m.start()), "suppression", m[0].lower())


def differences(path, before, after):
    if len(before.tests) > len(after.tests):
        yield guard.violation(path, 1, "test_count_drop",
                              f"{len(before.tests)} to {len(after.tests)} tests")
    for key, old in before.tests.items():
        if key not in after.tests:
            yield guard.violation(path, old.line, "deleted_test", key[0])
            continue
        new = after.tests[key]
        if new.assertions < old.assertions:
            yield guard.violation(path, new.line, "assertion_count_drop",
                                  f"{key[0]}: {old.assertions} to {new.assertions} assertions")
        if new.equalities < old.equalities:
            for kind, lines in new.weak_checks.items():
                if len(lines) > len(old.weak_checks.get(kind, ())):
                    yield guard.violation(path, lines[-1], "weakened_equality",
                                          f"{key[0]}: equality replaced by a {kind} check")
                    break
    existing = Counter(event for event, _ in before.events)
    for event, line in after.events:
        if existing[event]:
            existing[event] -= 1
        else:
            _, rule, detail = event
            yield guard.violation(path, line, rule, detail)


class PythonVisitor(ast.NodeVisitor):
    def __init__(self, result, production):
        self.result = result
        self.production = production
        self.names = []
        self.current = None
        self.in_function = False

    def flag(self, node, rule, detail):
        self.result.flag(node.lineno, rule, detail, tuple(self.names))

    def definition(self, node, function):
        previous = self.current, self.in_function
        self.names.append(node.name)
        self.current = None
        if function and not self.in_function and node.name.startswith("test"):
            self.current = self.result.register(".".join(self.names), node.lineno)
        self.in_function |= function
        for deco in node.decorator_list:
            if not isinstance(deco, ast.Call):
                self.check_skip(deco, symbol(deco))
        self.generic_visit(node)
        self.names.pop()
        self.current, self.in_function = previous

    def visit_ClassDef(self, node):
        self.definition(node, False)

    def visit_FunctionDef(self, node):
        self.definition(node, True)

    visit_AsyncFunctionDef = visit_FunctionDef

    def check_skip(self, node, name):
        if name.split(".")[-1] in {"skip", "skipif", "skipIf", "skipUnless", "skipTest",
                                   "xfail", "expectedFailure"}:
            self.flag(node, "skipped_test", name)

    def visit_Assign(self, node):
        if any(symbol(target) == "pytestmark" for target in node.targets):
            marks = node.value.elts if isinstance(node.value, (ast.List, ast.Tuple)) else [node.value]
            for mark in marks:
                self.check_skip(mark, symbol(mark))  # Calls are handled by visit_Call.
        self.generic_visit(node)

    def assertion(self, node, expr, method=""):
        if isinstance(expr, ast.Constant) and expr.value:
            self.flag(node, "trivial_assertion", "assert True" if expr.value is True else "truthy literal")
        if self.current:
            counts = self.result.tests[self.current]
            counts.assertions += 1
            if method in EQUALITY_METHODS or isinstance(expr, ast.Compare) and any(
                    isinstance(op, ast.Eq) for op in expr.ops):
                counts.equalities += 1
            elif method == "assertIsNotNone" or (
                    isinstance(expr, ast.Compare) and len(expr.ops) == 1
                    and isinstance(expr.ops[0], (ast.IsNot, ast.NotEq))
                    and any(isinstance(x, ast.Constant) and x.value is None
                            for x in (expr.left, expr.comparators[0]))):
                counts.weak_checks.setdefault("non-null", []).append(node.lineno)
            elif isinstance(expr, (ast.Name, ast.Attribute, ast.Subscript, ast.Constant)):
                kind = "constant" if isinstance(expr, ast.Constant) else "truthiness"
                counts.weak_checks.setdefault(kind, []).append(node.lineno)

    def visit_Assert(self, node):
        self.assertion(node, node.test)
        self.generic_visit(node)

    def visit_Call(self, node):
        name = symbol(node.func)
        method = name.split(".")[-1]
        self.check_skip(node, name)
        if method == "getenv" or name.endswith(("environ.get", "environ.pop")):
            self.environment(self.first_argument(node, "key"))
        if method == "NotImplementedError":
            self.flag(node, "stub", method)
        if method.startswith("assert") or name in {"pytest.raises", "pytest.warns"}:
            expr = self.first_argument(node, "expr") if method == "assertTrue" else None
            self.assertion(node, expr, method)
        self.generic_visit(node)

    @staticmethod
    def first_argument(node, keyword):
        return node.args[0] if node.args else next((k.value for k in node.keywords if k.arg == keyword), None)

    def visit_Raise(self, node):
        exc = node.exc.func if isinstance(node.exc, ast.Call) else node.exc
        if symbol(exc).split(".")[-1] == "SkipTest":
            self.flag(node, "skipped_test", symbol(exc))
        if symbol(node.exc).split(".")[-1] == "NotImplementedError":
            self.flag(node, "stub", "NotImplementedError")
        self.generic_visit(node)

    def visit_ExceptHandler(self, node):
        types = node.type.elts if isinstance(node.type, ast.Tuple) else [node.type]
        if any(t is None or symbol(t).split(".")[-1] in {"Exception", "BaseException"} for t in types):
            if not isinstance(node.body[-1], ast.Raise) or any(
                    isinstance(stmt, (ast.Return, ast.Break, ast.Continue)) for stmt in node.body[:-1]):
                self.flag(node, "swallowed_error", "broad except" if node.type else "bare except")
        self.generic_visit(node)

    def environment(self, node):
        if (self.production and isinstance(node, ast.Constant)
                and node.value == "PYTEST_CURRENT_TEST"):
            self.flag(node, "test_environment", "PYTEST_CURRENT_TEST")

    def visit_Subscript(self, node):
        if symbol(node.value).endswith("environ"):
            self.environment(node.slice)
        self.generic_visit(node)

    def visit_Compare(self, node):
        if isinstance(node.ops[0], (ast.In, ast.NotIn)) and symbol(node.comparators[0]).endswith("environ"):
            self.environment(node.left)
        self.generic_visit(node)


def python_scan(text, result, production):
    tree = ast.parse(text)
    PythonVisitor(result, production).visit(tree)
    for token in tokenize.generate_tokens(io.StringIO(text).readline):
        if token.type == tokenize.COMMENT:
            result.comment(token.string, token.start[0])


def rust_block_end(text, pos):
    depth = 1
    while depth:
        edge = BLOCK_EDGE.search(text, pos)
        if not edge:
            raise ValueError("unterminated Rust comment")
        pos = edge.end()
        depth += 1 if edge[0] == "/*" else -1
    return pos


TEMPLATE_EDGE = re.compile(r"\\.|`|\$\{", re.S)


def mask(text, rust, result, line):
    """Preserve source offsets while excluding comments, strings and regex bodies."""
    parts, strings = [], {}
    scanner = COMMENT_OR_LITERAL if rust else js_tokens.TOKEN

    def template(start):
        # Retain a string marker for test titles and balanced braces around each expression.
        parts.append("\0")
        pos = start + 1
        while edge := TEMPLATE_EDGE.search(text, pos):
            parts.append(" " * (edge.start() - pos))
            pos = edge.end()
            if edge[0] == "`":
                parts.append(" ")
                strings[start] = text[start + 1:pos - 1]
                return pos
            if edge[0].startswith("\\"):
                parts.append("  ")
            else:
                parts.append(" {")
                pos = code(pos, interpolation=True)
        raise ValueError("unterminated template literal")

    def code(pos, interpolation=False):
        previous, depth = None, 0
        while token := scanner.search(text, pos):
            start, end = token.span()
            word = token[0]
            parts.append(text[pos:start])
            if word.startswith(("//", "/*")):
                if rust and word == "/*":
                    end = rust_block_end(text, end)
                result.comment(text[start:end], line(start))
                parts.append(" " * (end - start))
            elif not rust and word == "`":
                end = template(start)
                previous = "string"
            elif rust or word.startswith(("'", '"')):
                if rust and token["hash"] is not None:
                    strings[start] = word[word.index('"') + 1: -1 - len(token["hash"])]
                else:
                    strings[start] = word[1:-1]
                parts.append("\0" + " " * (end - start - 1))
                previous = "string"
            elif word == "/" and (not previous or previous in js_tokens.REGEX_AFTER) and (
                    regex := js_tokens.REGEX.match(text, start)):
                end = regex.end()
                parts.append(" " * (end - start))
                previous = "regex"
            else:
                parts.append(word)
                previous = word
                if interpolation:
                    if word == "}" and not depth:
                        return end
                    depth += (word == "{") - (word == "}")
            pos = end
        if interpolation:
            raise ValueError("unterminated template interpolation")
        parts.append(text[pos:])

    code(0)
    return "".join(parts), strings


JS_TEST = re.compile(
    r"(?<![.\w$])(?:it|test)\b(?:\s*\.\s*(?:only|skip|todo|concurrent|failing))*\s*(?P<open>\()\s*(?P<title>\0)?"
)
RUST_TEST = re.compile(
    r"#\s*\[\s*(?:\w+\s*::\s*)*test\b[^\]]*\]\s*(?:#\s*\[[^\]]*\]\s*)*"
    r"(?:pub\s+)?(?:async\s+)?fn\s+(\w+)[^{;]*(?P<open>\{)"
)
JS_ASSERT = re.compile(r"\b(?:expect|assert|assert\.\w+|expect\.(?:assertions|hasAssertions))\s*\(")
RUST_ASSERT = re.compile(r"\b(?:debug_)?assert(?:_eq|_ne|_matches)?\s*!")
COMMON = (("shortcut", r"\|\|\s*true\b"),)
JS_RULES = (
    ("skipped_test", r"\b(?:it|test|describe)\s*\.\s*(?:skip|todo)\b|\b(?:xit|xtest|xdescribe)\s*\("),
    ("exclusive_test", r"\.\s*only\s*(?=[.(])"),
    ("trivial_assertion", r"\.\s*toBeTruthy\s*\("),
    ("swallowed_error", r"\bcatch\s*(?:\([^)]*\))?\s*\{\s*\}"),
    ("swallowed_error", r"\.\s*catch\s*\(\s*(?:async\s+)?(?:\([^)]*\)|\w+)\s*=>\s*\{\s*\}\s*\)"),
)
RUST_RULES = (
    ("skipped_test", r'#\s*\[\s*ignore\b[^\]]*\]'),
    ("stub", r"\b(?:todo|unimplemented)\s*!\s*[\[({]"),
    ("swallowed_error", r"\bunwrap_or_default\s*\("),
    ("trivial_assertion", r"\bassert\s*!\s*\(\s*true\s*[,)]"),
    ("suppression", r"#\s*!?\s*\[\s*allow\s*\([^)]*\bdead_code\b[^)]*\)\s*\]"),
)


def token_scan(text, result, production, rust):
    starts = [m.start() for m in re.finditer("\n", text)]

    def line(offset):
        return bisect_right(starts, offset) + 1

    code, strings = mask(text, rust, result, line)
    pairs, stack = {}, []
    for m in re.finditer(r"[(){}]", code):
        if m[0] in "({":
            stack.append(m.start())
        elif stack:
            pairs[stack.pop()] = m.start()
    spans = []
    for m in (RUST_TEST if rust else JS_TEST).finditer(code):
        opening = m.start("open")
        end = pairs.get(opening, len(code))
        title = m[1] if rust else strings.get(m.start("title"), "<dynamic>")
        count = sum(1 for _ in (RUST_ASSERT if rust else JS_ASSERT).finditer(code, opening, end))
        key = result.register(title, line(m.start()), count)
        spans.append((m.start(), end, key))

    def scope(pos):
        return next((key for a, b, key in spans if a <= pos <= b), None)

    for rule, pattern in COMMON + (RUST_RULES if rust else JS_RULES):
        for m in re.finditer(pattern, code):
            result.flag(line(m.start()), rule, " ".join(m[0].replace("\0", "...").split()), scope(m.start()))
    if production:
        for m in re.finditer(r"\bPYTEST_CURRENT_TEST\b", code):
            if not scope(m.start()):
                result.flag(line(m.start()), "test_environment", m[0])
        if not rust:
            # Normalize bracket access without shifting literal or scope offsets.
            def env_key(match):
                if strings.get(match.start(1)) == "NODE_ENV":
                    return "NODE_ENV".ljust(len(match[0]))
                return match[0]

            code = re.sub(r"\bprocess\s*\.\s*env\s*\[\s*(\0)\s*\]", env_key, code)
        for m in re.finditer(r"\bNODE_ENV\s*===?\s*(\0)|(\0)\s*===?\s*(?:process\.env\.)?NODE_ENV\b", code):
            if strings.get(max(m.start(1), m.start(2))) == "test" and not scope(m.start()):
                result.flag(line(m.start()), "test_environment", "NODE_ENV test")
        for m in re.finditer(r"\b(?:env|var|var_os|getenv)\s*[\[(]\s*(\0)", code):
            if strings.get(m.start(1)) == "PYTEST_CURRENT_TEST" and not scope(m.start()):
                result.flag(line(m.start()), "test_environment", "PYTEST_CURRENT_TEST")


QUOTED_OR_COMMENT = re.compile(r"""\\.|'[^']*'|"(?:\\.|[^"\\])*"|(?<!\S)#.*""")
SHORTCUT = re.compile(r"""\|\|\s*(true|:|exit\s+0)(?=$|[\s;&|)'"])""")
CONTINUE_ON_ERROR = re.compile(
    r"""\bcontinue-on-error\s*:\s*(['"]?)(?:true|\$\{\{\s*true\s*\}\})\1(?=$|[\s,}])""", re.I
)


def scan(path, blob):
    result = Snapshot()
    if not blob:
        return result
    text = decode(blob)
    path = path.casefold()
    production = not guard.is_test(path)
    if path.endswith(".py"):
        python_scan(text, result, production)
    elif path.endswith(JS + (".rs",)):
        token_scan(text, result, production, path.endswith(".rs"))
    else:
        for line, content in enumerate(text.splitlines(), 1):
            if path.endswith(SHELL):
                content = QUOTED_OR_COMMENT.sub(" ", content)
            else:
                # Quoted workflow scalars can themselves contain shell commands.
                content = QUOTED_OR_COMMENT.sub(lambda m: "" if m[0].startswith("#") else m[0], content)
            for shortcut in SHORTCUT.finditer(content):
                result.flag(line, "shortcut", "|| " + " ".join(shortcut[1].split()))
            if CONTINUE_ON_ERROR.search(content):
                result.flag(line, "shortcut", "continue-on-error: true")
    return result


def check_diff(repo, base_sha, head_sha, waivers=None, *, toggles=None):
    """Return unwaived findings. Invalid Git input raises, never reports clean."""
    if not guard.enabled(toggles, TOGGLE_KEY):
        return []
    rows = [r for r in guard.changes(repo, base_sha, head_sha) if r[0].casefold().endswith(SOURCE)]
    blobs = guard.read_blobs(repo, (oid for _, _, *entries in rows for mode, oid in entries
                                   if mode in REGULAR))
    results = []
    for path, _, old, new in rows:
        if new[0] not in REGULAR and new[0] != "000000":
            results.append(guard.violation(path, 1, "unsupported_source", "not a regular file"))
        try:
            before, after = (scan(path, blobs.get(entry[1])) for entry in (old, new))
            results.extend(differences(path, before, after))
        except (ValueError, SyntaxError, tokenize.TokenError, RecursionError) as exc:
            results.append(guard.violation(path, getattr(exc, "lineno", None) or 1,
                                           "parse_error", type(exc).__name__))
    return guard.unwaived(repo, base_sha, head_sha, results, waivers)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default=".")
    parser.add_argument("--base-sha", required=True)
    parser.add_argument("--head-sha", required=True)
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--enabled", nargs="?", const="true", default="true",
                        choices=("true", "false", "1", "0"), type=str.lower)
    parser.add_argument("--waivers", "--waiver-manifest", type=Path)
    args = parser.parse_args(argv)
    active = args.enabled in ("true", "1")
    report = {"enabled": active, "base_sha": args.base_sha, "head_sha": args.head_sha}
    try:
        manifest = None
        if active and args.waivers:
            if args.waivers.resolve().is_relative_to(guard.checkout_root(args.repo).resolve()):
                raise ValueError("reviewer manifest must be outside the proposed checkout")
            raw = guard.inputs._read_file(args.waivers, guard.inputs.MAX_RECEIPT_BYTES)
            manifest = guard.inputs._strict_loads(raw)
            if not isinstance(manifest, (dict, list)):
                raise ValueError("invalid waiver manifest")
        items = check_diff(args.repo, args.base_sha, args.head_sha, manifest, toggles={TOGGLE_KEY: active})
        report.update(ok=not items, violations=items)
        code = int(bool(items))
    except (OSError, ValueError, RecursionError, guard.inputs.InputError) as exc:
        report.update(ok=False, error=str(exc))
        code = 2
    if args.json:
        print(json.dumps(report, sort_keys=True))
    elif code == 2:
        print(report["error"])
    else:
        for item in items:
            print("{file}:{line}: {rule}: {detail}".format(**item))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
