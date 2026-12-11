# Worktree hygiene

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/WORKTREE_HYGIENE.md)

Run from the Fleet Watch checkout.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/WORKTREE_HYGIENE.md#L5)

Configure `workflow_rules.worktree_hygiene` in the existing usage-ledger configuration. `--skill-dir` selects the skill directory when needed. `roots` starts empty. Give each root a canonical, absolute local `path` and a `kind` of `worktree`, `receipt`, or `temp`. Roots must be disjoint and outside Documents. `--roots` selects exact configured roots. The tool examines each root's immediate child directories.

- **Worktree** candidates must be clean linked worktrees registered in the configured gate repository. Their private Git directory must point back to the checkout. Unexpected ignored files and index flags that hide changes keep the checkout. Its head must be contained in the configured remote base using local remote refs, and its collab ownership record must show release to anyone with nobody still open.
- **Receipt** candidates are directories with at least one report matching `receipt_patterns`. Every matching report must be a valid terminal receipt for a clean checkout. Gate-generated `.gate.json` sidecars do not count as reports.
- **Temp** candidates must match one of the configured `scratch_prefixes`.

The newest file or directory in a candidate must be at least `min_age_hours` old. Configure at least one lock suffix. Lock markers, live gate work, queue references, and unreadable gate state protect candidates. An outstanding runner lease or cancellation continues to protect the checkout after the owner process exits. A symlink, junction, other reparse point, or filesystem boundary protects its entire candidate directory.

The Git registry also protects scratch and receipt directories that overlap a checkout with a missing marker. Gate reservations protect a directory and its contents, including when a gate uses a different path to reach them. Windows verifies the redirected Documents folder before considering a root.

For a linked checkout, scan compares the index and working files with the committed blobs. Paths that need an external Git filter or unsupported conversion protect the checkout. The optional `.collab/PROTOCOL.md` must match the copy bundled with the ownership writer byte for byte. A private Git lock or pending operation also protects the checkout.

Scan keeps any existing `.fw-retiring-` directory for inspection.

Windows and POSIX support scan and dry-run only. Both report eligibility and sum the logical sizes of regular files. On Windows, file metadata such as extended attributes can change even while deletion handles are held. If you pass `prune --apply`, the report gives the platform reason and shows zero removals, even with `enabled: true`. JSON reports the reason in `apply_blocked_reason` and sets `applied` to false.
