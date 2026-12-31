# Offline workflow replay

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/WORKFLOW_REPLAY.md)

Run from a Fleet Watch checkout with Python 3.9+ and both commits in the local Git object database.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/WORKFLOW_REPLAY.md#L5)

The command writes a portable JSON receipt to stdout. Exit 0 means the development replay passed, 1 means hold, and 2 means invalid or unavailable inputs. The controller exports tracked source from both commits, applies the pinned baseline configuration defaults on both sides, and runs each case twice per revision in independent subprocesses and scratch folders. It supplies the same fixture inputs both times. Oracle data stays in the controller.

The shipped suite contains 18 synthetic development cases. Each family has a negative case, a control, and an interleaving. They cover head movement at release or redemption, uncertain delivery with durable reservations, advisory versus exact-head blocking review, absent and expiring meter readings, owner-only approval, and intact versus missing or changed archive segments. Role and revision facts are synthetic. The replay drives real policy, physical Collab parsing and rotation, SQLite writes, audit filing and dedup, and the digest v4 and morning-review projections. The fake transport keeps attempted sends, fake deliveries and visible acknowledgments distinct. A restart step reconstructs the workflow facades over the existing case files.

## Fixture contract

`tests/fixtures/workflow_replay/` contains a versioned manifest, a policy bundle, and the cases. The loader checks whole-file hashes, canonical per-case hashes, unique case and step IDs, ordered virtual times, allowed step values, and explicit missing states. JSON arrays define the order of simultaneous inputs. Use `--suite-dir` to select another sealed development bundle with the same schema and matrix. Changing a case requires a new suite revision and new digests. The included cases are visible to developers and provide development regression evidence. Owner-approved holdouts and independent enablement review are separate and are reported as **not run**.

## Isolation and receipt

Use trusted source revisions. Each worker starts with an isolated environment and guarded filesystem and SQLite access, and blocks socket creation, subprocess starts and writes outside scratch before loading policy. Each worker probes the boundary first and fails if the code attempts a blocked effect even when the caller catches the exception. The Python guards cover application I/O and the known native lock path. They are not an OS sandbox for hostile Python or native code.

The receipt reports matched and evaluable cases against the scheduled total, deadline and hold results, safety counts and unknown coverage, both directions of the baseline comparison, and normalized trace hashes. Virtual wait is measured from the first eligible fixture event to the first matching checkpoint. Worker wall and CPU time use separate real clocks. Missing cost data stays unknown. The receipt omits raw Collab text, tokens, payloads, paths and recipient identifiers.

Each case's `wake_trace` reports newly committed Coach transitions by replay step ID. It includes
only the wake kind, state and reason. A revision without a trace reader reports null. Repeated
runs check this history for determinism alongside the existing behavioral oracle. These checkpoints
observe the scripted fake transport and the scratch SQLite store.

The report identifies excluded surfaces, including base movement with full receipts, late-ack reconciliation, generation stop, true in-case process restart, archive overlap, implementation wakes, and explicit blocker resolution. This receipt covers offline replay only. A live deployment check, PR gate, review and enablement approval each require separate evidence.

## Workflow audit

Run [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/WORKFLOW_REPLAY.md#L32) from the checkout to preview
audit findings without writing state or posting. Configure the opt-in watchdogs under
`workflow_rules.audit.detectors`. Both default to disabled. With audit posting enabled and a route
configured under `workflow_rules.audit.routing`, each sends a keyed `NOTE` with qualifier `WARNING`.

- `coach_rubric_held` reports a stored enforced hold once for the current lesson revision, including a
  proposal held before a verified event. Missing store evidence is reported as unavailable.
- `mai_dot_idle` looks for an open Mai Dot pool below its effective target with eligible work on observations
  at least `after_minutes` apart (default 20). Set `backlog_path` to an absolute local Markdown file with one
  To-Do heading. An eligible row under it is
  `- **Task title** · owner: none · state: To-Do · blocker: none · ready-for-dot: TASK-ID`.
  Use a unique stable task ID. The watchdog alerts once per idle episode and suppresses the alert when a
  roster request is already awaiting a reply. Unavailable capacity or backlog evidence is reported separately.

The `false_pass` detector checks labeled head and merge SHAs against their respective receipt fields.
SHAs labeled `Tested base` or `base` must match the sidecar's `tested_base` field. An unlabeled SHA
can match the bound head or merge. In a rollup with a PASS paragraph for each PR, it uses
the paragraph that names the receipt and PR, plus shared context. The `slow_review` detector skips standalone
gate-result READY entries and PRs with a recognized merge notice for the same repository. A gate-result
READY that also requests review stays reviewable.

### Resolve findings

From the checkout, list open findings with [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/WORKFLOW_REPLAY.md#L55).
Use the same script to resolve selected findings:

```text
resolve <id> [<id> ...] [--note TEXT] [--json]
resolve --stale [--older-than-hours HOURS] [--detector NAME] [--owner AGENT] [--note TEXT] [--dry-run] [--json]
```

Resolution by ID is atomic. If any ID is unknown or already closed, the entire batch is refused.
IDs are case-insensitive and duplicates count once.

`--stale` resolves open findings whose evidence anchor is strictly older than the cutoff.
The default cutoff is `workflow_rules.audit.since_hours`. Detector and owner filters match exactly.
Findings without an evidence anchor, including live-state findings, are skipped. Use `--dry-run`
to preview the matching findings without changing audit state.
