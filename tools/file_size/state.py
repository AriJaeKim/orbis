"""Load a snapshot and validate all state transitions against the trusted parent."""
from dataclasses import dataclass, field
from datetime import date

from . import diff_check, waivers
from .constants import (
    ADVISORY_MARGIN, ADVISORY_UNTIL, BASELINE, PACKAGE, POLICY, WAIVERS, WORKFLOWS, require,
)
from .reachability import Graph


@dataclass
class Snapshot:
    tree: object
    policy: dict
    files: dict
    retired: dict
    active: dict
    history: dict
    caps: dict
    lines: dict
    retired_owners: dict = field(default_factory=dict)

    @classmethod
    def read(cls, tree, policy, *, seed=False, pre_gate=False):
        graph = Graph(tree, policy).walk()
        if seed or pre_gate:
            files = {}
            if seed:
                files = {
                    p: dict(lineage_id=p, initial_lines=n, mode="advisory", advisory_until=ADVISORY_UNTIL)
                    for p, n in graph.lines.items() if n > graph.caps[p]
                }
            return cls(tree, policy, files, {}, {}, {}, graph.caps, graph.lines)
        baseline = tree.json(BASELINE, sorted_state=True)
        journal = tree.json(WAIVERS, sorted_state=True)
        require(set(baseline) - {"retired_owners"} == {"files", "retired_lineages"}, "invalid baseline")
        owners = baseline.get("retired_owners", {})
        require(isinstance(owners, dict), "invalid retired owners")
        require(set(journal) == {"active", "history"}, "invalid waivers")
        files, retired = baseline["files"], baseline["retired_lineages"]
        active, history = journal["active"], journal["history"]
        require(all(isinstance(v, dict) for v in (files, retired, active, history)), "invalid maps")
        ids = [entry["lineage_id"] for entry in files.values()]
        require(len(ids) == len(set(ids)) and not set(ids).intersection(retired), "reused lineage")
        for p, entry in files.items():
            require(entry["mode"] in {"strict", "advisory"}, f"{p}: invalid mode")
        for p, events in history.items():
            require(isinstance(events, list) and events, f"{p}: empty history")
            waivers.validate_history(events)
        for p, event in active.items():
            require(files[p]["mode"] == "strict" and waivers.grants(history[p])[-1] == event,
                    f"{p}: invalid waiver")
        result = cls(tree, policy, files, retired, active, history, graph.caps, graph.lines, owners)
        result.retired_paths()
        return result

    def identities(self):
        return {entry["lineage_id"]: p for p, entry in self.files.items()}

    def retired_paths(self):
        # A live lineage takes precedence. Canonical JSON sorts by ID, so
        # collisions need an explicit record of which lineage retired last.
        paths = {}
        collisions = set()
        for identity, last in self.retired.items():
            if last in paths:
                collisions.add(last)
            paths[last] = identity
        require(collisions == self.retired_owners.keys(), "missing or extraneous retired owner")
        for last, identity in self.retired_owners.items():
            require(self.retired.get(identity) == last, f"{last}: invalid retired owner")
            paths[last] = identity
        return {identity: last for last, identity in paths.items() if last not in self.files}

    def effective(self, name):
        cap = self.caps[name]
        initial = self.files[name]["initial_lines"]
        return max(cap, waivers.minimum(self.history.get(name, []), min(initial, self.lines[name])))


def advisory(entry, name, lines, tip, now):
    require(lines <= entry["initial_lines"] + ADVISORY_MARGIN, f"{name}: advisory hard limit")
    if lines > tip or now.date() > date.fromisoformat(entry["advisory_until"]):
        print(f"warning: {name}: advisory {tip} -> {lines}, review by {entry['advisory_until']}")


def verify(base, new, now, *, bootstrap=False, main=None):
    renames = new.tree.renames_from(base.tree)
    if not bootstrap:
        for p in sorted(base.tree.entries.keys() | new.tree.entries.keys()):
            if p == POLICY or p.startswith((PACKAGE, WORKFLOWS)):
                require(base.tree.entries.get(p) == new.tree.entries.get(p), f"{p}: owner-only control")
    diff_check.compare(base, new, renames)
    retired = base.retired.copy()
    owners_after = base.retired_owners.copy()

    def retire(identity, p):
        if p in retired.values():
            owners_after[p] = identity
        retired[identity] = p

    moved = {old: p for p, old in renames.items()}
    # A rename can occupy a deleted baseline's path. The per-path loop
    # below will only see the incoming lineage at that destination.
    for p in (renames.keys() & base.files.keys()) - moved.keys():
        retire(base.files[p]["lineage_id"], p)
    for destination in renames:
        require(destination not in base.history, f"{destination}: rename destination has waiver history")
    expected_history = {moved.get(p, p) for p in base.history}
    require(expected_history <= new.history.keys(), "history key removed")
    main_ids = main.identities() if main else {}
    retired_sources = {}
    if main and main.history and base.retired:
        # A subsequent Git rename moves the journal, not the tombstone.
        origins = base.tree.renames_from(main.tree)
        destinations = {old: p for p, old in origins.items()}

        base_paths = base.retired_paths()
        retired_owners = {last: identity for identity, last in base_paths.items()}
        retired_paths = main.retired_paths()
        for identity, last in base_paths.items():
            origin = main_ids.get(identity, retired_paths.get(identity))
            dest = destinations.get(origin, last)
            if (origin in main.history and dest not in base.files
                    and retired_owners.get(dest, identity) == identity):
                retired_sources[dest] = main.history[origin]

        # A journal moved after retirement has no embedded lineage ID.
        # Bind a single orphan to a uniquely identifiable tombstone on each
        # side before trusting the Git rename. A replacement at the old dev
        # path does not own the journal. Never guess among missing lineages.
        orphans = main.history.keys() - main.files.keys() - set(main.retired.values())
        missing = main.retired.keys() - {key for key, last in retired_paths.items() if last in main.history}
        if len(orphans) == len(missing) == 1:
            source, = orphans
            dest = destinations.get(source)
            if dest and dest not in base.files:
                if dest in retired_owners:
                    owners = {retired_owners[dest]}
                else:
                    owners = {key for key, last in base_paths.items() if last not in base.history}
                if owners == missing:
                    retired_sources[dest] = main.history[source]
    paths = new.caps.keys() | new.files.keys() | new.history.keys() | {
        moved.get(p, p) for p in base.files
    }
    for p in sorted(paths):
        old = renames.get(p, p)
        prev, entry = base.files.get(old), new.files.get(p)
        cap = new.caps.get(p)
        tip, lines = base.lines.get(old, 0), new.lines.get(p, 0)
        past, future = base.history.get(old, []), new.history.get(p, [])
        before, active = base.active.get(old), new.active.get(p)
        if not prev:
            require(not entry and not active, f"{p}: new baseline or active waiver")
            if past != future:
                source = retired_sources.get(old, [])
                require(waivers.retired_import(past, future, source), f"{p}: invalid retired history")
            require(cap is None or lines <= cap, f"{p}: {lines} exceeds {cap}")
            continue
        touched = (old != p or base.tree.entries.get(old) != new.tree.entries.get(p)
                   or prev != entry or past != future or before != active or base.caps.get(old) != cap)
        if not touched and not bootstrap:
            continue
        invalid = cap is None or cap < base.caps[old] or tip <= base.caps[old]
        if invalid or lines <= cap:
            require(not entry and not active, f"{p}: retire stale baseline and waiver")
            require(cap is None or lines <= cap, f"{p}: inherited ceiling invalid")
            retire(prev["lineage_id"], p)
        else:
            require(entry == prev or entry == dict(prev, mode="strict"), f"{p}: invalid baseline transition")
        ceiling = base.effective(old)
        strict = entry and entry["mode"] == "strict"
        source = main.history.get(main_ids.get(prev["lineage_id"]), []) if main else []
        try:
            extra = waivers.transition(past, future, before, active, source, ceiling,
                                       lines, tip, now, strict)
        except ValueError as exc:
            raise ValueError(f"{p}: {exc}") from exc
        if strict:
            limit = max(cap, waivers.minimum(future, ceiling)) + extra
            partial = not extra and lines < tip
            require(lines <= limit or partial, f"{p}: {lines} exceeds strict limit {limit}")
        elif entry:
            advisory(entry, p, lines, tip, now)
    require(base.identities().keys() <= new.identities().keys() | new.retired.keys(),
            "missing lineage tombstone")
    require(new.retired == retired, "missing or changed retirement tombstone")
    require(new.retired_owners == owners_after, "missing or changed retired owner")
