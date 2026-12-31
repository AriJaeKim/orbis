# Set up Orbis with an AI assistant

For a current native installation, follow [Set up Orbis](../../SETUP.md) and the
[assistant instructions](../../../AGENTS.md). Check the installation with
`fw-daemon --status --json` and `fleet-watch doctor --json`.

## Legacy feature workflow

The [archived workflow](../../FEATURE_WORKFLOW.md) requires a legacy checkout
containing `tools/feature_lane_setup.py` and `tools/feature_lane.py`. The
current native distribution omits both scripts.

Use Orbis when two approved features can advance independently but share a quota, a repository or a verification queue. For example, one worker can update a usage report while another fixes an unrelated queue reader. Each gets its own spec, worktree, PR and reviewer. The lane can admit both and stop a third writer that claims the same file. For a single obvious edit, ordinary Git and CI take less setup.

### Copy this prompt

Open the legacy checkout and paste this prompt into the assistant that will operate the lane.

```text
First verify that this legacy checkout contains tools/feature_lane_setup.py and tools/feature_lane.py. If either is missing, stop before enrollment and use docs/SETUP.md for current native installation instructions.

Set up one Orbis feature lane for this repository on this host. Follow the archived docs/FEATURE_WORKFLOW.md in the legacy checkout for enrollment and rollback.

1. Identify the private repository, target branch, provider account, required quota windows and independent review seats. Pick terminal enrollment for read-only work or independent review. For code-writing workers, identify the actual T3 coordinator. Use installed subscription accounts and existing repository permissions. Preserve provider-specific burn settings.
2. Run the installer and its JSON health check. Preview enrollment. Record the active Git SHA, config backups and hashes, and the chosen route. For terminal use, apply a separate CLI policy sharing the same ledger. For T3, apply the tagged pilot lane, record its rollback command and reload the driver if required. Bring native trust prompts to the account owner.
3. On the terminal route, enroll a read-only question, run it once and inspect its saved answer, session, model and usage. Replay the key and verify the refusal. On T3, verify that an unprepared request is denied, then send one approved native probe and match its child ID and executed model. Replay its ticket and verify one child. Reconcile a lost response before retrying.
4. Register two disjoint feature specs, then deliberately overlap one path. Verify the independent work can proceed and the collision is held. Preserve a named stop across handback. Require fast tests and documentation impact before independent review, followed by full CORE and any required GUI receipts at the matching head, base and merge candidate.
5. Report which checks passed, the running commit and profile, the evidence and the rollback command. Repair recoverable failures and rerun the real check. If a driver or receipt is unavailable, keep that lane held and name the missing evidence.
6. For unattended terminal work, preview recover-cli on the enrolled ledger. In a disposable lane, interrupt the coordinator after the worker records its result. Start a fresh recovery process and verify that it completes the original request once, preserves holds and leaves uncertain deliveries reserved. Use the reviewed recovery command in the existing host supervisor for continuous operation.
7. When the operator authorizes an unattended read-only outcome, bind its enrolled version and digest with queue-cli, then preview intake-cli. In a disposable lane, verify that a held first job allows an independent second job to advance, two simultaneous ticks launch one worker, and changing the spec requires fresh authorization. Run the reviewed intake command under the existing host supervisor for approved jobs.
```

Passing these checks establishes operational readiness for the legacy lane. Measure savings separately with 12 matched pairs and include setup, reviews and rework. Use accepted features per quota point and tokens excluding cache reads per accepted feature. [Archived workflow commands](../../FEATURE_WORKFLOW.md) · [Current native installation](../../SETUP.md)
