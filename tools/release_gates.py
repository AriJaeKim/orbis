"""Release gates: the legacy /api/* sunset registry and the wiring debt burn-down.

`check_release` runs before a release is signed. It refuses a version at or past the
sunset_version of any legacy route still listed in docs/api_sunset.json, any /api/* route
in the daemon source that the registry does not list, and any release whose remaining
wiring debt (docs/feature_wiring_debt.json) did not shrink since the previous release tag.
"""
import json
import os
from pathlib import Path
import re
import subprocess

from .release_profiles import UU, Stop

SUNSET_REGISTRY = 'docs/api_sunset.json'
DEBT_LEDGER = 'docs/feature_wiring_debt.json'
DAEMON_SOURCE = 'rust/crates/fw-daemon/src'
LEGACY_PREFIX = '/api/'
CANONICAL_PREFIX = '/v1/'
RELEASE_TAG_PREFIX = 'v'
# String literals in daemon source that start with /api but are not daemon routes:
# the namespace test in the web UI fallback and the Ollama model list endpoint.
NON_ROUTE_LITERALS = frozenset(('/api', '/api/', '/api/tags'))

_RELEASE_VERSION = re.compile(r'\d+\.\d+\.\d+\Z')
_ISO_DATE = re.compile(r'\d{4}-(0[1-9]|1[0-2])-(0[1-9]|[12]\d|3[01])\Z')
_TEST_MODULE = re.compile(r'#\[cfg\(test\)\]\s*(?:pub(?:\([a-z]+\))? )?mod \w+\s*\{')


def _route_literal(namespace):
    return re.compile(r'"(/%s(?:/[^"\\\s?{}]*)?)"' % namespace)


def _without_test_modules(text):
    """Drop inline `#[cfg(test)] mod name { ... }` blocks. An unclosed block runs to the end."""
    while True:
        found = _TEST_MODULE.search(text)
        if not found:
            return text
        depth, end = 1, found.end()
        while end < len(text) and depth:
            depth += (text[end] == '{') - (text[end] == '}')
            end += 1
        text = text[:found.start()] + text[end:]


def route_literals(source_dir, namespace='api'):
    """Every `"/<namespace>/..."` string literal in non-test daemon source, sorted."""
    literal = _route_literal(namespace)
    root = Path(source_dir)
    found = set()
    for path in sorted(root.rglob('*.rs')):
        if 'test' in path.stem.split('_') or 'tests' in path.stem.split('_') \
                or 'tests' in path.relative_to(root).parts:
            continue
        for line in _without_test_modules(path.read_text(encoding='utf-8')).splitlines():
            if not line.lstrip().startswith('//'):
                found.update(literal.findall(line))
    return sorted(found)


def legacy_routes(source_dir):
    """The legacy /api/* routes the daemon source serves."""
    return [p for p in route_literals(source_dir) if p not in NON_ROUTE_LITERALS]


def registry_errors(registry):
    """Every reason the sunset registry is not well formed. Empty when it is valid."""
    routes = registry.get('routes') if isinstance(registry, dict) else None
    if not isinstance(routes, list):
        return ['%s: "routes" must be a list' % SUNSET_REGISTRY]
    errors, seen = [], set()
    for index, entry in enumerate(routes):
        if not isinstance(entry, dict):
            errors.append('routes[%d]: not an object' % index)
            continue
        path = entry.get('path')
        name = path if isinstance(path, str) else 'routes[%d]' % index
        if not isinstance(path, str) or not path.startswith(LEGACY_PREFIX):
            errors.append('%s: path must start with %s' % (name, LEGACY_PREFIX))
        elif path in seen:
            errors.append('%s: listed twice' % name)
        seen.add(path)
        alias = entry.get('alias_of')
        if not isinstance(alias, str) or not alias.startswith(CANONICAL_PREFIX):
            errors.append('%s: alias_of must name a canonical %s route' % (name, CANONICAL_PREFIX))
        version = entry.get('sunset_version')
        if not isinstance(version, str) or not _RELEASE_VERSION.match(version):
            errors.append('%s: sunset_version must be a release version X.Y.Z' % name)
        day = entry.get('sunset_date')
        if not isinstance(day, str) or not _ISO_DATE.match(day):
            errors.append('%s: sunset_date must be an ISO date YYYY-MM-DD' % name)
        if not isinstance(entry.get('successor_live', True), bool):
            errors.append('%s: successor_live must be true or false' % name)
    return errors


def _read_json(path, what):
    try:
        with open(path, encoding='utf-8') as stream:
            return json.load(stream)
    except (OSError, ValueError) as e:
        raise Stop('cannot read %s %s: %s' % (what, path, e))


def _release_core(version):
    """Major, minor and patch. A pre-release of the sunset version is past the sunset too."""
    return UU.version_key(version)[0]


def check_sunset(registry, version, served=None):
    """Refuse `version` while a legacy route at or past its sunset_version is still listed."""
    errors = registry_errors(registry)
    if errors:
        raise Stop('invalid %s:\n  %s' % (SUNSET_REGISTRY, '\n  '.join(errors)))
    routes = registry['routes']
    if served is not None:
        unlisted = sorted(set(served) - {entry['path'] for entry in routes})
        if unlisted:
            raise Stop('/api/* is frozen; the daemon serves routes missing from %s: %s'
                       % (SUNSET_REGISTRY, ', '.join(unlisted)))
    core = _release_core(version)
    due = sorted(entry['path'] for entry in routes if _release_core(entry['sunset_version']) <= core)
    if due:
        raise Stop('release %s is at or past the sunset of %d legacy route(s); remove them from the '
                   'daemon and from %s first: %s' % (version, len(due), SUNSET_REGISTRY, ', '.join(due)))
    return len(routes)


def debt_total(ledger):
    """How many surfaces the ledger still lists as not wired end to end."""
    if not isinstance(ledger, dict):
        raise Stop('%s must be an object' % DEBT_LEDGER)
    total = 0
    for surface, groups in ledger.items():
        if not isinstance(groups, dict):
            raise Stop('%s: %s must be an object' % (DEBT_LEDGER, surface))
        for status, names in groups.items():
            if not isinstance(names, list) or not all(isinstance(n, str) for n in names):
                raise Stop('%s: %s / %s must be a list of names' % (DEBT_LEDGER, surface, status))
            total += len(names)
    return total


def check_debt(current, previous, allow_unchanged_reason=None):
    """Refuse new wiring debt, and unreduced debt unless a reason is given. Returns (before, after)."""
    after, before = debt_total(current), debt_total(previous)
    for surface, groups in current.items():
        for status, names in groups.items():
            added = sorted(set(names) - set(previous.get(surface, {}).get(status, [])))
            if added:
                raise Stop('wiring debt grew since the previous release. Remove additions to %s: '
                           '%s / %s / %s' % (DEBT_LEDGER, surface, status, added))
    if after and after >= before:
        reason = (allow_unchanged_reason or '').strip()
        if not reason:
            raise Stop('remaining wiring debt did not shrink since the previous release (%d entries). '
                       'Wire or remove at least one entry, or pass --allow-unchanged-debt-reason TEXT'
                       % after)
        print('debt   unchanged at %d entries, accepted: %s' % (after, reason))
    return before, after


def _git(repo, *args):
    try:
        done = subprocess.run(['git', *args], cwd=repo, capture_output=True, encoding='utf-8')
    except OSError as e:
        raise Stop('cannot run git for the wiring debt baseline (%s); pass --debt-baseline FILE' % e)
    if done.returncode:
        raise Stop('git %s failed (%s); pass --debt-baseline FILE'
                   % (' '.join(args), done.stderr.strip() or done.returncode))
    return done.stdout


def previous_release_tag(tags, version):
    """The newest vX.Y.Z tag older than `version`, or None."""
    target = UU.version_key(version)
    older = []
    for tag in tags:
        name = tag[len(RELEASE_TAG_PREFIX):]
        if tag.startswith(RELEASE_TAG_PREFIX) and _RELEASE_VERSION.match(name) \
                and UU.version_key(name) < target:
            older.append((UU.version_key(name), tag))
    return max(older)[1] if older else None


def load_debt_baseline(pkg, version, explicit=None):
    """The ledger of the previous release and where it came from. None when that release had none."""
    if explicit:
        return _read_json(explicit, 'wiring debt baseline'), explicit
    tag = previous_release_tag(_git(pkg, 'tag', '--list', RELEASE_TAG_PREFIX + '*').split(), version)
    if tag is None:
        raise Stop('no release tag older than %s holds a wiring debt baseline; pass --debt-baseline FILE'
                   % version)
    if not _git(pkg, 'ls-tree', tag, '--', DEBT_LEDGER).strip():
        return None, tag
    try:
        return json.loads(_git(pkg, 'show', '%s:%s' % (tag, DEBT_LEDGER))), tag
    except ValueError as e:
        raise Stop('%s at %s is not valid JSON: %s' % (DEBT_LEDGER, tag, e))


def check_release(pkg, version, debt_baseline=None, allow_unchanged_debt_reason=None):
    """Run both gates for a release of `version` built from the checkout at `pkg`."""
    registry = _read_json(os.path.join(pkg, *SUNSET_REGISTRY.split('/')), 'sunset registry')
    source = os.path.join(pkg, *DAEMON_SOURCE.split('/'))
    served = legacy_routes(source) if os.path.isdir(source) else None
    print('sunset %d legacy /api routes, none due at %s' % (check_sunset(registry, version, served), version))
    current = _read_json(os.path.join(pkg, *DEBT_LEDGER.split('/')), 'wiring debt ledger')
    if not debt_total(current):
        print('debt   no wiring debt left')
        return
    previous, origin = load_debt_baseline(pkg, version, debt_baseline)
    if previous is None:
        print('debt   %d entries; %s predates the ledger, so this release sets the baseline'
              % (debt_total(current), origin))
        return
    before, after = check_debt(current, previous, allow_unchanged_debt_reason)
    print('debt   %d -> %d entries since %s' % (before, after, origin))
