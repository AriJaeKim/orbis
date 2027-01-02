"""Release gates: the legacy /api/* sunset registry and the wiring debt burn-down.

`check_release` runs before a release is signed. It refuses:
- a checkout that is not exactly the commit the artifacts were built from,
- a version at or past the sunset_version of any legacy route still in docs/api_sunset.json,
- any /api/* route, or sub-action under a prefix-dispatched /api/ route, that the daemon
  source serves and the registry does not list,
- a registry that grew since its base (the merge base with the default branch, else the
  previous release tag, else the pinned initial registry), so a new route cannot be added
  together with a matching registry entry,
- a release whose remaining wiring debt (docs/feature_wiring_debt.json) did not shrink since
  the previous release tag.
"""
import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess

from .release_profiles import UU, Stop

SUNSET_REGISTRY = 'docs/api_sunset.json'
DEBT_LEDGER = 'docs/feature_wiring_debt.json'
DAEMON_SOURCE = 'rust/crates/fw-daemon/src'
# Everything the gates read from the checkout. It must match the artifact commit.
GATE_INPUTS = (SUNSET_REGISTRY, DEBT_LEDGER, DAEMON_SOURCE)
LEGACY_PREFIX = '/api/'
CANONICAL_PREFIX = '/v1/'
RELEASE_TAG_PREFIX = 'v'
# The first of these refs that exists names the default branch for the freeze base.
DEFAULT_BRANCH_REFS = ('origin/main', 'main', 'origin/master', 'master')
# `registry_digest` of the registry as first checked in. It is the freeze base only while
# no base commit holds a registry. Do not change it to admit a new route.
INITIAL_SHA256 = '3cf20208b601e73662fd0564440b9e0e88f28fa202719c6aaf07b1ef2df5ed32'
# String literals in daemon source that start with /api but are not daemon routes:
# the namespace test in the web UI fallback, the Ollama model list endpoint and the T3
# server's WebSocket ticket endpoints, which `t3_chat/ws/client.rs` calls.
NON_ROUTE_LITERALS = frozenset((
    '/api', '/api/', '/api/tags',
    '/api/auth/websocket-ticket', '/api/auth/websocket-ticket/rpc'))
# How a sub-action is written when one path segment (an id) precedes its suffix.
ID_SEGMENT = '{id}'

_SEMVER_CORE = r'(?:0|[1-9][0-9]{0,8})\.(?:0|[1-9][0-9]{0,8})\.(?:0|[1-9][0-9]{0,8})'
_RELEASE_VERSION = re.compile(_SEMVER_CORE + r'\Z')
_ISO_DATE = re.compile(r'[0-9]{4}-[0-9]{2}-[0-9]{2}\Z')
_COMMIT = re.compile(r'[0-9a-f]{40}\Z')
_TEST_MODULE = re.compile(r'#\[cfg\(test\)\]\s*(?:pub(?:\([a-z]+\))? )?mod \w+\s*\{')
_PREFIX_DISPATCH = re.compile(r'strip_prefix\(\s*"(/api/[^"\\\s]*/)"\s*\)')
_SUB_ACTION = re.compile(r'(?:==\s*|(?:strip_suffix|ends_with)\(\s*)"([^"\\\s]+)"')


def _route_literal(namespace):
    return re.compile(r'"(/%s(?:/[^"\\\s?{}]*)?)"' % namespace)


def _block_end(text, start):
    """The index after the `}` closing a block whose body starts at `start`. Unclosed: the end."""
    depth, end = 1, start
    while end < len(text) and depth:
        depth += (text[end] == '{') - (text[end] == '}')
        end += 1
    return end


def _without_test_modules(text):
    """Drop inline `#[cfg(test)] mod name { ... }` blocks. An unclosed block runs to the end."""
    while True:
        found = _TEST_MODULE.search(text)
        if not found:
            return text
        text = text[:found.start()] + text[_block_end(text, found.end()):]


def _source_texts(source_dir):
    """The non-test, non-comment text of every daemon source file, in path order."""
    root = Path(source_dir)
    for path in sorted(root.rglob('*.rs')):
        if 'test' in path.stem.split('_') or 'tests' in path.stem.split('_') \
                or 'tests' in path.relative_to(root).parts:
            continue
        lines = _without_test_modules(path.read_text(encoding='utf-8')).splitlines()
        yield '\n'.join(line for line in lines if not line.lstrip().startswith('//'))


def route_literals(source_dir, namespace='api'):
    """Every `"/<namespace>/..."` string literal in non-test daemon source, sorted."""
    literal = _route_literal(namespace)
    found = set()
    for text in _source_texts(source_dir):
        found.update(literal.findall(text))
    return sorted(found)


def legacy_routes(source_dir):
    """The legacy /api/* routes the daemon source serves."""
    return [p for p in route_literals(source_dir) if p not in NON_ROUTE_LITERALS]


def prefix_sub_actions(source_dir):
    """The sub-actions each inline `strip_prefix("/api/.../")` dispatch block names, by prefix.

    A block compares the rest of the path with `== "name"` or `strip_suffix("/name")`. The
    second form is reported as `{id}/name`. A prefix whose block names none is still listed.
    """
    found = {}
    for text in _source_texts(source_dir):
        for match in _PREFIX_DISPATCH.finditer(text):
            actions = found.setdefault(match.group(1), set())
            opened, ended = text.find('{', match.end()), text.find(';', match.end())
            if opened < 0 or 0 <= ended < opened:
                continue
            for name in _SUB_ACTION.findall(text[opened:_block_end(text, opened + 1)]):
                actions.add(ID_SEGMENT + name if name.startswith('/') else name)
    return {prefix: sorted(actions) for prefix, actions in found.items()}


def _is_release_version(value):
    return isinstance(value, str) and bool(_RELEASE_VERSION.match(value))


def _is_calendar_date(value):
    if not isinstance(value, str) or not _ISO_DATE.match(value):
        return False
    try:
        datetime.date.fromisoformat(value)
    except ValueError:
        return False
    return True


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
        else:
            seen.add(path)
        alias = entry.get('alias_of')
        if not isinstance(alias, str) or not alias.startswith(CANONICAL_PREFIX):
            errors.append('%s: alias_of must name a canonical %s route' % (name, CANONICAL_PREFIX))
        if not _is_release_version(entry.get('sunset_version')):
            errors.append('%s: sunset_version must be a release version X.Y.Z without leading zeros'
                          % name)
        if not _is_calendar_date(entry.get('sunset_date')):
            errors.append('%s: sunset_date must be a calendar date YYYY-MM-DD' % name)
        if not isinstance(entry.get('successor_live', True), bool):
            errors.append('%s: successor_live must be true or false' % name)
        subs = entry.get('sub_actions', [])
        if not isinstance(subs, list) or not all(isinstance(s, str) and s for s in subs) \
                or len(set(subs)) != len(subs):
            errors.append('%s: sub_actions must be a list of distinct names' % name)
    return errors


def _valid_registry(registry, what=SUNSET_REGISTRY):
    errors = registry_errors(registry)
    if errors:
        raise Stop('invalid %s:\n  %s' % (what, '\n  '.join(errors)))
    return registry['routes']


def frozen_surface(registry):
    """Every legacy path and sub-action a valid registry lists."""
    surface = set()
    for entry in registry['routes']:
        surface.add(entry['path'])
        surface.update(entry['path'] + sub for sub in entry.get('sub_actions', []))
    return surface


def registry_digest(registry):
    """SHA-256 over the sorted frozen surface of a valid registry."""
    return hashlib.sha256('\n'.join(sorted(frozen_surface(registry))).encode('utf-8')).hexdigest()


def _read_json(path, what):
    try:
        with open(path, encoding='utf-8') as stream:
            return json.load(stream)
    except (OSError, ValueError) as e:
        raise Stop('cannot read %s %s: %s' % (what, path, e))


def _release_core(version):
    """Major, minor and patch. A pre-release of the sunset version is past the sunset too."""
    try:
        return UU.version_key(version)[0]
    except ValueError as e:
        raise Stop(str(e))


def check_sunset(registry, version, served=None, sub_actions=None):
    """Refuse `version` while a legacy route at or past its sunset_version is still listed.

    `served` and `sub_actions` are what the daemon source serves (`legacy_routes`,
    `prefix_sub_actions`). Anything there that the registry does not list is refused.
    """
    routes = _valid_registry(registry)
    listed = {entry['path']: entry for entry in routes}
    if served is not None:
        unlisted = sorted(set(served) - set(listed))
        if unlisted:
            raise Stop('/api/* is frozen; the daemon serves routes missing from %s: %s'
                       % (SUNSET_REGISTRY, ', '.join(unlisted)))
    if sub_actions is not None:
        for path, entry in sorted(listed.items()):
            pinned = entry.get('sub_actions')
            if pinned and path not in sub_actions:
                raise Stop('%s lists sub_actions for %s, but its strip_prefix dispatch was not found '
                           'in the daemon source; update the gate with the dispatch' % (SUNSET_REGISTRY, path))
            extra = sorted(set(sub_actions.get(path, ())) - set(pinned or ()))
            if extra:
                raise Stop('/api/* is frozen; the daemon serves sub-actions under %s missing from %s: '
                           '%s. Serve them under %s only'
                           % (path, SUNSET_REGISTRY, ', '.join(extra), CANONICAL_PREFIX))
    core = _release_core(version)
    due = sorted(entry['path'] for entry in routes if _release_core(entry['sunset_version']) <= core)
    if due:
        raise Stop('release %s is at or past the sunset of %d legacy route(s); remove them from the '
                   'daemon and from %s first: %s' % (version, len(due), SUNSET_REGISTRY, ', '.join(due)))
    return len(routes)


def check_freeze(registry, base=None, origin=None):
    """Refuse a registry that lists anything its base does not: the registry only shrinks.

    `base` is the registry of the base commit `origin`. Without one, a registry that still
    lists routes has to be the pinned initial registry.
    """
    _valid_registry(registry)
    surface = frozen_surface(registry)
    if base is None:
        if surface and registry_digest(registry) != INITIAL_SHA256:
            raise Stop('/api/* is frozen; %s differs from the initial registry and %s holds no '
                       'registry to compare it with. Fetch the default branch or the previous '
                       'release tag so a shrunk registry can be checked against its base'
                       % (SUNSET_REGISTRY, origin or 'this checkout'))
        return
    _valid_registry(base, '%s at %s' % (SUNSET_REGISTRY, origin))
    added = sorted(surface - frozen_surface(base))
    if added:
        raise Stop('/api/* is frozen; %s lists entries that %s does not. Add the route under %s '
                   'instead: %s' % (SUNSET_REGISTRY, origin, CANONICAL_PREFIX, ', '.join(added)))


def debt_total(ledger):
    """How many surfaces the ledger still lists as not wired end to end."""
    if not isinstance(ledger, dict):
        raise Stop('%s must be an object' % DEBT_LEDGER)
    total = 0
    for surface, groups in ledger.items():
        if not isinstance(groups, dict):
            raise Stop('%s: %s must be an object' % (DEBT_LEDGER, surface))
        seen_in_surface = set()
        for status, names in groups.items():
            if not isinstance(names, list) or not all(isinstance(n, str) for n in names):
                raise Stop('%s: %s / %s must be a list of names' % (DEBT_LEDGER, surface, status))
            repeated = sorted({n for n in names if names.count(n) > 1})
            if repeated:
                raise Stop('%s: %s / %s lists entries twice: %s'
                           % (DEBT_LEDGER, surface, status, ', '.join(repeated)))
            cross_dup = sorted(seen_in_surface.intersection(names))
            if cross_dup:
                raise Stop('%s: %s lists entries under multiple statuses: %s'
                           % (DEBT_LEDGER, surface, ', '.join(cross_dup)))
            seen_in_surface.update(names)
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


GIT_TIMEOUT_S = 30


def _try_git(repo, *args):
    """Stripped output of a git command, or None when git cannot run or the command fails."""
    try:
        done = subprocess.run(['git', *args], cwd=repo, capture_output=True,
                              encoding='utf-8', errors='replace', timeout=GIT_TIMEOUT_S)
    except (OSError, subprocess.TimeoutExpired):
        return None
    return None if done.returncode else done.stdout.strip()


def _git(repo, *args, hint=''):
    try:
        done = subprocess.run(['git', *args], cwd=repo, capture_output=True,
                              encoding='utf-8', errors='replace', timeout=GIT_TIMEOUT_S)
    except subprocess.TimeoutExpired:
        raise Stop('git %s timed out%s' % (' '.join(args), hint))
    except OSError as e:
        raise Stop('cannot run git (%s)%s' % (e, hint))
    if done.returncode:
        raise Stop('git %s failed (%s)%s' % (' '.join(args), done.stderr.strip() or done.returncode, hint))
    return done.stdout


def previous_release_tag(tags, version):
    """The newest vX.Y.Z tag older than `version`, or None. Tags that are not releases are skipped."""
    try:
        target = UU.version_key(version)
    except ValueError as e:
        raise Stop(str(e))
    older = []
    for tag in tags:
        name = tag[len(RELEASE_TAG_PREFIX):]
        if tag.startswith(RELEASE_TAG_PREFIX) and _is_release_version(name) \
                and UU.version_key(name) < target:
            older.append((UU.version_key(name), tag))
    return max(older)[1] if older else None


def check_checkout(pkg, commit):
    """Refuse a checkout that is not `commit` or whose gate inputs differ from it.

    The gates read the registry, the ledger and the daemon source from the working tree, so
    a stale or edited tree must not approve binaries built from another commit.
    """
    if not isinstance(commit, str) or not _COMMIT.match(commit):
        raise Stop('--commit must be a 40-character lowercase git commit SHA')
    hint = '; the release gates need the git checkout of the artifact commit'
    head = _git(pkg, 'rev-parse', '--verify', 'HEAD^{commit}', hint=hint).strip()
    if head != commit:
        raise Stop('the checkout at %s is at commit %s, not the artifact commit %s; check out the '
                   'artifact commit so the release gates read its sources' % (pkg, head, commit))
    changed = _git(pkg, 'status', '--porcelain', '--untracked-files=all', '--ignored',
                   '--', *GATE_INPUTS, hint=hint).strip()
    if changed:
        raise Stop('the release gate inputs differ from the artifact commit %s:\n%s'
                   % (commit, changed))


def freeze_base_ref(pkg, version):
    """The commit or tag whose registry the checkout may only shrink, or None.

    The merge base with the default branch, unless the checkout is that commit (a release
    is cut from the default branch). Then the newest release tag older than `version`.
    """
    head = _try_git(pkg, 'rev-parse', '--verify', '-q', 'HEAD^{commit}')
    if not head:
        return None
    for ref in DEFAULT_BRANCH_REFS:
        if _try_git(pkg, 'rev-parse', '--verify', '-q', ref + '^{commit}'):
            base = _try_git(pkg, 'merge-base', 'HEAD', ref)
            if base and base != head:
                return base
            break
    tags = _try_git(pkg, 'tag', '--list', RELEASE_TAG_PREFIX + '*')
    return previous_release_tag(tags.split(), version) if tags else None


def _fallback_branch_freeze_base(pkg, head):
    """When the default branch predates the registry, check the PR/integration base (e.g. dev)."""
    candidates = []
    gh_base = (os.environ.get('GITHUB_BASE_REF') or '').strip()
    if gh_base:
        candidates.extend(('origin/' + gh_base, gh_base))
    candidates.extend(('origin/dev', 'dev'))
    seen = set()
    for branch_ref in candidates:
        if branch_ref in seen:
            continue
        seen.add(branch_ref)
        if not _try_git(pkg, 'rev-parse', '--verify', '-q', branch_ref + '^{commit}'):
            continue
        base = _try_git(pkg, 'merge-base', 'HEAD', branch_ref)
        if not base or base == head:
            continue
        if _try_git(pkg, 'ls-tree', base, '--', SUNSET_REGISTRY):
            try:
                return json.loads(_git(pkg, 'show', '%s:%s' % (base, SUNSET_REGISTRY))), base
            except ValueError as e:
                raise Stop('%s at %s is not valid JSON: %s' % (SUNSET_REGISTRY, base, e))
    return None


def load_freeze_base(pkg, version):
    """The registry at the freeze base and the base ref. No registry: None."""
    ref = freeze_base_ref(pkg, version)
    if ref is None:
        return None, None
    if not _try_git(pkg, 'ls-tree', ref, '--', SUNSET_REGISTRY):
        head = _try_git(pkg, 'rev-parse', '--verify', '-q', 'HEAD^{commit}')
        if head:
            fallback = _fallback_branch_freeze_base(pkg, head)
            if fallback is not None:
                return fallback
        # On a PR merge checkout HEAD~1 is the target branch, missing the adoption commit.
        commits = _try_git(pkg, 'log', '--format=%H', 'HEAD', '--', SUNSET_REGISTRY)
        for commit in (commits or '').splitlines():
            commit = commit.strip()
            raw = commit and _try_git(pkg, 'show', '%s:%s' % (commit, SUNSET_REGISTRY))
            if not raw:
                continue
            try:
                initial = json.loads(raw)
                ok = isinstance(initial, dict) and not registry_errors(initial) and registry_digest(initial) == INITIAL_SHA256
            except (ValueError, KeyError, TypeError):
                ok = False
            if ok:
                return initial, commit
        return None, ref
    try:
        return json.loads(_git(pkg, 'show', '%s:%s' % (ref, SUNSET_REGISTRY))), ref
    except ValueError as e:
        raise Stop('%s at %s is not valid JSON: %s' % (SUNSET_REGISTRY, ref, e))


def load_debt_baseline(pkg, version, explicit=None):
    """The ledger of the previous release and where it came from.

    The ledger is None only when the previous release tag predates the ledger file. A
    baseline that is not a JSON object, `null` included, is refused.
    """
    hint = '; pass --debt-baseline FILE'
    if explicit:
        baseline, origin = _read_json(explicit, 'wiring debt baseline'), explicit
    else:
        origin = previous_release_tag(
            _git(pkg, 'tag', '--list', RELEASE_TAG_PREFIX + '*', hint=hint).split(), version)
        if origin is None:
            raise Stop('no release tag older than %s holds a wiring debt baseline%s' % (version, hint))
        if not _git(pkg, 'ls-tree', origin, '--', DEBT_LEDGER, hint=hint).strip():
            return None, origin
        try:
            baseline = json.loads(_git(pkg, 'show', '%s:%s' % (origin, DEBT_LEDGER), hint=hint))
        except ValueError as e:
            raise Stop('%s at %s is not valid JSON: %s' % (DEBT_LEDGER, origin, e))
    if not isinstance(baseline, dict):
        raise Stop('the wiring debt baseline from %s must be a JSON object' % origin)
    return baseline, origin


def check_release(pkg, version, commit, debt_baseline=None, allow_unchanged_debt_reason=None,
                  allow_bootstrap_debt_baseline=False):
    """Run the gates for a release of `version` built from `commit`, checked out at `pkg`."""
    check_checkout(pkg, commit)
    registry = _read_json(os.path.join(pkg, *SUNSET_REGISTRY.split('/')), 'sunset registry')
    source = os.path.join(pkg, *DAEMON_SOURCE.split('/'))
    if not os.path.isdir(source) or next(Path(source).rglob('*.rs'), None) is None:
        raise Stop('daemon source %s is missing, so the /api/* freeze cannot be checked; run the '
                   'release from a full checkout of the artifact commit' % source)
    count = check_sunset(registry, version, legacy_routes(source), prefix_sub_actions(source))
    check_freeze(registry, *load_freeze_base(pkg, version))
    print('sunset %d legacy /api routes, none due at %s' % (count, version))
    current = _read_json(os.path.join(pkg, *DEBT_LEDGER.split('/')), 'wiring debt ledger')
    if not debt_total(current):
        print('debt   no wiring debt left')
        return
    previous, origin = load_debt_baseline(pkg, version, debt_baseline)
    if previous is None:
        if not allow_bootstrap_debt_baseline:
            raise Stop('%s predates %s, so there is no wiring debt baseline to compare with. Pass '
                       '--debt-baseline FILE, or --allow-bootstrap-debt-baseline to let this '
                       'release set the baseline' % (origin, DEBT_LEDGER))
        print('debt   %d entries; %s predates the ledger, so this release sets the baseline '
              '(--allow-bootstrap-debt-baseline)' % (debt_total(current), origin))
        return
    before, after = check_debt(current, previous, allow_unchanged_debt_reason)
    print('debt   %d -> %d entries since %s' % (before, after, origin))
