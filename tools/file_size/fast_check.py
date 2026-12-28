"""Changed-files-only fast path for --base-sha verification."""
from difflib import SequenceMatcher
from pathlib import Path
from posixpath import basename, splitext

from . import diff_check, waivers
from .classify import production_roots
from .constants import (
    BASELINE, JS, PACKAGE, POLICY, REGULAR, WAIVERS, WORKFLOWS, require,
)
from .fast_graph import (
    TargetedGraph, WorktreeTree, cargo_targets, classify_path, count_capped_files,
)
from .git_io import (
    Tree, count, decode, diff_raw, git, resolve_tree_oids, worktree_status,
)
from .globs import any_match
from .state import Snapshot, advisory, verify


def _reconstruct_base_entries(cand_entries, raw_changes):
    base_entries = dict(cand_entries)
    for code, _, _, _, _, _, new_path in raw_changes:
        if code in {"A", "C", "R"}:
            base_entries.pop(new_path, None)
    for code, old_mode, _, old_oid, _, old_path, _ in raw_changes:
        if code in {"D", "R", "M", "T"}:
            base_entries[old_path] = (old_mode, old_oid)
    return base_entries


def _needs_full_scan(changed_paths, policy, *, has_main_ref):
    ios_project = policy.get("ios_project")
    vendored_prefixes = tuple(r + "/" for r in policy.get("vendored_roots", {}))
    for p in changed_paths:
        if p == ios_project or p.endswith(".html"):
            return True
        if vendored_prefixes and p.startswith(vendored_prefixes):
            return True
        name = basename(p)
        if name in {"Cargo.toml", "package.json", "tauri.conf.json", "tsconfig.json"}:
            return True
        if name.startswith("vite.config.") and p.endswith(JS):
            return True
        if has_main_ref and p in {BASELINE, WAIVERS}:
            return True
    return False


def _load_state(tree, policy):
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
    snap = Snapshot(tree, policy, files, retired, active, history, {}, {}, owners)
    snap.retired_paths()
    return snap


def _difflib_hunks(old_blob, new_blob):
    old_lines = [diff_check.measured(line) for line in decode(old_blob).split("\n")]
    new_lines = [diff_check.measured(line) for line in decode(new_blob).split("\n")]
    matcher = SequenceMatcher(None, old_lines, new_lines, autojunk=False)
    for tag, i1, i2, j1, j2 in matcher.get_opcodes():
        if tag != "equal":
            yield old_lines[i1:i2], new_lines[j1:j2]


def _full_fallback(base_tree, cand_tree, policy, now, *, main_ref):
    trusted = Snapshot.read(base_tree, policy)
    candidate = Snapshot.read(cand_tree, policy)
    main = None
    if main_ref:
        parent = Tree(main_ref)
        has_state = BASELINE in parent.entries
        require(has_state or WAIVERS not in parent.entries, "incomplete main state")
        main = Snapshot.read(parent, policy, pre_gate=not has_state)
    verify(trusted, candidate, now, main=main)
    return len(candidate.caps)


def fast_verify(base_ref, candidate_tree, now, *, main_ref=None):
    """Changed-files-only verification for --base-sha. Returns total capped file count."""
    include_worktree = candidate_tree is None
    cand_ref = "HEAD" if include_worktree else candidate_tree
    base_oid, cand_oid = resolve_tree_oids(base_ref, cand_ref)
    wt_changed, wt_deleted, wt_renames = worktree_status() if include_worktree else (set(), set(), {})
    raw_changes = diff_raw(base_oid, cand_oid)

    head_tree = Tree(cand_ref, oid=cand_oid)
    base_entries = _reconstruct_base_entries(head_tree.entries, raw_changes)
    base_tree = Tree(base_ref, oid=base_oid, entries=base_entries)

    if include_worktree and (wt_changed or wt_deleted or wt_renames):
        root = Path.cwd()
        if not (root / ".git").exists():
            root = Path(git("rev-parse", "--show-toplevel").decode().strip())
        cand_tree = WorktreeTree(head_tree, root, wt_changed, wt_deleted, wt_renames)
    else:
        cand_tree = head_tree

    renames = {new: old for code, _, _, _, _, old, new in raw_changes if code == "R"}
    present_changed = {new for code, _, _, _, _, _, new in raw_changes if code != "D"}
    deleted = {old for code, _, _, _, _, old, _ in raw_changes if code == "D"}
    if isinstance(cand_tree, WorktreeTree):
        for new, old in cand_tree.wt_renames.items():
            renames[new] = renames.pop(old, old)
        present_changed |= cand_tree.dirty
        present_changed -= cand_tree.deleted
        deleted |= cand_tree.deleted
        deleted -= cand_tree.dirty

    all_changed = present_changed | deleted | set(renames.values())
    if not all_changed:
        policy = base_tree.json(POLICY)
        ios_project = policy.get("ios_project")
        ios_blobs = cand_tree.read_blobs([ios_project]) if ios_project and ios_project in cand_tree.entries else {}
        roots = production_roots(ios_blobs, policy)
        vendored_prefixes = tuple(r + "/" for r in policy.get("vendored_roots", {}))
        return count_capped_files(cand_tree, policy, roots, vendored_prefixes)

    for p in all_changed:
        if p == POLICY or p.startswith((PACKAGE, WORKFLOWS)):
            require(base_tree.entries.get(p) == cand_tree.entries.get(p), f"{p}: owner-only control")

    base_tree.read_blobs([POLICY, BASELINE, WAIVERS])
    policy = base_tree.json(POLICY)
    ios_project = policy.get("ios_project")
    ios_blobs = cand_tree.read_blobs([ios_project]) if ios_project and ios_project in cand_tree.entries else {}
    roots = production_roots(ios_blobs, policy)
    vendored_prefixes = tuple(r + "/" for r in policy.get("vendored_roots", {}))

    if _needs_full_scan(all_changed, policy, has_main_ref=bool(main_ref)):
        return _full_fallback(base_tree, cand_tree, policy, now, main_ref=main_ref)

    base_snap = _load_state(base_tree, policy)
    if BASELINE in all_changed or WAIVERS in all_changed:
        cand_tree.read_blobs([BASELINE, WAIVERS])
        cand_snap = _load_state(cand_tree, policy)
    else:
        cand_snap = Snapshot(
            cand_tree, policy, base_snap.files, base_snap.retired,
            base_snap.active, base_snap.history, {}, {}, base_snap.retired_owners,
        )

    base_rust_cache, cand_rust_cache = [None], [None]

    def base_rust_roots():
        if base_rust_cache[0] is None:
            base_rust_cache[0] = cargo_targets(base_tree)[0]
        return base_rust_cache[0]

    def cand_rust_targets():
        if cand_rust_cache[0] is None:
            cand_rust_cache[0] = cargo_targets(cand_tree)
        return cand_rust_cache[0]

    old_to_read = {renames.get(p, p) for p in present_changed} | deleted
    cand_to_read = set(present_changed)
    if BASELINE in all_changed or WAIVERS in all_changed:
        state_touched = (
            (base_snap.files.keys() ^ cand_snap.files.keys())
            | {p for p in base_snap.files.keys() & cand_snap.files.keys()
               if base_snap.files[p] != cand_snap.files[p]}
            | (base_snap.active.keys() ^ cand_snap.active.keys())
            | {p for p in base_snap.active.keys() & cand_snap.active.keys()
               if base_snap.active[p] != cand_snap.active[p]}
            | (base_snap.history.keys() ^ cand_snap.history.keys())
            | {p for p in base_snap.history.keys() & cand_snap.history.keys()
               if base_snap.history[p] != cand_snap.history[p]}
        )
        old_to_read |= state_touched
        cand_to_read |= state_touched
    else:
        state_touched = set()

    base_tree.read_blobs(old_to_read)
    cand_tree.read_blobs(cand_to_read)

    new_caps = {}
    old_caps = {}
    changed_prod = set()
    dirty_paths = cand_tree.dirty if isinstance(cand_tree, WorktreeTree) else frozenset()

    for name in sorted(present_changed):
        old = renames.get(name, name)
        new_cap, is_prod = classify_path(
            cand_tree, name, policy, roots, vendored_prefixes, lambda: cand_rust_targets()[0],
        )
        old_cap, _ = classify_path(
            base_tree, old, policy, roots, vendored_prefixes, base_rust_roots,
        )
        require(new_cap is not None or old_cap is None, f"{name}: moved capped source to excluded")
        if new_cap is not None:
            new_caps[name] = new_cap
            if is_prod:
                changed_prod.add(name)
        if old_cap is not None:
            old_caps[old] = old_cap
        if new_cap is None:
            continue
        blob = cand_tree.blob(name)
        old_entry = base_tree.entries.get(old)
        old_blob = base_tree.blob(old) if old_entry and old_entry[0] in REGULAR else None
        changed_bytes = old_blob != blob
        whole = old_cap is None
        if whole:
            lines = map(diff_check.measured, decode(blob).split("\n"))
        elif changed_bytes:
            if name in dirty_paths or old_blob is None:
                pairs = _difflib_hunks(old_blob, blob)
            else:
                pairs = diff_check.hunks(base_tree, cand_tree, old, name)
            lines = (line for before, after in pairs for line in diff_check.unpaired(before, after))
        else:
            continue
        diff_check.enforce(name, lines, policy["long_line_allowlist"])

    promoted = set()
    if changed_prod:
        already_prod = {
            p for p, (m, _) in base_tree.entries.items()
            if m in REGULAR and p not in all_changed
            and splitext(p)[1] in policy["caps"]
            and not (vendored_prefixes and p.startswith(vendored_prefixes))
            and (
                p in policy["production_overrides"]
                or any_match(p, policy["raw_roots"])
                or any_match(p, roots)
                or (not any_match(p, policy["exclusions"])
                    and not any_match(p, policy["test_patterns"] + policy["fixture_roots"]))
            )
        }
        r_roots, r_builds = cand_rust_targets() if any(p.endswith(".rs") for p in changed_prod) else (set(), set())
        graph = TargetedGraph(cand_tree, policy, changed_prod, already_prod, r_roots, r_builds).walk()
        promoted = graph.promoted - present_changed
        for name in sorted(promoted):
            new_caps[name] = graph.caps[name]
            old_cap, _ = classify_path(
                base_tree, name, policy, roots, vendored_prefixes, base_rust_roots,
            )
            if old_cap is not None:
                old_caps[name] = old_cap
            else:
                lines = map(diff_check.measured, decode(cand_tree.blob(name)).split("\n"))
                diff_check.enforce(name, lines, policy["long_line_allowlist"])

    retired = base_snap.retired.copy()
    owners_after = base_snap.retired_owners.copy()

    def retire(identity, p):
        if p in retired.values():
            owners_after[p] = identity
        retired[identity] = p

    moved = {old: p for p, old in renames.items()}
    for p in (renames.keys() & base_snap.files.keys()) - moved.keys():
        retire(base_snap.files[p]["lineage_id"], p)
    for destination in renames:
        require(destination not in base_snap.history, f"{destination}: rename destination has waiver history")
    expected_history = {moved.get(p, p) for p in base_snap.history}
    require(expected_history <= cand_snap.history.keys(), "history key removed")

    touched_paths = (
        present_changed | promoted | state_touched
        | {p for p in deleted if p in base_snap.files or p in base_snap.history}
    )
    for p in sorted(touched_paths):
        old = renames.get(p, p)
        prev, entry = base_snap.files.get(old), cand_snap.files.get(p)
        if p not in new_caps and p in cand_tree.entries:
            cap, _ = classify_path(
                cand_tree, p, policy, roots, vendored_prefixes, lambda: cand_rust_targets()[0],
            )
            if cap is not None:
                new_caps[p] = cap
        if old not in old_caps and old in base_tree.entries:
            ocap, _ = classify_path(
                base_tree, old, policy, roots, vendored_prefixes, base_rust_roots,
            )
            if ocap is not None:
                old_caps[old] = ocap
        cap = new_caps.get(p)
        tip = (count(decode(base_tree.blob(old)))
               if old in old_caps and old in base_tree.entries and base_tree.entries[old][0] in REGULAR
               else 0)
        lines = (count(decode(cand_tree.blob(p)))
                 if cap is not None and p in cand_tree.entries and cand_tree.entries[p][0] in REGULAR
                 else 0)
        past, future = base_snap.history.get(old, []), cand_snap.history.get(p, [])
        before, active = base_snap.active.get(old), cand_snap.active.get(p)
        if not prev:
            require(not entry and not active, f"{p}: new baseline or active waiver")
            if past != future:
                require(waivers.retired_import(past, future, []), f"{p}: invalid retired history")
            require(cap is None or lines <= cap, f"{p}: {lines} exceeds {cap}")
            continue
        touched = (
            old != p or base_tree.entries.get(old) != cand_tree.entries.get(p)
            or prev != entry or past != future or before != active or old_caps.get(old) != cap
        )
        if not touched:
            continue
        base_cap = old_caps[old]
        invalid = cap is None or cap < base_cap or tip <= base_cap
        if invalid or lines <= cap:
            require(not entry and not active, f"{p}: retire stale baseline and waiver")
            require(cap is None or lines <= cap, f"{p}: inherited ceiling invalid")
            retire(prev["lineage_id"], p)
        else:
            require(entry == prev or entry == dict(prev, mode="strict"),
                    f"{p}: invalid baseline transition")
        initial = prev["initial_lines"]
        ceiling = max(base_cap, waivers.minimum(past, min(initial, tip)))
        strict = entry and entry["mode"] == "strict"
        try:
            extra = waivers.transition(
                past, future, before, active, [], ceiling, lines, tip, now, strict,
            )
        except ValueError as exc:
            raise ValueError(f"{p}: {exc}") from exc
        if strict:
            limit = max(cap, waivers.minimum(future, ceiling)) + extra
            partial = not extra and lines < tip
            require(lines <= limit or partial, f"{p}: {lines} exceeds strict limit {limit}")
        elif entry:
            advisory(entry, p, lines, tip, now)

    require(base_snap.identities().keys() <= cand_snap.identities().keys() | cand_snap.retired.keys(),
            "missing lineage tombstone")
    require(cand_snap.retired == retired, "missing or changed retirement tombstone")
    require(cand_snap.retired_owners == owners_after, "missing or changed retired owner")
    return count_capped_files(cand_tree, policy, roots, vendored_prefixes)
