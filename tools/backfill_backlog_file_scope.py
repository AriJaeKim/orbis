"""Backfill, validate, and pre-dispatch conflict-check backlog file_scope entries.

From the repository root:
  python -I -B -X utf8 tools/backfill_backlog_file_scope.py --check backlog.json
  python -I -B -X utf8 tools/backfill_backlog_file_scope.py --dry-run backlog.json
  python -I -B -X utf8 tools/backfill_backlog_file_scope.py --apply backlog.json
  python -I -B -X utf8 tools/backfill_backlog_file_scope.py --check-conflicts --merge-tree backlog.json

Exit codes:
  0  Validation, backfill, and optional conflict probes succeeded.
  1  Missing/unmatched file_scope or blocking intra-wave collision detected.
  2  Invalid CLI usage, malformed JSON, schema violation, path escape, or failed git probe.
"""
import argparse
from itertools import combinations
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
if not __package__:
    sys.path.insert(0, str(ROOT))
from tools import backlog_file_scope_common as common, predict_wave_conflicts as pwc
from tools.backlog_file_scope_common import FailClosedError

MAX_GIT_REF_BYTES = 256
TERMINAL_STATUSES = frozenset({"done", "dropped", "cancelled", "completed"})
GIT_REF_RE = re.compile(r"^[A-Za-z0-9._/#+@-]+$")
# scheme://host/path or scp-style host:path. Local-path remotes (C:\..., /srv/...) carry no identity.
REMOTE_URL_RE = re.compile(r"^(?:[a-z][a-z0-9+.-]*://[^/]+/|[^/\\:]{2,}:(?!//))(?P<path>.+)$", re.I)


class Parser(argparse.ArgumentParser):
    def error(self, message):
        raise FailClosedError(message)


def parse_backlog_payload(data):
    if isinstance(data, list):
        items = data
    elif isinstance(data, dict) and isinstance(data.get("items"), list):
        items = data["items"]
    else:
        raise FailClosedError("backlog JSON must be a list of items or an object with an 'items' list")
    seen_ids = set()
    for idx, item in enumerate(items):
        if not isinstance(item, dict):
            raise FailClosedError(f"backlog item at index {idx} must be a JSON object")
        item_id = item.get("id")
        if not isinstance(item_id, str) or not item_id.strip() or any(ord(c) < 32 for c in item_id):
            raise FailClosedError(f"backlog item at index {idx} has missing or invalid 'id'")
        if item_id in seen_ids:
            raise FailClosedError(f"duplicate backlog item id: {item_id!r}")
        seen_ids.add(item_id)
        raw_scope = item.get("file_scope")
        if raw_scope is not None:
            common.normalize_scope_list(raw_scope)
    return items


def is_active_item(item):
    if item.get("terminal_receipt_json") is not None:
        return False
    status = item.get("status")
    if status is None:
        return True
    if not isinstance(status, str):
        raise FailClosedError(f"invalid status on {item['id']}: {status!r}")
    return status.strip().lower() not in TERMINAL_STATUSES


def matches_filters(item, wave_filter, id_filter):
    if id_filter and item["id"] not in id_filter:
        return False
    if not wave_filter:
        return True
    tags = item.get("tags") if isinstance(item.get("tags"), list) else []
    candidates = [item.get("wave"), item.get("slice_id"), *tags]
    return any(isinstance(val, str) and val.strip() == wave_filter for val in candidates)


def validate_git_ref(ref):
    if not isinstance(ref, str):
        raise FailClosedError(f"invalid git ref: {ref!r}")
    trimmed = ref.strip()
    bad_affix = trimmed.startswith(("-", "/")) or trimmed.endswith(("/", ".lock"))
    bad_seq = ".." in trimmed or "//" in trimmed or "@{" in trimmed or trimmed == "@"
    if not trimmed or len(trimmed.encode("utf-8")) > MAX_GIT_REF_BYTES or bad_affix or bad_seq:
        raise FailClosedError(f"invalid git ref: {ref!r}")
    if not GIT_REF_RE.fullmatch(trimmed):
        raise FailClosedError(f"unsupported characters in git ref: {ref!r}")
    return trimmed


def parse_ref_overrides(raw_refs, valid_ids):
    overrides = {}
    for entry in raw_refs or ():
        if "=" not in entry:
            raise FailClosedError(f"expected ITEM_ID=REF for --ref, got {entry!r}")
        item_id, ref = entry.split("=", 1)
        item_id = item_id.strip()
        if item_id not in valid_ids:
            raise FailClosedError(f"unknown item id in --ref: {item_id!r}")
        if item_id in overrides:
            raise FailClosedError(f"duplicate --ref for {item_id!r}")
        overrides[item_id] = validate_git_ref(ref)
    return overrides


def collect_item_git_refs(selected_items, ref_overrides):
    refs = {}
    for item in selected_items:
        item_id = item["id"]
        raw = ref_overrides.get(item_id)
        if raw is None:
            raw = item.get("head_sha")
            if not isinstance(raw, str) or not raw.strip():
                raw = item.get("branch")
            if isinstance(raw, str) and not raw.strip():
                raw = None  # blank means unset; non-strings still fail validate_git_ref
        if raw is not None:
            refs[item_id] = validate_git_ref(raw)
    return refs


def repo_key(value):
    """Lowercased owner/name (or bare name) for a backlog repo value or remote path."""
    text = value.strip().lower().rstrip("/").removesuffix(".git")
    return "/".join([part for part in re.split(r"[/:]", text) if part][-2:])


def item_repo(item):
    repo = item.get("repo")
    return repo_key(repo) if isinstance(repo, str) and repo.strip() else ""


def same_repo(left, right):
    """An unspecified repo is shared; a bare name matches any owner."""
    if not left or not right:
        return True
    if "/" in left and "/" in right:
        return left == right
    return left.rsplit("/", 1)[-1] == right.rsplit("/", 1)[-1]


def origin_repo_key(repo_root):
    try:
        url = pwc.git("config", "--local", "--get", "remote.origin.url", cwd=repo_root).strip()
    except (OSError, ValueError, subprocess.TimeoutExpired):
        return ""
    match = REMOTE_URL_RE.match(url)
    return repo_key(match["path"]) if match else ""


def local_repo_items(selected_items, repo_root):
    """Keep only items owned by --repo, so no foreign ref is ever resolved or probed there."""
    named = {item_repo(item) for item in selected_items} - {""}
    if not named:
        return selected_items
    target = origin_repo_key(repo_root) if (repo_root / ".git").exists() else ""
    if not target:
        if len(named) > 1:
            raise FailClosedError("--merge-tree across several repos needs an origin remote URL on --repo")
        return selected_items
    local = [item for item in selected_items if same_repo(item_repo(item), target)]
    if not local:
        raise FailClosedError(f"--merge-tree: no selected item belongs to the --repo origin {target!r}")
    return local


def resolve_repo_commit(repo_root, ref):
    try:
        oid = pwc.git("rev-parse", "--verify", "--end-of-options", f"{ref}^{{commit}}", cwd=repo_root).strip()
    except (OSError, ValueError, subprocess.TimeoutExpired) as exc:
        raise FailClosedError(f"cannot resolve git ref {ref!r}: {exc}") from exc
    if not pwc.OID.fullmatch(oid):
        raise FailClosedError(f"invalid commit OID for {ref!r}")
    return oid


def probe_git_merge_trees(repo_root, item_refs, base_ref):
    dot_git = repo_root / ".git"
    if common.is_reparse_or_symlink(dot_git) or not dot_git.exists():
        raise FailClosedError(f"git repository unavailable for --merge-tree: {repo_root}")
    try:
        objects = pwc.git(
            "rev-parse", "--path-format=absolute", "--git-path", "objects", cwd=repo_root
        ).rstrip("\r\n")
    except (OSError, ValueError, subprocess.TimeoutExpired) as exc:
        raise FailClosedError(f"git objects lookup failed: {exc}") from exc
    if not objects or os.pathsep in objects or common.is_unc_or_control(objects):
        raise FailClosedError("unsupported git objects directory")
    common.validate_fs_path(Path(objects))
    pinned_base = resolve_repo_commit(repo_root, validate_git_ref(base_ref)) if base_ref else None
    heads = {item_id: resolve_repo_commit(repo_root, ref) for item_id, ref in sorted(item_refs.items())}
    if not heads and not pinned_base:
        return None, {}, {}, {}
    return run_isolated_merge_probes(objects, pinned_base, heads)


def run_isolated_merge_probes(objects, pinned_base, heads):
    sample_oid = pinned_base or next(iter(heads.values()))
    fmt = "sha1" if len(sample_oid) == 40 else "sha256"
    pair_changes = {}
    with tempfile.TemporaryDirectory() as temp_dir:
        pwc.git("init", "--bare", "--quiet", "--template=", f"--object-format={fmt}", cwd=temp_dir)

        def run(*args, data=b""):
            return pwc.git(*args, cwd=temp_dir, alternate=objects, data=data)

        if pinned_base:
            per_item_changes = {}
            for item_id, oid in heads.items():
                if run("merge-base", "--", pinned_base, oid).strip() != pinned_base:
                    raise FailClosedError(f"{item_id} ({oid[:12]}) does not descend from --base")
                diff = run("diff-tree", "--no-commit-id", "--no-renames", "--name-only", "-r", "-z", pinned_base, oid)
                per_item_changes[item_id] = set(filter(None, diff.split("\0")))
        pairs = list(combinations(sorted(heads), 2))
        if not pairs:
            return pinned_base, heads, {}, {}
        requests = []
        for left, right in pairs:
            base_oid = pinned_base or run("merge-base", "--", heads[left], heads[right]).strip()
            if not pwc.OID.fullmatch(base_oid):
                raise FailClosedError(f"could not determine merge-base for {left} and {right}")
            if pinned_base:
                changes_l, changes_r = per_item_changes[left], per_item_changes[right]
            else:
                dl = run("diff-tree", "--no-commit-id", "--no-renames", "--name-only", "-r", "-z", base_oid, heads[left])
                dr = run("diff-tree", "--no-commit-id", "--no-renames", "--name-only", "-r", "-z", base_oid, heads[right])
                changes_l, changes_r = set(filter(None, dl.split("\0"))), set(filter(None, dr.split("\0")))
            pair_changes[(left, right)] = (changes_l, changes_r)
            requests.append(f"{base_oid} -- {heads[left]} {heads[right]}\n")
        output = run(
            "merge-tree", "--write-tree", "--stdin", "--name-only", "--no-messages", "-z",
            data="".join(requests).encode("ascii"),
        )
        return pinned_base, heads, pwc.parse_probes(output, pairs), pair_changes


def canonicalize_paths(paths, repo_index, policy):
    deduped = {}
    for path in sorted(paths):
        key = path.lower()
        canon = (
            repo_index.files_lower.get(key)
            or repo_index.dirs_lower.get(key)
            or policy.declared_literals.get(key)
            or path
        )
        deduped.setdefault(key, canon)
    return sorted(deduped.values())


def classify_pair_collision(left_id, right_id, scope_l, scope_r, repo_index, policy, merge_conflict, branch_changes):
    raw_declared = pwc.overlaps(pwc.scope_index(scope_l), pwc.scope_index(scope_r))
    shared_declared = set(canonicalize_paths(raw_declared, repo_index, policy))
    git_overlaps = set()
    if branch_changes is not None:
        ch_l, ch_r = branch_changes
        raw_git = pwc.overlaps(pwc.scope_index(set(scope_l) | ch_l), pwc.scope_index(set(scope_r) | ch_r))
        git_overlaps = set(canonicalize_paths(raw_git, repo_index, policy)) - shared_declared
    encompassed_hubs = common.shared_hub_locks(
        common.item_hub_locks(scope_l, policy), common.item_hub_locks(scope_r, policy)
    )
    canon_merge = None if merge_conflict is None else canonicalize_paths(merge_conflict, repo_index, policy)
    all_paths = canonicalize_paths(
        shared_declared | git_overlaps | encompassed_hubs | set(canon_merge or ()),
        repo_index, policy,
    )
    classes = {"hard_source": [], "implicit_hub_locks": [], "generated_artifacts": []}
    for path in all_paths:
        classes[policy.classify(path)].append(path)
    exact_files, prefix_hits = split_exact_vs_prefix(
        scope_l, scope_r, branch_changes, shared_declared | git_overlaps, repo_index, policy
    )
    blocking_merge = [p for p in (canon_merge or ()) if policy.classify(p) != "generated_artifacts"]
    ctypes = [
        kind for kind, hit in (
            ("file", exact_files), ("directory_prefix", prefix_hits),
            ("hub_lock", classes["implicit_hub_locks"]), ("merge_tree", blocking_merge),
        ) if hit
    ]
    blocked = bool(classes["hard_source"] or classes["implicit_hub_locks"])
    status = "conflict" if blocked else "generated_only" if classes["generated_artifacts"] else "clean"
    return {
        "left": left_id, "right": right_id, "status": status, "collision_types": ctypes,
        "overlaps": sorted(shared_declared), "git_overlaps": sorted(git_overlaps),
        "file_collisions": exact_files, "directory_prefix_collisions": prefix_hits,
        "hub_lock_collisions": classes["implicit_hub_locks"], "merge_conflicts": canon_merge,
        **classes,
    }


def split_exact_vs_prefix(scope_l, scope_r, branch_changes, overlaps_set, repo_index, policy):
    blocking = [p for p in sorted(overlaps_set) if policy.classify(p) != "generated_artifacts"]

    def file_keys(scope, changed):
        declared = {p.lower() for p in scope if not common.has_glob(p) and p.lower() not in repo_index.dirs_lower}
        return declared | {p.lower() for p in changed}  # diff-tree output is always files

    changed_l, changed_r = branch_changes if branch_changes is not None else ((), ())
    exact_keys = file_keys(scope_l, changed_l) & file_keys(scope_r, changed_r)
    return [p for p in blocking if p.lower() in exact_keys], [p for p in blocking if p.lower() not in exact_keys]


def check_wave_conflicts(selected_items, effective_scopes, repo_index, policy, *, use_merge_tree, base_ref, ref_overrides):
    base_oid, heads, probes, pair_changes = None, {}, {}, {}
    skipped = []
    if use_merge_tree:
        local_items = local_repo_items(selected_items, repo_index.root)
        skipped = sorted({item["id"] for item in selected_items} - {item["id"] for item in local_items})
        item_refs = collect_item_git_refs(local_items, ref_overrides)
        try:
            base_oid, heads, probes, pair_changes = probe_git_merge_trees(repo_index.root, item_refs, base_ref)
        except (OSError, ValueError, subprocess.TimeoutExpired) as exc:
            raise FailClosedError(str(exc)) from exc
    by_id = {item["id"]: item for item in selected_items}
    pairs = []
    for left_id, right_id in combinations(sorted(by_id), 2):
        if not same_repo(item_repo(by_id[left_id]), item_repo(by_id[right_id])):
            continue
        pair_key = (left_id, right_id)
        pairs.append(classify_pair_collision(
            left_id, right_id, effective_scopes.get(left_id, ()), effective_scopes.get(right_id, ()),
            repo_index, policy, probes.get(pair_key), pair_changes.get(pair_key),
        ))
    return {
        "base": base_oid, "checked_items": sorted(by_id), "heads": heads, "merge_tree_skipped": skipped,
        "pairs": pairs, "probed_pairs": len(probes), "ready": all(p["status"] != "conflict" for p in pairs),
    }


def evaluate_items(items, selected_ids, mode, repo_index, policy, *, allow_new_files):
    backfilled, normalized_updates, invalid_scopes = {}, {}, {}
    missing_scopes, unresolved, item_reports, effective_scopes = [], [], [], {}
    for item in items:
        item_id = item["id"]
        if item_id not in selected_ids:
            continue
        raw_scope = item.get("file_scope")
        had_scope = isinstance(raw_scope, list) and len(raw_scope) > 0
        current = common.normalize_scope_list(raw_scope) if had_scope else []
        if had_scope and current != raw_scope:
            normalized_updates[item_id] = current
        inferred = False
        if not had_scope:
            if mode == "check":
                missing_scopes.append(item_id)
            else:
                current = common.infer_item_file_scope(item, repo_index, policy, allow_new_files=allow_new_files)
                inferred = bool(current)
                if inferred:
                    backfilled[item_id] = current
                else:
                    unresolved.append(item_id)
        problems = common.validate_scope_against_repo(current, repo_index, policy, allow_new_files=allow_new_files) if current else []
        if problems:
            invalid_scopes[item_id] = problems
        effective_scopes[item_id] = current
        changed = item_id in backfilled or item_id in normalized_updates
        status = "invalid" if problems else "missing" if not current else "valid"
        item_reports.append({
            "id": item_id, "status": status, "inferred": inferred,
            "changed": changed, "file_scope": current, "hub_locks": common.item_hub_locks(current, policy),
        })
    return {
        "backfilled": backfilled, "normalized_updates": normalized_updates,
        "invalid_scopes": invalid_scopes, "missing_scopes": missing_scopes,
        "unresolved": unresolved, "items": item_reports, "effective_scopes": effective_scopes,
    }


def resolve_mode_and_backlog(args):
    if args.backlog is not None and args.backlog_opt is not None:
        raise FailClosedError("specify backlog path either positionally or via --backlog, not both")
    backlog_path = args.backlog if args.backlog is not None else args.backlog_opt
    if backlog_path is None:
        raise FailClosedError("a backlog JSON file path is required")
    mode = "check" if args.check else "apply" if args.apply else "dry_run"
    return mode, backlog_path


def run_tool(args):
    mode, backlog_path = resolve_mode_and_backlog(args)
    policy = common.load_conflict_policy(args.policy)
    repo_index = common.index_repository(args.repo, policy)
    payload = common.read_json_strict(backlog_path)
    items = parse_backlog_payload(payload)
    all_ids = {item["id"] for item in items}
    id_filter = set(args.item_id or ())
    unknown_ids = sorted(id_filter - all_ids)
    if unknown_ids:
        raise FailClosedError(f"unknown --item-id: {unknown_ids[0]!r}")
    ref_overrides = parse_ref_overrides(args.ref, all_ids)
    wave_filter = args.wave or args.slice
    selected = [item for item in items if is_active_item(item) and matches_filters(item, wave_filter, id_filter)]
    selected_ids = {item["id"] for item in selected}
    state = evaluate_items(items, selected_ids, mode, repo_index, policy, allow_new_files=args.allow_new_files)
    conflicts = None
    if args.check_conflicts or args.merge_tree:
        conflicts = check_wave_conflicts(
            selected, state["effective_scopes"], repo_index, policy,
            use_merge_tree=args.merge_tree, base_ref=args.base, ref_overrides=ref_overrides,
        )
    if mode == "check":
        validation_ok = not (state["missing_scopes"] or state["normalized_updates"] or state["invalid_scopes"])
    else:
        validation_ok = not (state["unresolved"] or state["invalid_scopes"])
    conflicts_ok = True if conflicts is None else conflicts["ready"]
    applied = False
    can_apply = not state["invalid_scopes"] and conflicts_ok and (not state["unresolved"] or args.allow_partial)
    if mode == "apply" and can_apply and (state["backfilled"] or state["normalized_updates"]):
        for item in items:
            iid = item["id"]
            if iid in state["backfilled"] or iid in state["normalized_updates"]:
                item["file_scope"] = state["effective_scopes"][iid]
        applied = common.atomic_write_utf8(backlog_path, payload)
    ready = validation_ok and conflicts_ok
    return {
        "mode": mode, "ok": ready, "ready": ready, "applied": applied,
        "backfilled": state["backfilled"], "normalized_updates": state["normalized_updates"],
        "missing_scopes": state["missing_scopes"], "unresolved": state["unresolved"],
        "invalid_scopes": state["invalid_scopes"], "items": state["items"], "conflicts": conflicts,
    }


def build_parser():
    parser = Parser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("backlog", nargs="?", type=Path, help="path to backlog JSON file")
    parser.add_argument("--backlog", "--input", dest="backlog_opt", type=Path, help="path to backlog JSON file")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--check", action="store_true", help="verify existing file_scope entries without writing")
    modes.add_argument("--dry-run", action="store_true", help="preview inferred file_scope backfills without writing")
    modes.add_argument("--apply", action="store_true", help="atomically write inferred/normalized file_scope entries")
    parser.add_argument("--check-conflicts", action="store_true",
                        help="detect intra-wave file, directory-prefix, and hub-lock collisions")
    parser.add_argument("--merge-tree", action="store_true",
                        help="run isolated git merge-tree --write-tree conflict probes on item refs")
    parser.add_argument("--base", help="optional common base git ref for --merge-tree (auto merge-base when omitted)")
    parser.add_argument("--ref", action="append", metavar="ITEM_ID=REF",
                        help="associate or override a git ref for a backlog item during --merge-tree")
    parser.add_argument("--repo", type=Path, default=ROOT, help="target repository root (default: checkout root)")
    parser.add_argument("--policy", type=Path, default=pwc.POLICY, help="conflict_policy.json path")
    parser.add_argument("--wave", help="restrict to items matching wave, slice_id, or tag")
    parser.add_argument("--slice", help="alias for --wave")
    parser.add_argument("--item-id", action="append", help="restrict to specific backlog item IDs")
    parser.add_argument("--allow-new-files", action="store_true",
                        help="accept planned new file paths whose parent directory exists in --repo")
    parser.add_argument("--allow-partial", action="store_true",
                        help="with --apply, write resolved scopes even when other items remain unresolved")
    return parser


def main(argv=None):
    parser = build_parser()
    try:
        report = run_tool(parser.parse_args(argv))
    except FailClosedError as exc:
        print(json.dumps({"error": str(exc), "ok": False, "ready": False}, sort_keys=True))
        return 2
    print(json.dumps(report, sort_keys=True))
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
