# Run an approved feature through Orbis

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/FEATURE_WORKFLOW.md)

Use this lane when independent workers have distinct outcomes and share a quota, repository or verification queue. One coordinator admits approved work. A named owner keeps a feature in one Git worktree and an independent reviewer checks the handback. An empty queue waits for an approved outcome. A small edit by one person can use ordinary Git and CI.

## Enroll one host

Follow [AGENTS.md](../AGENTS.md) for the headless meter installation and JSON health check. Run from a reviewed private checkout that will remain available. Both routes need Python, Git, an authenticated GitHub CLI for PR inventory, and an enrolled provider account. Choose a terminal worker for a read-only task or independent review. Choose the T3 route for a worker that will change code. The private review channel and maintainer gate queue supply release evidence.

### Run a terminal worker

Install the provider's subscription CLI and sign in on the runner. Give the terminal route its own policy file and the same private state directory and installed meter as any native route for this repository. This shares holds, claims and limits. Keep the policy and its state writable only by the operator and trusted system administrators.

<pre>python -I -B -X utf8 tools/feature_lane_setup.py --scope cli --policy CLI_POLICY --skill-dir SKILL_DIR --state-dir STATE_DIR --repo OWNER/REPO --target main --agent-login GITHUB_LOGIN --reviewer SEAT --bind anthropic=LOCAL_VERIFIED_ACCOUNT</pre>

Inspect the preview and repeat with <code>--apply</code>. In the feature spec below, set <code>kind</code> to <code>read_only_task</code> and give the worker a question it can answer from the pinned checkout.

<pre>python -I -B -X utf8 tools/feature_lane.py --policy CLI_POLICY enroll SPEC.json
python -I -B -X utf8 tools/feature_lane.py --policy CLI_POLICY run-cli FEATURE OWNER WORKTREE anthropic MODEL --request-id fw.FEATURE.UNIQUE
python -I -B -X utf8 tools/feature_lane.py --policy CLI_POLICY cli-receipt fw.FEATURE.UNIQUE</pre>

`cli-receipt` reads the last committed attempt and its evidence together. It can read a receipt while a writer is recording the next state. If it reports `CLI receipt store unavailable`, restore access to the enrolled database and look up the original key again. Delivery remains unknown until its receipt can be read.

For a coordinator status check, run `cli-receipt REQUEST_ID --summary`. The request shows the requested and admitted models. The result shows the recorded worker model, evidence, delivery and process status when available. A pending receipt has `result: null`. The top-level `ok` reports whether the receipt lookup succeeded. Use the full receipt for the answer and token counts.

The receipt records the provider session, observed model, available token counts and answer. A second use of the same request ID is refused. After a lost terminal reply, inspect the original receipt. If it contains a completed provider result, <code>finish-cli REQUEST_ID</code> can complete local bookkeeping without another generation. If the worker failed, the receipt preserves whether provider delivery is known. A read-only failure with verified local process-tree termination releases its slot as <code>cli_failed</code>. The original key remains spent. A crash or uncertainty about the running process keeps the reservation. Inspect <code>cli-receipt</code> before using <code>finish-cli</code> to reconcile a saved result. Use <code>--role verifier</code> with an enrolled independent seat and a clean checkout of the writer's preflight head for review. Record its verdict on that head before merge.

The Claude terminal worker requires a single matching model in the provider's usage record. The Gemini terminal route holds before reservation with `gemini_cli_quota_identity_unverified`. The installed collector measures Antigravity. A separate Gemini CLI login needs its own verified account and quota source. The installed Codex CLI reports the selected model without an executed-model receipt, so this route holds Codex before launch. Native T3 can supply a Codex execution receipt. The terminal route needs neither a desktop nor T3 hooks.

### Start approved read-only work unattended

Use this when a read-only task may start later under its named owner, for example when its dependency closes or quota becomes available. Enroll the `read_only_task` spec first. Check its outcome, owner, branch and base. Supply the version and `spec_sha256` returned by enrollment to authorize that revision on its absolute checkout and the chosen first-party Claude subscription model.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/FEATURE_WORKFLOW.md#L33)

The board lives in the feature ledger. Repeating an identical authorization returns the original request ID. Changing the spec requires authorizing the new version. The existing checkout, provider-account label and requested model belong to that approval. Provider pacing may select its permitted cheaper model. The first-party Claude account label is operator-attested. The normal worker still requires an executed-model receipt.

The preview shows candidates, holds, ownership conflicts and any unresolved attempt. Each applying tick can start one worker. It checks quota, account, checkout, remote PR inventory and resource ownership again through the same admission used by manual dispatch. A named feature hold blocks new work; other independent jobs can advance. A clean pre-admission denial leaves the job queued. Once a ticket exists, the scheduler preserves its key. A consumed ticket with uncertain delivery stays reserved. A prepared or expired ticket needs inspection with `status FEATURE` and `decisions REQUEST_ID` before authorizing another revision. A saved successful result can finish on a later tick without sending a second request.

An existing scheduler can invoke `intake-cli --apply` once per tick. Use its `next_after` with `--after N` for the next page. The continuous watcher handles pagination and reports state changes itself. Stopping it leaves work and receipts in the ledger. Feature holds and disabling CLI enrollment take effect on subsequent admission. Existing enrolled specs, installation probes and completed jobs receive no automatic launch authorization.

### Recover terminal work unattended

A worker can finish just before its coordinator stops. Run the following from the reviewed private checkout using the enrolled terminal policy. The first command shows which requests need attention. The second runs one recovery watcher under the same OS user.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/FEATURE_WORKFLOW.md#L49)

The watcher reopens the policy and ledger once a minute. An idle scan reads one SQLite snapshot and prints a line only when the result changes. Use the existing host supervisor to capture stdout and restart this command after host or process restart. If an existing scheduler supplies the interval, call `recover-cli --apply` once per tick. Follow a non-null `next_after` with `--after N` to inspect the next page. Each page covers up to 32 outstanding CLI attempts. Stopping the watcher leaves their receipts and reservations intact.

Recovery completes a recorded success after checking its model, session, spec, checkout, head and holds. A finished verifier still needs an independent verdict. A consumed request with uncertain delivery stays reserved. Inspect that request with `cli-receipt REQUEST_ID --summary`. Top-level `ok` describes the scan. Each item has its own state and reason. Disabling CLI enrollment pauses the watcher. The approved work queue and normal dispatch admission continue to own new launches.

### Enroll a T3 coordinator

Fill each placeholder with this host's value. Repeat <code>--agent-login</code> for other agent-owned GitHub accounts and <code>--reviewer</code> for independent review seats. Enroll the actual parent T3 thread ID. On a Codex coordinator the hook resolves its native session UUID against T3's provider records. Missing or ambiguous session bindings hold the launch.

<pre>python -I -B -X utf8 tools/feature_lane_setup.py --policy POLICY --skill-dir SKILL_DIR --state-dir STATE_DIR --t3-db T3_PROJECTION_DB --repo OWNER/REPO --target main --parent PARENT_THREAD --agent-login GITHUB_LOGIN --reviewer SEAT --bind anthropic=LOCAL_VERIFIED_ACCOUNT --scope tagged</pre>

Inspect the preview and repeat with <code>--apply</code> to back up the configuration, enroll the provider and review seats, and write the policy. The result gives the backup location and hash. Keep private state outside the checkout. Use <code>--bind openai=LOCAL_VERIFIED_ACCOUNT</code> for Codex. Add <code>--weekly-only openai</code> only when its current feed explicitly advertises a weekly-only account. Provider burn mode permits spending ahead of even pace. Absolute quota caps, verification reserves, missing required meters and cooldowns still apply.

Set <code>HOST</code> to <code>claude</code> for a first-party Claude subscription, <code>codex</code> for a Codex coordinator, or <code>antigravity</code> for a T3 Antigravity coordinator. T3 can use a private Antigravity profile. Claude enrollment checks the active T3 session binding and looks for a successful user-configured pre-tool command in that session's transcript. If the preview reports missing evidence, keep the coordinator pending.

<pre>python -I -B -X utf8 tools/feature_lane_hooks.py dry-run --host HOST --policy POLICY
python -I -B -X utf8 tools/feature_lane_hooks.py install --host HOST --policy POLICY
python -I -B -X utf8 tools/feature_lane_hooks.py status --host HOST --policy POLICY</pre>

Start a fresh provider session if it loads hooks at startup. The account owner handles any native hook trust prompt. The initial tagged scope governs requests beginning with <code>fw.</code>. Antigravity requires an explicit decision. The hook allows an admitted ticket and defers out-of-scope dispatches to the host's own permission prompt and saved choices. Change to <code>--scope coordinator</code> for a dedicated FW coordinator only after proving a real denial and admitted delivery there.

## Own and dispatch a feature

Create a versioned JSON spec for one approved outcome. Use an existing feature worktree on the declared branch. Replace the base with the full commit to be tested. A worker updating a usage report could own this scope.

<pre>{
  "feature": "usage-report", "version": 1, "repo": "OWNER/REPO",
  "target": "main", "base_sha": "REPLACE_WITH_FULL_BASE_COMMIT", "branch": "work/usage-report",
  "owner": "report-worker", "outcome": "Show the observation time beside each reading.",
  "acceptance": ["A missing observation displays as unknown."],
  "dependencies": [], "holds": [], "contracts": ["usage-report-format"],
  "owned_paths": ["src/report.py", "tests/test_report.py", "docs/REPORT.md"],
  "checks": ["tests/test_report.py"], "doc_owner": "report-worker", "doc_targets": ["docs/REPORT.md"],
  "gui_required": false, "required_reviews": 1
}</pre>

Apply the repository's policy for the number of reviews and GUI verification. Include affected interface, test and documentation paths. For an internal change, an empty <code>doc_targets</code> can accompany a reason in <code>doc_impact</code> for independent review.

Native shared dispatch inherits the coordinator's workspace. Enroll a coordinator rooted at the reserved Git worktree. For a terminal review, the native child runs `git rev-parse --show-toplevel HEAD` as its final shell command in that checkout. Fleet Watch checks the host's workspace, command output and completed turn before counting the review. Fleet Watch uses a successful model response as delivery evidence and requires the checkout proof before counting a review.

For a native worker, pass its T3 instance and exact model selector to `prepare`. For example, `claudeAgent claude-opus-5-5` uses the Anthropic subscription meter, while `antigravity claude-opus-5-5` uses the separate Antigravity Claude meter. The coordinator can run on another host. Catalog membership identifies the applicable meter. Verify each coordinator and worker pair with the installation probe below before recording it as operational.

Antigravity quota can appear in the dashboard while dispatch stays on hold. The feature lane requires quota from the language server that verified the configured account. A quota reading from `agy /usage`, including a Claude reading copied into a language-server snapshot, lacks that proof. A worker using a separate sign-in also needs its account verified before enrollment.

Inspect the same quota decision as native dispatch from the terminal. The instance selects the subscription meter, including when two instances offer the same model name. For Codex, the weekly reading and the declaration of supported windows come from the same saved observation. This command creates no ticket and starts no worker.

[Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/FEATURE_WORKFLOW.md)

Use `--native-inventory` to check the whole subscription catalog in one process. It groups models by quota decision, eligible fallback, stream limit, hold reasons and retry time. A reported stream limit applies to the shared meter. The limit is `"unlimited"` by default; `feature_meter.max_streams` in config.json may set any positive cap per purpose or set it back to `"unlimited"`. On the 5-hour session window, `feature_meter.session_review_reserve_pct` (default `85.0`) holds author/writer/implementation/build dispatches with `session_review_reserve` (reserving 15% of the 5-hour window until reset) while allowing reviewer/verifier/review/blind_review/verification/critical_fix dispatches up to `session_hard_cap_pct` (`99.0`, `hard_cap`). Over pace it is `degraded_streams` (1) until the next decision after burn mode turns on or the pace clears, and 0 when held. Exit 0 means the report was produced, including when every model is held. Use `prepare` for the real launch decision and a completed receipt to verify the worker model.

[Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/FEATURE_WORKFLOW.md)

<pre>python -I -B -X utf8 tools/feature_lane.py --policy POLICY enroll SPEC.json
python -I -B -X utf8 tools/feature_lane.py --policy POLICY prepare usage-report report-worker WORKTREE anthropic MODEL
python -I -B -X utf8 tools/feature_lane.py --policy POLICY status usage-report</pre>

Call T3's native <code>delegate_task</code> with the exact returned <code>request</code>. The pre-tool handler consumes its short-lived ticket and rechecks budget and file claims. If a response is lost, reconcile the original attempt using the native task ID. Retain consumed attempts while delivery is uncertain. A new ticket can replace an expired reservation that was never sent.

<pre>python -I -B -X utf8 tools/feature_lane.py --policy POLICY reconcile ATTEMPT --task-id NATIVE_TASK_ID
python -I -B -X utf8 tools/feature_lane.py --policy POLICY decisions ATTEMPT
python -I -B -X utf8 tools/feature_lane.py --policy POLICY handback ATTEMPT FULL_HEAD</pre>

Handback runs scope, documentation, diff and selected checks from the clean worktree. Failed checks hold review. Use <code>hold FEATURE REASON</code> for a stop and <code>release FEATURE REASON</code> on authorized release. Keep the same parent PR for the outcome. At five open agent PRs, an authenticated existing feature branch can receive further work.

## Verify and close

Prepare the reviewer with <code>prepare FEATURE REVIEWER REVIEW_WORKTREE PROVIDER MODEL --role verifier</code> from a separate checkout of the writer's head. The lane checks the enrolled reviewer seat and clean pinned checkout at preparation and again at dispatch. Reconcile delivery. Record the independent private verdict with that SHA. Include a body line of the form <code>Feature usage-report v1 spec-sha256 FULL_SPEC_DIGEST</code> from the reviewed request. Use the existing maintainer queue for full CORE and any required GUI against the final candidate.

<pre>python -I -B -X utf8 tools/feature_lane.py --policy POLICY eligible WRITER_ATTEMPT PR CORE_ENTRY --reviewer REVIEW_ATTEMPT --gui-entry GUI_ENTRY
python -I -B -X utf8 tools/feature_lane.py --policy POLICY close WRITER_ATTEMPT PR CORE_ENTRY --reviewer REVIEW_ATTEMPT --gui-entry GUI_ENTRY</pre>

Repeat <code>--reviewer</code> for each required reviewer. If GitHub approvals are required, each counted reviewer needs a distinct authenticated login. Omit the GUI entry only where repository policy permits. The private merge command must wrap its final authenticated, head-pinned merge in <code>feature_merge_guard.merge_window</code>. That guard rechecks holds, receipts, the base and reviewer identity while serializing changes to the feature. Close checks the landed head, base and tree against that evidence.

### Continue after a request for changes

Record the independent request for changes against H1 and the feature spec. Finish each delivered review and reconcile any outstanding review tickets before preparing the continuation. Use the same spec owner and writer worktree, with a clean checkout at H1. Substitute the actual values for the placeholders below.

<pre>python -I -B -X utf8 tools/feature_lane.py --policy POLICY finish-review H1_REVIEW_ATTEMPT
python -I -B -X utf8 tools/feature_lane.py --policy POLICY prepare FEATURE WRITER WRITER_WORKTREE PROVIDER MODEL --parent WRITER_PARENT --replaces H1_WRITER_ATTEMPT --request-id fw.FEATURE.rework2</pre>

Pass the returned `request` unchanged to the native `delegate_task` tool from `WRITER_PARENT`. Preparation leaves H1 reserved. Successful hook consumption transfers the reservation to the new ticket after rechecking quota, holds, review activity and the clean H1 checkout. If an unused ticket expires, prepare again with a fresh request ID. If consumption occurred and delivery is uncertain, reconcile that ticket. Use `abandon-delivery` only with verified rejection before child creation. A successful abandonment restores the H1 reservation.

The new child addresses the review, commits H2 and runs `git rev-parse --show-toplevel HEAD` as its final shell command in the reserved checkout. Use the new task ID and ticket for handback. H1's terminal receipt stays in the journal.

<pre>python -I -B -X utf8 tools/feature_lane.py --policy POLICY reconcile fw.FEATURE.rework2 --task-id H2_NATIVE_TASK_ID
python -I -B -X utf8 tools/feature_lane.py --policy POLICY handback fw.FEATURE.rework2 H2
python -I -B -X utf8 tools/feature_lane.py --policy POLICY prepare FEATURE REVIEWER REVIEW_WORKTREE PROVIDER MODEL --role verifier --parent REVIEW_PARENT</pre>

Use a separate clean review checkout at H2. The same independent reviewer may review H2. Dispatch the returned review request from `REVIEW_PARENT`, reconcile its new task and record an H2 verdict with the spec marker. Update the existing PR to H2 and use the current H2 CORE and required GUI receipts.

<pre>python -I -B -X utf8 tools/feature_lane.py --policy POLICY reconcile H2_REVIEW_ATTEMPT --task-id H2_REVIEW_NATIVE_TASK_ID
python -I -B -X utf8 tools/feature_lane.py --policy POLICY finish-review H2_REVIEW_ATTEMPT
python -I -B -X utf8 tools/feature_lane.py --policy POLICY eligible fw.FEATURE.rework2 PR H2_CORE_ENTRY --reviewer H2_REVIEW_ATTEMPT</pre>

For an asynchronous launch, use <code>reconcile ATTEMPT --task-id NATIVE_TASK_ID</code> after the provider turn becomes visible. Antigravity's post-hook can omit the tool response. If T3 proves a rejection before child creation, <code>abandon-delivery ATTEMPT</code> releases the reservation. For offline reconciliation add <code>--evidence NATIVE_DATABASE_COPY --attestation ATTEMPT:SHA256</code>. A timeout or missing receipt leaves the original reservation held. Use <code>retire-attempt ATTEMPT</code> after the native host records a terminal writer task. Resolve other active attempts first. A dispatch observed after the fact stays fenced and cannot produce review or writer credit without prior admission. Retirement preserves the evidence and releases the local reservations. Enroll a higher spec version to continue, with the new base commit if needed. Open PRs still count toward the remote cap.

## Prove the host and roll back

Send a harmless held request through the actual native driver. Verify a hook denial, a local refusal record and absence of a child. Enroll a read-only spec with <code>"kind":"installation_probe"</code> on an unpublished <code>fw-smoke/</code> branch. Send its prepared request through the same driver and match the native task ID and model. Replay its ticket and verify denial. After the child completes, run <code>finish-probe ATTEMPT</code>. This requires the original clean commit and a completed native receipt. The probe releases its reservation and is excluded from feature throughput. Also exercise disjoint features, an overlapping path or contract, stale usage and a moved review head.

To withdraw the pilot, run <code>python -I -B -X utf8 tools/feature_lane_hooks.py rollback --host HOST</code> with the installation state directory. Inspect <code>status --host HOST</code>. Preserve the ledger and outstanding deliveries. Restore the enrollment-owned settings from the recorded backup after checking for later operator changes. The account owner's burn setting has a separate history.

Readiness and cost are separate measurements. Compare 12 matched pairs using accepted features per provider quota point and tokens excluding cache reads per accepted feature, with identical acceptance checks. Include setup, failed attempts, review and rework. [Copyable AI setup prompt](archive/legacy-python/AI_WORKFLOW_SETUP.md)
