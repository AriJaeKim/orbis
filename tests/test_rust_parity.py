"""Check the frozen Python wire contracts and, when built, the native implementations."""

from datetime import datetime, timezone
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
CONTRACTS = ROOT / 'docs' / 'contracts' / 'v1'
FIXTURES = CONTRACTS / 'fixtures'
DRAFT = 'https://json-schema.org/draft/2020-12/schema'
TYPES = {
    'object': lambda v: isinstance(v, dict),
    'array': lambda v: isinstance(v, list),
    'boolean': lambda v: type(v) is bool,
    'null': lambda v: v is None,
    'string': lambda v: isinstance(v, str),
    'number': lambda v: type(v) in (int, float),
    'integer': lambda v: type(v) is int or (type(v) is float and v.is_integer()),
}


def strict_json(raw):
    def pairs(items):
        result = dict(items)
        if len(result) != len(items):
            raise ValueError('duplicate JSON key')
        return result

    def reject(value):
        raise ValueError(f'non-finite JSON number {value}')

    def finite(value):
        result = float(value)
        return result if math.isfinite(result) else reject(value)

    if isinstance(raw, bytes):
        raw = raw.decode('utf-8')
    return json.loads(raw, object_pairs_hook=pairs, parse_float=finite, parse_constant=reject)


def comparable(value):
    """Preserve JSON types and array order while equating integral floats and integers."""
    if isinstance(value, dict):
        return {key: comparable(item) for key, item in value.items()}
    if isinstance(value, list):
        return [comparable(item) for item in value]
    if type(value) is float and value.is_integer():
        return int(value)
    return value


def json_value(value):
    return json.dumps(comparable(value), sort_keys=True, ensure_ascii=False, allow_nan=False)


def date_time(value):
    if not re.fullmatch(r'\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:\d\d)', value):
        raise ValueError(f'invalid date-time {value!r}')
    return datetime.fromisoformat(value.replace('Z', '+00:00'))


def ref(schema, name):
    prefix = '#/$defs/'
    if not name.startswith(prefix):
        raise ValueError(f'unsupported reference {name!r}')
    return schema['$defs'][name[len(prefix):]]


def check_schema(node, root, *, top=False):
    """Check the Draft 2020-12 vocabulary used here without a runtime dependency."""
    if not isinstance(node, dict):
        raise ValueError('expected a schema object')
    keywords = {'type', 'properties', 'required', 'items', 'additionalProperties', 'anyOf', '$ref',
                'const', 'enum', 'minimum', 'maximum', 'minLength', 'maxProperties', 'format', 'description'}
    if top:
        keywords.update({'$schema', '$defs', 'title'})
    if set(node) - keywords:
        raise ValueError(f'unsupported schema keywords: {set(node) - keywords}')
    if 'type' in node:
        types = node['type'] if isinstance(node['type'], list) else [node['type']]
        if not types or len(set(types)) != len(types) or set(types) - TYPES.keys():
            raise ValueError(f'invalid JSON Schema types: {types}')
    if 'format' in node and node['format'] != 'date-time':
        raise ValueError('unsupported format')
    if '$ref' in node:
        ref(root, node['$ref'])
    if 'required' in node:
        req = node['required']
        if not isinstance(req, list) or len(set(req)) != len(req) or set(req) - node.get('properties', {}).keys():
            raise ValueError(f'invalid required properties: {req}')
    if 'enum' in node:
        values = node['enum']
        if not isinstance(values, list) or not values or len({json_value(v) for v in values}) != len(values):
            raise ValueError('invalid enum')
    for key in ('minimum', 'maximum'):
        if key in node and not TYPES['number'](node[key]):
            raise ValueError(f'invalid {key}')
    for key in ('minLength', 'maxProperties'):
        if key in node and (type(node[key]) is not int or node[key] < 0):
            raise ValueError(f'invalid {key}')
    if 'anyOf' in node and (not isinstance(node['anyOf'], list) or not node['anyOf']):
        raise ValueError('anyOf requires at least one schema')
    for key in ('description', 'title'):
        if key in node and not isinstance(node[key], str):
            raise ValueError(f'invalid {key}')
    for child in (*node.get('properties', {}).values(), *node.get('$defs', {}).values(), *node.get('anyOf', ())):
        check_schema(child, root)
    for key in ('items', 'additionalProperties'):
        if key in node:
            check_schema(node[key], root)


def validate(value, schema, node=None, where='$'):
    """Assert the local schema subset on an instance, reporting the offending field."""
    node = schema if node is None else node

    def require(condition, message):
        if not condition:
            raise ValueError(f'{where}: {message}')

    if '$ref' in node:
        validate(value, schema, ref(schema, node['$ref']), where)
    if 'anyOf' in node:
        errors = []
        for alternative in node['anyOf']:
            try:
                validate(value, schema, alternative, where)
            except ValueError as exc:
                errors.append(str(exc))
        require(len(errors) < len(node['anyOf']), 'no matching schema: ' + ' / '.join(errors))
    if 'type' in node:
        types = node['type'] if isinstance(node['type'], list) else [node['type']]
        require(any(TYPES[kind](value) for kind in types), f'expected {types}, got {value!r}')
    if 'const' in node:
        require(json_value(value) == json_value(node['const']), f"expected {node['const']!r}")
    if 'enum' in node:
        require(any(json_value(value) == json_value(option) for option in node['enum']),
                f"expected one of {node['enum']!r}")
    if isinstance(value, dict):
        props = node.get('properties', {})
        require(set(node.get('required', ())) <= value.keys(), 'missing required properties')
        require(len(value) <= node.get('maxProperties', len(value)), 'too many properties')
        for key, child in value.items():
            rule = props.get(key, node.get('additionalProperties'))
            if rule is not None:
                validate(child, schema, rule, f'{where}.{key}')
    if isinstance(value, list) and 'items' in node:
        for index, child in enumerate(value):
            validate(child, schema, node['items'], f'{where}[{index}]')
    if isinstance(value, str):
        require(len(value) >= node.get('minLength', 0), 'string too short')
        if node.get('format') == 'date-time':
            date_time(value)
    if TYPES['number'](value):
        require(node.get('minimum', value) <= value <= node.get('maximum', value), 'number outside bounds')


def read_json(path):
    return strict_json(path.read_bytes())


def load_cases():
    cases = {}
    for path in sorted(FIXTURES.glob('*.json')):
        if path.name != 'inputs.json':
            for name, case in read_json(path).items():
                if name in cases:
                    raise ValueError(f'duplicate fixture {name}')
                cases[name] = case
    return cases


OPERATIONS = {
    'status': ('fleet-watch', 'cli_status', None),
    'meter': (None, 'status', 'meter'),
    'team-gate': (None, 'team_gate', None),
    'pace-status': (None, 'team_gate', 'paceStatus'),
    'usage-hook': ('fw-hook-shim', 'hook_decision', 'context'),
    'usage-statusline': ('fw-hook-shim', None, None),
    'dispatch-gate-hook': ('fw-hook-shim', 'hook_decision', 'dispatchDeny'),
}
FILE_SCHEMAS = {
    'config.json': ('config', None),
    'daemon/status.json': ('status', None),
    'daemon/claude_meter.json': ('status', 'savedMeterRecord'),
    'daemon/balance_input.json': (None, None),
}
ARTIFACTS = {
    'usage-statusline': 'daemon/claude_meter.json',
    'usage-hook': 'daemon/hook_seen.json',
}


def schema_for(name, fragment=None):
    schema = read_json(CONTRACTS / f'{name}.schema.json')
    return schema, schema['$defs'][fragment] if fragment else schema


def entry_value(entry, inputs):
    if set(entry) == {'fixture'}:
        return inputs['documents'][entry['fixture']]
    if set(entry) in ({'json'}, {'raw'}):
        return next(iter(entry.values()))
    raise ValueError(f'invalid fixture entry: {entry}')


def entry_bytes(entry, inputs):
    value = entry_value(entry, inputs)
    if 'raw' in entry:
        return value.encode('utf-8')
    return json.dumps(value, allow_nan=False).encode('utf-8')


def materialize(root, case, inputs):
    (root / 'daemon').mkdir(parents=True)
    for name, entry in case.get('files', {}).items():
        schema, fragment = FILE_SCHEMAS[name]  # also confines fixture paths
        if schema and 'raw' not in entry:
            validate(entry_value(entry, inputs), *schema_for(schema, fragment))
        (root / name).write_bytes(entry_bytes(entry, inputs))


def invoke(args, root, stdin):
    env = {key: os.environ[key] for key in ('SYSTEMROOT', 'WINDIR', 'SYSTEMDRIVE') if key in os.environ}
    env.update(dict.fromkeys((
        'HOME', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA', 'TEMP', 'TMP', 'TMPDIR', 'CLAUDE_CONFIG_DIR', 'CODEX_HOME',
    ), str(root)))
    if len(args) > 1 and args[0] != sys.executable:
        env['FLEET_WATCH_TEST_NOW'] = os.environ.get('_FLEET_WATCH_TEST_NOW', '')
    result = subprocess.run(args, cwd=root, env=env, input=stdin, capture_output=True, timeout=15)
    if result.returncode or result.stderr:
        raise AssertionError(f'{args[0]}: exit {result.returncode}, stderr {result.stderr!r}, stdout {result.stdout!r}')
    return result.stdout


def normalize(value, operation, root):
    if operation == 'dispatch-gate-hook':
        hook = value['hookSpecificOutput']
        reason = hook['permissionDecisionReason']
        for path in (str(root / 'config.json'), (root / 'config.json').as_posix()):
            reason = reason.replace(path, '<skill-dir>/config.json')
        value = dict(value, hookSpecificOutput=dict(hook, permissionDecisionReason=reason))
    return value


def run_case(case, root, inputs, binary=None):
    materialize(root, case, inputs)
    operation = case['operation']
    _, schema, fragment = OPERATIONS[operation]
    if operation == 'status':
        command = [binary, 'status', '--json', '--skill-dir', str(root), '--now', inputs['now']]
    else:
        module = {'usage-hook': 'usage_hook', 'usage-statusline': 'usage_statusline',
                  'dispatch-gate-hook': 'dispatch_gate_hook'}[operation]
        command = [binary, '--module', module, '--skill-dir', str(root)]
    stdin = entry_bytes(case['stdin'], inputs) if 'stdin' in case else b''
    output = []
    for _ in case['stdout']:
        raw = invoke(command, root, stdin)
        if schema and raw:
            value = strict_json(raw)
            validate(value, *schema_for(schema, fragment))
            output.append(normalize(value, operation, root))
        else:
            output.append(raw)

    artifact = None
    if operation in ARTIFACTS:
        path = root / ARTIFACTS[operation]
        if path.is_file():
            artifact = read_json(path)
            if operation == 'usage-statusline':
                fragment = 'statuslineMeter' if artifact.get('source') == 'statusline' else 'savedMeterRecord'
                validate(artifact, *schema_for('status', fragment))
    return output, artifact


def golden_view(value, case):
    if isinstance(value, bytes):
        return value.decode('utf-8')
    if case['operation'] == 'pace-status':
        # Goldens use provider display labels. Differential comparisons keep the whole legacy line.
        return {**value, 'lines': [line.split(' ', 1)[1] for line in value['lines']]}
    if case['operation'] != 'team-gate':
        return value
    selected = {'errors': value['errors']}
    if 'pool' in case:
        selected.update(pool=value['pools'][case['pool']], meter=value['meters']['openai/weekly'])
    else:
        for label, metered in (('metered', True), ('unmetered', False)):
            rows = {(p['state'], p['reason']) for p in value['pools'].values() if bool(p['meters']) == metered}
            selected[label] = [list(row) for row in sorted(rows)]
    return selected


class TestSchemaDocuments(unittest.TestCase):
    def test_schemas(self):
        self.assertEqual({path.name for path in CONTRACTS.glob('*.schema.json')},
                         {'status.schema.json', 'config.schema.json', 'team_gate.schema.json',
                          'hook_decision.schema.json', 'cli_status.schema.json'})
        for path in sorted(CONTRACTS.glob('*.schema.json')):
            with self.subTest(schema=path.name):
                schema = read_json(path)
                self.assertEqual(schema['$schema'], DRAFT)
                check_schema(schema, schema, top=True)

    def test_invalid_values(self):
        status, meter = schema_for('cli_status', 'meter')
        row = dict(name='Meter', source='sample', five_hour=None, week=0, resets_at=None, as_of=None,
                   live=True, note='')
        validate(row, status, meter)
        for change in ({'week': True}, {'week': 101}, {'five_hour': '0'}, {'resets_at': '2026-11-20T06:25:00'}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                validate(dict(row, **change), status, meter)
        for raw in (b'{"a":1,"a":2}', b'NaN', b'Infinity', b'1e999'):
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                strict_json(raw)

    def test_fixture_inventory(self):
        inputs = read_json(FIXTURES / 'inputs.json')
        date_time(inputs['now'])
        cases = load_cases()
        self.assertEqual({case['operation'] for case in cases.values()}, OPERATIONS.keys())
        used = {entry['fixture'] for case in cases.values() for entry in case.get('files', {}).values()
                if 'fixture' in entry}
        self.assertEqual(used, inputs['documents'].keys())
        for name, case in cases.items():
            with self.subTest(case=name):
                self.assertTrue(case['stdout'], 'fixture has no expected calls')
                self.assertLessEqual(case.keys(), {'operation', 'files', 'stdin', 'pool', 'stdout', 'artifact'})
                self.assertLessEqual(case.get('files', {}).keys(), FILE_SCHEMAS.keys())
                _, schema, fragment = OPERATIONS[case['operation']]
                for value in case['stdout']:
                    if case['operation'] == 'team-gate' and 'pool' in case:
                        validate(value['pool'], *schema_for('team_gate', 'pool'))
                        validate(value['meter'], *schema_for('team_gate', 'meter'))
                    elif schema and case['operation'] != 'team-gate' and value != '':
                        validate(value, *schema_for(schema, fragment))
                    elif value == '' or schema is None:
                        self.assertIsInstance(value, str)


def rust_binary(operation):
    executable = OPERATIONS[operation][0]
    if executable is None:
        return None
    override = os.environ.get('FLEET_WATCH_RUST_BIN_DIR')
    directory = Path(override) if override else ROOT / 'rust' / 'target' / 'debug'
    name = executable + ('.exe' if os.name == 'nt' else '')
    path = directory / name
    if override and not path.is_file():
        raise AssertionError(f'FLEET_WATCH_RUST_BIN_DIR is set but required binary is missing: {path}')
    return path.resolve() if path.is_file() else None


NATIVE_CASES = {name: case for name, case in load_cases().items()
                if OPERATIONS[case['operation']][0] is not None}


def check_native(name, root):
    case = NATIVE_CASES[name]
    inputs = read_json(FIXTURES / 'inputs.json')
    os.environ['_FLEET_WATCH_TEST_NOW'] = inputs['now']
    try:
        binary = rust_binary(case['operation'])
        assert binary is not None, f"build {OPERATIONS[case['operation']][0]} to run native comparisons"
        rust_output, rust_artifact = run_case(case, root / 'rust', inputs, binary=binary)
        assert json_value([golden_view(value, case) for value in rust_output]) == json_value(case['stdout'])
        assert json_value(rust_artifact) == json_value(case.get('artifact'))
    finally:
        os.environ.pop('_FLEET_WATCH_TEST_NOW', None)


class TestNativeRustParity(unittest.TestCase):
    pass

def native_test(name):
    def test(self):
        binary = rust_binary(NATIVE_CASES[name]['operation'])
        if binary is None:
            self.skipTest(f"build {OPERATIONS[NATIVE_CASES[name]['operation']][0]} to run native comparisons")
        with tempfile.TemporaryDirectory(prefix='fw-native-parity-') as temp:
            check_native(name, Path(temp))
    return test

for native_name in NATIVE_CASES:
    setattr(TestNativeRustParity, f'test_{native_name.replace("-", "_")}', native_test(native_name))
