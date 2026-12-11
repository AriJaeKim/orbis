"""Source-level contract checks: run even without a JDK; JVM coverage lives in test_android_linkcheck.py."""
import ast
from collections import Counter
import importlib.util
import ipaddress
import json
from pathlib import Path
import re
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent
PYTHON = ROOT / 'tests' / 'support' / 'remote_desk.py'
JAVA = ROOT / 'android' / 'src' / 'cuw' / 'companion' / 'LinkCheck.java'
STRING = r'"(?:\\.|[^"\\])*"'


def load_generator():
    spec = importlib.util.spec_from_file_location('generate_link_fixtures', ROOT / 'tests'
                                               / 'generate_link_fixtures.py')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def assignments():
    return {n.targets[0].id: n.value for n in ast.parse(PYTHON.read_text(encoding='utf-8')).body
            if isinstance(n, ast.Assign) and isinstance(n.targets[0], ast.Name)}


def declaration(java, name):
    match = re.search(r'\b' + re.escape(name) + r'\s*=\s*(.*?);', java, re.S)
    if not match:
        raise AssertionError('missing Java constant: ' + name)
    return match.group(1).strip()


def java_text(expression, constants):
    """Evaluate just the string/constant concatenations used by the reviewed Java contract."""
    # Tokenize plus outside strings; splitting on '+' also splits regex character classes.
    tokens = re.findall(STRING + r'|\+|[A-Z_]+', expression)
    remainder = re.sub(STRING + r'|\+|[A-Z_]+', '', expression)
    if remainder.strip():
        raise AssertionError('unsupported Java contract expression: ' + expression)
    parts = []
    for token in tokens:
        if token == '+':
            continue
        if token.startswith('"'):
            parts.append(json.loads(token))
        elif token in constants:
            parts.append(constants[token])
        else:
            raise AssertionError('unsupported Java contract expression: ' + expression)
    return ''.join(parts)


def python_reason(node, constants):
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return node.value
    if isinstance(node, ast.Name) and node.id in constants:
        return constants[node.id]
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
        return python_reason(node.left, constants) + python_reason(node.right, constants)
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Mod):
        template = python_reason(node.left, constants)
        if isinstance(node.right, ast.Name) and node.right.id == 'MAX_LEN':
            return template.replace('%d', '{MAX_LEN}')
        if ast.dump(node.right) == ast.dump(ast.parse('word.group(1)', mode='eval').body):
            return template.replace('%s', '{word}')
    raise AssertionError('unsupported Python reason: ' + ast.dump(node))


class RulesParity(unittest.TestCase):
    def setUp(self):
        self.py = assignments()
        self.java = JAVA.read_text(encoding='utf-8')

    def test_rules_constants(self):
        for name in ('RULES', 'MAX_LEN'):
            self.assertEqual(int(declaration(self.java, name)), ast.literal_eval(self.py[name]), name)
        self.assertEqual(ast.literal_eval(self.py['RULES']), 1)
        for name in ('RDP_PREFIX', 'USE_TAILSCALE'):
            self.assertEqual(json.loads(declaration(self.java, name)), ast.literal_eval(self.py[name]), name)
        for name in ('CRD_LINKS', 'CREDENTIAL_WORDS'):
            values = tuple(json.loads(s) for s in re.findall(STRING, declaration(self.java, name)))
            self.assertEqual(values, ast.literal_eval(self.py[name]), name)
        net = ipaddress.IPv4Network(ast.literal_eval(self.py['TAILSCALE_NET'].args[0]))
        quad = ipaddress.IPv4Address(ast.literal_eval(self.py['QUAD100'].args[0]))
        for name, value in (('TAILSCALE_NET', int(net.network_address)), ('TAILSCALE_MASK', int(net.netmask)),
                            ('QUAD100', int(quad))):
            self.assertEqual(int(declaration(self.java, name).removesuffix('L'), 0), value, name)

    def test_regex_sources(self):
        for py, java in (('_LABEL', 'LABEL'), ('_IPV4', 'IPV4'), ('_PORT', 'PORT')):
            source = ast.literal_eval(self.py[py].args[0])
            # Python match + terminal \Z is Java matches() (the whole region).
            self.assertTrue(source.endswith(r'\Z'))
            expression = declaration(self.java, java)
            self.assertEqual(expression, 'Pattern.compile(' + json.dumps(source[:-2]) + ')', java)
            self.assertIn(java + '.matcher(', self.java)
        words = ast.literal_eval(self.py['_WORDS'].args[0].left) % '|'.join(
            ast.literal_eval(self.py['CREDENTIAL_WORDS']))
        expr = declaration(self.java, 'WORDS')
        self.assertTrue(expr.startswith('Pattern.compile(') and expr.endswith(')'))
        expr = expr[len('Pattern.compile('):-1]
        joined = '|'.join(ast.literal_eval(self.py['CREDENTIAL_WORDS']))
        expr = expr.replace('String.join("|", CREDENTIAL_WORDS)', json.dumps(joined))
        self.assertEqual(java_text(expr, {}), words)

    def test_all_validator_reason_templates(self):
        constants = {'USE_TAILSCALE': ast.literal_eval(self.py['USE_TAILSCALE'])}
        expected = []
        for function in ast.parse(PYTHON.read_text(encoding='utf-8')).body:
            if isinstance(function, ast.FunctionDef) and function.name in ('validate_link', '_check_rdp'):
                for node in ast.walk(function):
                    if isinstance(node, ast.Return) and isinstance(node.value, ast.Tuple):
                        expected.append(python_reason(node.value.elts[2], constants))
        # App-specific refusals/builders are outside the shared validator contract.
        validate = self.java[self.java.index('public static Result validate('):
                             self.java.index('public static Result checkForApp(')]
        check_rdp = self.java[self.java.index('private static Result checkRdp('):
                              self.java.index('private static Result refused(')]
        actual = []
        expression_pattern = r'((?:' + STRING + r'|[^";])*)'
        for expression in re.findall(r'return refused\(' + expression_pattern + r'\);', validate + check_rdp):
            expression = expression.replace('word.group(1)', 'WORD')
            actual.append(java_text(expression, dict(constants, MAX_LEN='{MAX_LEN}', WORD='{word}')))
        for expression in re.findall(r'return new Result\(true, "(?:rdp|crd)", ' + expression_pattern + r'\);',
                                     validate + check_rdp):
            actual.append(java_text(expression, constants))
        self.assertGreaterEqual(len(expected), 20)
        self.assertEqual(Counter(actual), Counter(expected))

    def test_fixture_generator_deterministic_exact_contract(self):
        generator = load_generator()
        first = generator.render()
        self.assertEqual(first, generator.render())
        rows = re.findall(r'^        (\{.*\})', first, re.M)
        fixtures = json.loads(generator.FIXTURES.read_text(encoding='utf-8'))['cases']
        self.assertEqual(len(rows), 70)
        rd = generator.validator()
        self.assertIn('public static final int RULES = %d;' % rd.RULES, first)
        for row, case in zip(rows, fixtures):
            values = json.loads('[' + row[1:-1] + ']')
            ok, kind, reason = rd.validate_link(case['link'])
            self.assertEqual(values, [case['link'], '1' if ok else '0', kind, reason])
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / 'generated' / 'LinkFixtures.java'
            self.assertEqual(generator.generate(out), out)
            self.assertEqual(out.read_text(encoding='utf-8'), first)



if __name__ == '__main__':
    unittest.main()
