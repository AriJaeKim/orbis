"""Git object interface shared by the PR workflow and the local merge guard."""
import argparse
from contextlib import nullcontext
from datetime import datetime, timezone
import sys

from .constants import BOOTSTRAP_PRE_GATE_SHA, EXPECTED_SEED, POLICY, BASELINE, WAIVERS, require
from .git_io import Tree, worktree
from .scan_cache import ScanCache
from .release_check import release
from .state import Snapshot, verify
from .waivers import allowance


def self_check(tree):
    policy = tree.json(POLICY)
    seed = Snapshot.read(Tree(BOOTSTRAP_PRE_GATE_SHA), policy, seed=True)
    candidate = Snapshot.read(tree, policy)
    # A seeded file brought under its cap during bootstrap must retire in
    # place. verify() independently checks the transition and tombstones.
    retired = {p: p for p in seed.files if p in candidate.caps and candidate.lines[p] <= candidate.caps[p]}
    remaining = {p: entry for p, entry in seed.files.items() if p not in retired}
    require(len(seed.files) == EXPECTED_SEED and remaining == candidate.files, "incorrect seed")
    require(candidate.retired == retired and not (candidate.active or candidate.history), "unexpected bootstrap state")
    verify(seed, candidate, datetime.now(timezone.utc), bootstrap=True)
    print(f"PASS: {len(seed.files)} seeded, {len(seed.caps)} original, "
          f"{len(candidate.caps)} candidate capped files, whole tree and anti-cramming")


def run(args):
    cache = ScanCache() if args.base_sha and not args.full else None
    if args.base_sha and args.candidate_tree is None:
        candidate = worktree(cache)
    else:
        ref = "HEAD" if args.candidate_tree is None else args.candidate_tree
        candidate = nullcontext(Tree(ref, cache=cache))
    with candidate as tree:
        check(args, tree, datetime.now(timezone.utc))


def check(args, tree, now):
    if args.self_check:
        self_check(tree)
        return
    if args.audit:
        snapshot = Snapshot.read(tree, tree.json(POLICY))
        for p, event in snapshot.active.items():
            if not allowance(event, now):
                print(f"warning: {p}: expired waiver")
        print(f"{len(snapshot.files)} legacy files, {len(snapshot.active)} active records")
        return
    base = Tree(args.dev_sha if args.release_mode else args.base_sha, cache=tree.cache)
    policy = base.json(POLICY)
    trusted = Snapshot.read(base, policy)
    candidate = Snapshot.read(tree, policy)
    ref = args.main_sha if args.release_mode else args.main_ref
    main = None
    if ref:
        parent = Tree(ref, cache=tree.cache)
        has_state = BASELINE in parent.entries
        require(has_state or WAIVERS not in parent.entries, "incomplete main state")
        main = Snapshot.read(parent, policy, pre_gate=not has_state)
    if args.release_mode:
        release(trusted, main, candidate, now, main_has_state=has_state)
    else:
        verify(trusted, candidate, now, main=main)
    print(f"PASS: checked {len(candidate.caps)} capped files")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group(required=True)
    modes.add_argument("--self-check", action="store_true")
    modes.add_argument("--audit", action="store_true")
    modes.add_argument("--release-mode", action="store_true")
    modes.add_argument("--base-sha")
    parser.add_argument("--full", action="store_true",
                        help="Disable per-blob scan reuse across --base-sha, candidate and main")
    parser.add_argument("--dev-sha")
    parser.add_argument("--main-sha")
    parser.add_argument("--main-ref")
    parser.add_argument("--candidate-tree", help="Git tree (default for --base-sha is the local worktree)")
    args = parser.parse_args()
    if args.release_mode and not (args.dev_sha and args.main_sha):
        parser.error("release requires both --dev-sha and --main-sha")
    try:
        run(args)
    except (ValueError, KeyError, SyntaxError, TypeError, IndexError) as exc:
        sys.exit(f"file-size gate: {exc}")
