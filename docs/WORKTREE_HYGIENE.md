# Worktree hygiene

## Self-healing build cleanup

The native daemon can reclaim stale linked checkouts and Cargo outputs across repositories.
It starts disabled with no roots. The primary daemon checks every 15 seconds for a due sweep
or a transition into low disk space. A persistent low reading does not cause a scan on every
poll. Scheduled sweeps continue at the configured interval.

### Preview and enable

Use `fleet-watch ops hygiene-status`, `fleet-watch ops hygiene-config --body JSON`
and `fleet-watch ops hygiene-run --body JSON` to call the routes with the local bearer.
For example, preview all roots from a shell with single-quoted arguments.

```sh
fleet-watch ops hygiene-run --body '{"dry_run":true,"scope":"all","reason":"review"}'
```

Supply absolute, disjoint parent directories outside Documents. For example, configure
one directory per repository below `.t3/worktrees` and a separate `agent-wt` directory.
Only immediate child checkouts are candidates. Use trusted, disposable agent pools.

1. Send `PATCH /v1/hygiene/config` with the settings below, replacing the example paths.
   The daemon persists partial changes atomically in `build_hygiene.json`.
2. Send `POST /v1/hygiene/run` with
   `{"dry_run":true,"scope":"all","reason":"review"}`. The daemon acquires the
   hygiene lock, spawns a background sweep worker, and returns an immediate HTTP 200
   receipt `{"accepted":true,"run_id":"...","reason":"...","dry_run":true,"status_url":"/v1/hygiene/status"}`.
   Poll `GET /v1/hygiene/status` until `last_report.run_id` matches the receipt's
   `run_id`, then review `candidates` and `skipped` (or `error` on failure) before
   enabling deletion. Scope also accepts `worktrees` or `targets`.
3. Send `PATCH /v1/hygiene/config` with `{"enabled":true}` to allow automatic
   and manual removal. The first sweep can start on the next poll. For a manual sweep,
   repeat the run request with `dry_run` set to `false` and poll `status_url` for
   the matching `run_id`.
4. Read `GET /v1/hygiene/status` for the configuration, lowest free space in GiB,
   last report, ESTOP and next scheduled sweep (Unix seconds). The report includes
   `run_id` (for manual runs), `budget_exhausted`, `next_root`, `child_cursors`,
   `last_full_sweep`, `last_attempt`, `error` (when a background run fails), free
   bytes before and after, logical bytes removed, removed paths and reasons for skips.
   Exhausted sweeps persist root and per-root child cursors so later sweeps advance
   past earlier entries instead of starving the tail, and back off scheduled retries
   from `last_attempt` using `interval_minutes`.
   The status response lists unavailable roots in `root_errors` and samples the remaining
   volumes. Invalid roots block sweeps until the paths or configuration are repaired.
   Check `partially_removed` for incomplete removals before retrying.
   Unknown disk readings are null. Concurrent writes and filesystem compression can
   make the free-space change differ from the logical total.

```json
{
  "enabled": false,
  "roots": ["/srv/agents/.t3/worktrees/project", "/srv/agents/agent-wt"],
  "excluded_dirs": [],
  "interval_minutes": 60,
  "worktree_min_age_minutes": 60,
  "target_min_age_minutes": 30,
  "min_free_gb": 30,
  "low_disk_target_min_age_minutes": 10
}
```

These defaults allow cleanup only after at least 10 idle minutes, even under disk pressure.
All three minimum ages must be at least 10 minutes. Pressure shortens only the target age on the affected
volume. ESTOP blocks runs, including previews. An overlapping request returns 409.
Disable future deletion with `{"enabled":false}`. Rebuild removed outputs with Cargo.
Git retains the branch, so a removed checkout can be recreated with `git worktree add`.

### Eligibility

- The newest file or directory controls age. Any symlink, junction, reparse point,
  unreadable entry or prohibited path component protects the candidate. The exclusions
  always include Documents (regardless of case) plus any operator-configured names in
  `excluded_dirs` or `ORBIS_HYGIENE_EXCLUDED_DIRS`.
- Only linked Git worktrees with a matching registration qualify. The service skips
  detached heads, main, master, dev and staging, pending operations, lock markers,
  hidden index entries and dirty or ignored files. HEAD must be reachable from an
  existing local origin tracking ref for a protected branch. Refresh those refs in
  your normal workflow. Cleanup never fetches or prunes. Git removes only the selected
  checkout without force. Changes to its Git HEAD, index or HEAD reflog restart the
  idle period. Windows also checks whether the checkout can be renamed and restored.
  Verification and removal requests reserve the checkout during their work.
- Target cleanup is independent of checkout removal. It examines only `rust/target`
  and `desktop/src-tauri/target` beside a Cargo manifest, requires recognizable Cargo
  output and checks profile locks. The pool child must be the owning Git checkout.
  A missing Git marker, nested repository, tracked output or missing ignore rule blocks
  cleanup. Windows also checks for busy executable files and DLLs. The daemon verifies
  directory identity and reacquires locks after renaming. Reserve sibling names of the
  form `.orbis-retiring-` followed by 32 hexadecimal digits for interrupted cleanup.
  Later sweeps retry them while Cargo markers remain, or remove them cleanly when
  only empty subdirectories remain after final Cargo marker removal. If a partial
  cleanup removed the markers while regular files remain, the daemon skips the
  directory for manual inspection.

### Environment overrides

- `ORBIS_HYGIENE_EXCLUDED_DIRS`: comma- or semicolon-separated directory names (case-insensitive)
  to protect in addition to `Documents` and `excluded_dirs` in `build_hygiene.json`
  (for example, `ORBIS_HYGIENE_EXCLUDED_DIRS=vault-a,private-dir`). Matching names are rejected
  as sweep roots and skipped whenever encountered as direct children or nested directories during sweeps.
- `ORBIS_HOST_CPU_CEILINGS`: comma- or semicolon-separated `hostname=pct` overrides for per-host
  planner CPU ceilings (for example, `ORBIS_HOST_CPU_CEILINGS=workstation=80,buildbox=90`).
  Hostnames match the short label before the first `.` (case-insensitive) and values are capped at `95`.

### Post-build hook

Register `fw-hook-shim --module post_build_hygiene --skill-dir DIR` for
`PostToolUse` in a supported client. In `DIR/hooks-config.json`, set both
`enabled` and `modules.post_build_hygiene.enabled` to true. The daemon must also
be enabled. The hook recognizes shell invocations of Cargo build, test, check, clippy
and run, plus Tauri build. It sends a fixed all-scope request using
`DIR/daemon/local-api.json`. Command text stays local to the hook. Requests share a
60-second cooldown and a 300 ms deadline covering configuration, input, cooldown and HTTP. An offline daemon, timeout or refusal
leaves the build result untouched. The daemon can finish a sweep after the hook exits.
Builds outside the hooked client rely on periodic cleanup.

## Archived workflow rules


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
