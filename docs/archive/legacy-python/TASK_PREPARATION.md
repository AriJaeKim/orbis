# Preparing tasks

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/TASK_PREPARATION.md)

Task list opens on the editable work-queue Board (see `QUEUE_BOARD.md`), then the
original read-only Work Queue and a separate Local task drafts tab. Opening or
refreshing the read-only or drafts tab creates no tasks or database files.
Drafts do not enter the authoritative Work Queue, accepted-owner record or any
assistant session. Assistant interaction is not connected. The initial local question
is a preparation prompt, not a response from an assistant. Questions can be
added, answered, marked required or removed locally.

Record a title, outcome, scope, completion criteria, constraints/approval gates,
preferred assistant and any dependencies. Assistant preference is not assignment.
Save draft persists this preparation locally. New / Reload selected / closing
the window asks before discarding unsaved edits. Navigation retains the open
editor. Refresh updates the saved list without replacing unsaved text.

On Estimate, read the three references (choose their folder in Work Queue first),
then enter a provisional active-work range in whole minutes and assumptions.
Calendar timing and waiting assumptions are separate; empty means unknown.
These estimates are user-entered, not generated or accepted by an assistant.
Confirm estimate records it for this scope/reference version. Edited but
unconfirmed estimate inputs must be confirmed or cleared before saving.
They remain in the editor across scope edits and reference reads, but remain
unconfirmed for the revised scope. Previously confirmed estimates are invalidated.
Text above 100,000 characters per field is retained with a validation error;
correct it or explicitly discard it. Save/review/handoff cannot use an older
valid model while invalid text remains. New, Reload, Restore and Close still
offer explicit discard. Loading another draft clears the previous undo history.

Required unanswered questions, missing core details, unavailable reference
snapshots and missing estimates block review. Scope, criteria, dependencies,
question/answer, constraint, preference or reference-identity changes clear the
estimate and local review. A same-version reference reread only updates freshness.
Review draft on Readiness rereads references before marking the current local revision reviewed.
This local mark does not grant permissions, release approval gates or verify
ownership/dependencies. Review decisions still belong to the user/recipient.

Prepare manual handoff rereads references again; changed or unavailable sources
require new estimation/review. Its inert text includes scope, answers, estimate
assumptions, approval gates and each reference path, SHA-256 and read time. Copy
handoff text copies only that prepared snapshot. References can change after its
read; the recipient must recheck before work. No preparing, copying, saving or
reviewing action delivers a request, claims acceptance, starts a queue, executes
commands or changes reference files. Unsaved handoff text is regenerated from
the draft; the clipboard itself is not an execution record.

## Storage and recovery

The store is `task-drafts.sqlite3` beside Fleet Watch's GUI state file, normally in the
user's app-data `claude-usage-watch/gui` directory. It is separate from references,
the install and provider settings. `App(draft_path=...)` / `ctx.draft_path` is an
injection seam for disposable tests, not a reference-editor control. Demo mode
does not read or save drafts/references. Draft text is local plaintext; do not
use it as a credential store.

Reads use SQLite read-only mode and never initialize missing stores. Explicit
Save creates schema 1. Transactions atomically save the draft and previous saved
version; SQLite rollback protects an interrupted transaction. Each save/restore
checks the expected per-draft version, so another Fleet Watch writer cannot silently
overwrite a newer revision. A conflict keeps unsaved editor text. Reload selected
explicitly reloads disk after a discard prompt; no automatic merge is attempted.
This does not promise protection against arbitrary external replacement/editing
of database files by noncooperating programs.
An unchanged save preserves its version and recovery copy. A failed first save
may leave a pristine, empty version-zero SQLite file: reads display an empty
list without modifying it, and the next explicit new save initializes it inside
the transaction. Foreign objects, application identifiers, schema history and
data/free pages are rejected, not treated as an empty draft store.

Restore previous creates a new saved revision from the prior saved content and
retains the replaced version as the next recovery copy. It clears estimate/review.
Missing storage is empty; inaccessible, corrupt/truncated, malformed payload and
unknown/newer schemas are errors and are never silently reset. A read can also
fail when a crash leaves a hot SQLite rollback journal. Reads do not switch to
write mode to replay it. Keep the database and its `-journal` sidecar together;
preserve/copy both before any external recovery and do not delete either to clear
an error. An explicit Save may let SQLite recover the interrupted transaction,
then applies the usual schema and version checks. If the draft is not available
in the editor, recovery requires an external, separately chosen recovery step;
the UI offers no destructive reset or automatic write-enabled read fallback.
Unsaved edits survive navigation and failed saves, but not process crashes;
save explicitly to make them recoverable. Only one prior saved version is retained.

## Verification

- Data: `python -B -m unittest discover -s tests -p test_task_drafts.py -v`
- Windows private desktop: [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/TASK_PREPARATION.md#L87)
- Existing references: same commands using `test_reference_views.py` / `test_references.py`.
- Aggregate: `python -B -m unittest discover -s tests` (GUI suites are separate).

Fixtures cover readiness/invalidation, read freshness, no transport/reference
writes, revision conflicts, interrupted-commit rollback, previous-version restore,
corruption/schema errors, missing vs unavailable stores, unsaved-edit guards and
demo mode. GUI tests use disposable sources/stores; never launch tests visibly.
