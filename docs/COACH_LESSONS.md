# Coach lessons (L2.5)

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md)

Agents propose short workflow lessons. A blind verifier on another provider checks them. A verified lesson that
passes every rule (additive, low-risk, unprotected workflow nodes, pinned cross-provider identities, fresh evidence)
becomes active (L3); anything else is rejected as `ineligible` (fail closed). There is no L2 owner-approval tier any
more: `l2_pending` and `approved` survive only in history, and `migrate-l2` moves legacy approved lessons to active
(see Removed L2 tier). Code: [coach_lessons.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L7). Settings: `workflow_rules.coach` in
[config.example.json](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L8), overridden by the skill folder's `config.json`.

## Switches

| Setting | Default | Effect |
| --- | --- | --- |
| `mode` | `off` | `off`: every write is refused, the overlay is empty, consumers ignore the store. `shadow`: lessons are verified and classified, but L3 ones stay `verified` with a `shadow_would_activate` event. `on`: full behaviour. |
| `mcp_tools_enabled` | `false` | Shows the `lesson_*` tools in `collab_mcp.py`, only while `mode` is not `off`. |
| `record_hits_enabled` | `false` | Records cited lesson IDs after successful MCP `collab_post` appends while Coach is in `on` mode. |
| `rubric_mode` | `enforce` | The blind verifier rubric (see Verifier rubric). `off`: any rubric is ignored and nothing new is stored, but enforced holds already stored still apply. `observe`: rubrics are checked and recorded, routing is unchanged. `enforce`: verify and `promote-shadow` route a revision only when all five checks pass. |
| `rubric.re_review` | `true` | An unknown-only hold on a wake proposal may get a guarded manual re-review: a pinned manual `lesson_verify` in `enforce` mode, with a fresh rubric and a recorded wake origin. `false`: only a rejection (or a supersede, below) ends a held revision, and the workflow audit never reports a hold as recoverable. |
| `rubric.max_proposed_holds` | `3` | Caps the stored holds one proposed revision may collect (1 to 512): the initial hold plus `max_proposed_holds - 1` re-reviews. |
| `rubric.amend_held` | `true` | A pinned proposer may supersede its own proposed lesson that the rubric holds with an amended proposal (see Amending a held lesson). `false`: a held lesson can only be rejected. |
| `rubric.descendant_receipt` | `true` | A `counterexamples` pass (and the `lesson_propose` `check_only` preview) may cite a passing bound gate receipt on a later head of the wake's PR: the sidecar names the same PR and its full `pr_head` descends from the wake head in local Git (see Tested scenario). `false`: only the exact wake head matches. |
| `rubric.max_supersedes` | `3` | Caps the supersedes in one chain (1 to 64): an amendment that would make a held lesson's supersede chain longer is refused, so a proposer cannot re-roll held drafts without end. |
| `lesson_match.enabled` | `true` | Turns `lesson_match` (CLI `match`, MCP `lesson_match`) on: it returns the live lessons that match a prompt and a bounded injection block. `false`: an empty match with the reason, no error. `lesson_search`, `edges` and the `near_duplicates` advisory are not switched by it (see Search and match). |
| `lesson_match.limit` | `5` | The most lessons a match or search returns when the caller names none (1 to 50; a search may ask for up to 200). |
| `lesson_match.max_chars` | `2000` | The most characters in the injection block (1 to 20000). |
| `lesson_match.near_duplicates` | `3` | The most similar lessons `propose` lists as `near_duplicates` (0 to 20; 0 turns the list off). |
| `lesson_match.near_duplicate_similarity` | `0.6` | The keyword overlap (Jaccard, above 0 and at most 1) that counts as similar. |
| `intake.gate_head_admission` | `true` | The intake admits the PR head of a channel Gate PASS entry only when `coach_loop`'s gate-head reader binds it to the gate receipt. `false` skips that admission: the reader is never built and only `head_types` entries record heads (see Intake). |
| `intake.require_pr_scope_in_enforce` | `true` | While `rubric_mode` is `enforce`, a propose wake requires a PR and a corroborated full head. Intake reports missing scope as `scope_hold`. See Intake for how to supply the missing evidence. |

Set them with [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L31) and `--set-mcp-tools on|off`;
`--set-confirm-id on|off` sets `confirm_id_enabled` (default off, see Removed L2 tier); `--set-recent-l3 on|off` sets
`recent_l3_enabled` (default on, see Digest); `--set-rubric off|observe|enforce` sets `rubric_mode`;
`--set-rubric-re-review on|off`, `--set-rubric-max-holds N`, `--set-rubric-amend-held on|off` and
`--set-rubric-max-supersedes N` set the `rubric` keys; `--set-lesson-match on|off` sets `lesson_match.enabled`. [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L35) sets `intake.gate_head_admission`;
`--set-require-pr-scope on|off` sets `intake.require_pr_scope_in_enforce`.
The shipped config also leaves `verifiers` and `providers` empty, so nothing can be verified until the live
config names them.

## Store

`<store_dir>/<store_file>` (default `~/.fleet-watch/lessons/lessons.sqlite3`) is SQLite in WAL mode. Triggers
protect the append-only `events` table, and state is rebuilt by replaying the events. Writes take
`BEGIN IMMEDIATE` and wait up to `busy_timeout_ms`. The folder must be private to the user: it is created that
way and checked before every open. Reads never create it. The store file and any `-wal`/`-shm` sidecar must be
private regular files (no symlink or reparse point), checked before every open; reads open it read-only
(`mode=ro`).

Schema version 1 adds an immutable `lesson_origins` index. An unversioned lesson store upgrades in its first
successful write transaction without inferring any historical origin bindings. The private consumer commits
each binding with its proposal event. Repeating an origin and draft returns the same lesson ID, including
after retirement or rollback. A different draft for that origin is held for review.

Replay is validated, and so is every write, by the same check: ids rise, each lesson's `seq` goes up by one,
lesson ids are issued in order, every move is legal and every payload has its exact shape. A lesson only
reaches `active` after a `classified` event at L3 with a pinned proposer and a pinned verifier. Any failure raises
`CorruptLog` and nothing is read or written: the store never guesses state from a damaged history.

## Lifecycle

`proposed -> verified -> active (L3) | rejected (ineligible)`. A proposal can also go
`proposed -> rejected` (unsupported, duplicate, or superseded while held by the rubric), and
`active -> retired | rolled_back`. Legacy history only (replay reads it; nothing writes it now):
`verified -> l2_pending -> approved | rejected`, `approved -> retired | rolled_back | active` (`migrate-l2`).
`TRANSITIONS` in the code is the only table; an illegal move raises.

- **Propose.** Fields are `claim`, `category`, `op`, `node_ids` and `evidence` (`collab` index, `receipt`
  .json path, `pr_sha` `[PR@]sha`). Secrets are refused. A second proposal with the same claim key (lower case,
  no punctuation, collapsed spaces) in the same category is refused, and the refusal names the existing id.
  `pr_sha` hashes are stored lower case. A retry from the same origin that says the same thing (same claim key,
  category, op, node set and evidence set, whatever the order, case or collab index spelling) returns the stored
  lesson unchanged; a retry that differs is an origin conflict.
- **Verify.** The verdict is `{supported, generalizable, duplicates, conflicts, class, note}`. The verifier must
  not be the proposer and must be listed in `verifiers`. Both providers must be known and must differ.
  `duplicates` must name other lessons that still hold their claim key; any other id (missing, the lesson itself,
  rejected, retired) refuses the call and writes nothing. A wake-driven verify rechecks the candidate's origin at
  the verify commit: if the PR has a newer head than the evidence, the Collab channel was rewritten, or the source
  changed after release, the lesson is rejected as ineligible instead of becoming active.
- **Activation parity.** Every path that can activate an L3 lesson gets the wake's checks
  (`coach_loop.activation_guard`): a verify wake, a manual pinned `lesson_verify` with no wake, and
  `promote-shadow`. Each must pass the policy fence (an owner-controlled local `config.json`, rechecked unchanged
  just before the commit; otherwise the call is refused and nothing is written), and each rechecks the lesson's
  evidence origin against the intake store under the intake lock (taken before the lesson store's, as a wake
  does). Only a propose wake's (pinned) origin is rechecked; the consumer's unpinned origin is not, since that
  lesson can never be L3. A wake origin is ineligible when it is stale, when there is no intake store to recheck it
  against, when the store has no propose wake on record for it (a consumer-only store has no wake table), or
  when an API caller verifies or promotes it without an origin check. The guard holds the intake lock with a
  read-only transaction it always rolls back, so a deadline that runs out after the lesson commit cannot turn a
  durable activation into an error. Eligibility (pinned proposer and
  verifier, cross-provider, and the proposer's provider still the one recorded at proposal) is checked on every
  path. Dispatch-only checks (the loop's dispatch switch, stop generation and wake targets) stay with the wake.
- **Provenance.** Only a pinned collab MCP server (`--agent PREFIX`) is an authenticated identity, so
  `lesson_propose` and `lesson_verify` need one. The CLI's `propose` is recorded as self-declared, and such a
  lesson can never be L3: a pinned verify rejects it as ineligible. The CLI's `verify` (a self-declared verdict)
  is refused and writes nothing; it can neither activate nor end a lesson. Unknown `lesson_*` argument names are
  refused without being echoed.
- **Classify (fail closed: default ineligible).** A lesson is L3 only when all of these hold:
  - the category is in `l3_categories`
  - the op is in `additive_ops` (`annotate`, `add_check_step`)
  - no deny word match (`deny_words`, plus each `deny_words_baseline` word not already listed) in the claim, category, op or node ids (the verifier's note is not scanned). Text is
    NFKC-normalized, stripped of invisible format characters (Unicode `Cf`) and case-folded first. A deny word
    matches with any space, `_` or `-` between its words or none (`no-verify`, `no_verify`, `noverify`), after a
    `re`/`pre`/`un`/`non`/`auto`/`post` prefix (`redeploy`, `auto-merge`), and with common inflections of its last
    word (`merged`, `merging`, `tokens`, `approval`, `replies`, `skipped`, `deployment`), but not inside a longer
    word (`enforce` is not `force`). The relaxing verbs (`skip`, `bypass`, `disable`, `ignore`, `override`,
    `no-verify`, `force`, `without review`, `unnecessary`) ship in `deny_words_baseline`, a separate key so they
    reach an install whose `config.json` kept an older `deny_words` list (a list in `config.json` replaces the
    shipped one); override `deny_words_baseline` to drop one. `deny_allow_phrases` (default `merge commit`,
    `tested merge`, `merge tree`, `merge base`, `merge conflict`, each also plural) are cleared before matching
    unless a prefix precedes them (`auto-merge commit` still holds); an allow phrase may not be a deny word by
    itself in any spelling the matcher accepts (`noverify`, `merging`, `skipped`, `redeploy` are all refused).
  - no non-ASCII letter, mark or digit is left after normalization (a confusable such as Cyrillic `е`); the
    reason names up to five code points
  - the verifier says L3, supported, generalizable, with no conflicts
  - every target node exists, and none is `protected` (`owner` and `l2-approval` always count as protected)
  - the proposer and verifier are pinned, and the verifier and providers still pass under the current config
  - the protected-subgraph hash is unchanged by a hypothetical apply

  A missing graph, a bad graph or any error makes it ineligible. An ineligible lesson is `rejected` with
  `{"reason": "ineligible", "reasons": [...]}` (the `classified` event still records level L2 and the reasons) and
  frees its dedup key, so a corrected proposal of the same claim may follow.
- **Cap.** When `active_cap_per_category` is reached, the active lessons with the fewest hits, then the oldest,
  are retired with reason `pruned_cap`. The result lists them.
- **Undo.** Use `rollback ID`, `rollback --since TS` or `retire ID --reason R`. `retire-stale` retires lessons
  with no hit for `retire_after_days`.
- **Citation hits.** With `record_hits_enabled`, an MCP post can count hits for up to 16 distinct cited IDs
  in its header fields and body. Active and legacy approved lessons are eligible. Coach counts a normalized
  post once per lesson, scoped to the channel and author, and accepts at most one citation hit per lesson per hour
  across contexts. The store keeps a digest of each counted context. The prompt hook remains read-only.
  The `status` and `lesson_status` JSON field `active_zero_hit_review_due` counts active lessons at least
  `review_after_days` old with zero recorded hits. This diagnostic uses lesson age.
- **Leaving shadow.** After switching from `shadow` to `on`, run `promote-shadow`. It re-classifies each lesson
  that shadow mode held at `verified` against the current graph, live lessons, `verifiers` and `providers`, under
  the same activation checks as a wake (see Activation parity): L3 ones become `active`, all others are rejected
  as ineligible. A held lesson whose history is not exactly the four events shadow mode leaves (proposed,
  verified, classified, shadow_would_activate) is rejected as ineligible too.

## Verifier rubric

CS329A upgrade 2. With `rubric_mode` `observe` or `enforce`, `lesson_verify` (wake or manual) and the CLI's
`verify` file take an optional `rubric` next to the verdict. `lesson_get` adds revision and evidence fields:
`proposal_origin_sha256` for the rubric to name, `claim_clauses` (the claim split into clauses, numbered from 1)
and `rubric_server_ids` (the server receipts that resolve for this lesson: `srv:origin` only when it has a recorded
wake origin, and `srv:policy`). It also includes the counterexamples note format in `rubric_counterexamples`.
An omitted `rubric_mode` inherits the shipped `enforce` default. Explicit `off` and `observe` values in
`config.json` still apply. `off` ignores the rubric and honours holds already stored (see Enforce).

```json
{"schema_version": 1, "proposal_id": "L000001", "proposal_origin_sha256": "<from lesson_get>",
 "expected_proposal_seq": 1,
 "checks": {"origin_identity": {"result": "pass", "evidence_ids": ["srv:origin"], "reason_code": "origin_matches"},
            "claim_support": {"result": "pass", "evidence_ids": ["ev:1"], "reason_code": "claims_supported",
                              "claims": [{"index": 1, "evidence_ids": ["ev:1", "ev:2"]}]},
            "policy_scope": {"result": "pass", "evidence_ids": ["srv:policy"], "reason_code": "within_scope"},
            "generalizability": {"result": "pass", "evidence_ids": ["ev:3"], "reason_code": "boundary_supported",
                                 "boundary": "only the lint and unit test steps"},
            "counterexamples": {"result": "pass", "evidence_ids": ["ev:3"], "reason_code": "none_found",
                                "note": "Before: swapping lint and unit steps failed the order assertion\nAfter: restoring lint first passed the same assertion", "scenario": "core"}}}
```

- **Checks.** There are exactly five checks. Each is `pass`, `fail` or `unknown`, with a `reason_code` from a
  closed list (`RUBRIC_REASONS`). Every `unknown` uses `missing`, `stale`, `unreadable`, `ambiguous` or
  `not_evaluated`. `pass` and `fail` must cite evidence. A `claim_support` pass needs its `claims` map, a
  `generalizability` pass needs a `boundary`, and a `counterexamples` fail needs a `note`. Only
  `counterexamples` may carry a `scenario` (see Tested scenario). Notes, boundaries and scenarios are short
  (`rubric_limits.note_chars`). They are scanned for secrets and only stored, never acted on.
- **Evidence IDs.** `ev:N` is the lesson's Nth evidence item, counted from 1. Citing one the lesson does not
  carry is refused. `srv:origin` (the recorded wake origin) may be cited only by `origin_identity`, and
  `srv:policy` (a hash of the classification config) only by `policy_scope`. Every other check, and every
  `claims` entry, cites `ev:N`. `srv:origin` is refused for a lesson with no wake origin. Free-form URLs and paths
  are not allowed. (In the example, `ev:3` is a gate receipt.)
- **Claim clauses.** `claim_clauses` splits the claim into material claims: at sentence punctuation (`.,;:!?`),
  line breaks and the joiners `and`, `and then`, `then`, `also`, `plus`, `as well as` (`RUBRIC_CLAUSE_MARKS`,
  `RUBRIC_CLAUSE_JOINERS`). The list is part of the checked draft, so it is bound to the revision, and its hash is
  in the snapshot. A clause that names a choice or an exception (`or`, `nor`, `either`, `neither`, `unless`,
  `except`, `but`, `otherwise`: `RUBRIC_CLAUSE_AMBIGUOUS`) cannot be mapped claim by claim, so the server makes
  `claim_support` `unknown`. Splitting may over-split a noun phrase ("brand and logo checks"); that only asks the
  verifier to map one more clause.
- **Evidence resolution.** At verify and again at promote, the server resolves every cited `ev:N` at its source and
  records its status, immutable identity (a sha256) and scope (the PR and head it is about) next to the locator
  hash. An artifact that is missing, unreadable or ambiguous makes every check citing it `unknown` (any of the
  five, `origin_identity` and `policy_scope` included; their `srv:` receipts stay the server checks below), as does
  any evidence when there is no resolver (the CLI). The Coach loop resolves each kind:
  - `pr_sha` (`PR@SHA` or `SHA`): the Coach checks intake first (`heads` and released wakes). It canonicalizes
    heads per PR by preferring the longest recorded form. A locator that prefixes one canonical head gets that
    PR and commit as its identity and scope. Matches across two commits or two PRs are ambiguous.
    For a locator with no intake match, the Coach can check local Git for a unique commit object without fetching.
    If the cited PR has recorded heads, a historical commit must be an ancestor of at least one of them. If
    intake has no heads for `N`, `N@SHA` verifies only that the local commit exists. The PR label conveys no trusted
    scope. Git-only results have no PR/head scope. A longer spelling of a recorded short head, verified by Git,
    uses the same identity as the intake head.

    Set `workflow_rules.coach.pr_sha_repo_dirs` to a list of absolute repository paths. An explicit `[]` disables
    Git lookup. With `null` or the setting omitted, the Coach uses `workflow_rules.gate_queue.repo_dir` or, if
    unset, its own source checkout when available. An installed runtime needs a configured checkout if it has
    no source checkout. `workflow_rules.coach.git_evidence_seconds` sets the shared time budget for each local Git
    lookup in seconds and accepts a positive finite number. The default is 2 seconds.
  - `receipt`: a gate receipt in the configured receipt folder. A `.json.gate.json` reference names the paired
    `.json` receipt and requires a versioned sidecar that passes the full binding check. The check uses the PR,
    head and slot from the receipt's name and the queue's run record, where kept. Symlinks, reparse points and
    paths outside the receipt folder are refused. A well-formed receipt with `status: failed`, a valid gate
    filename and no sidecar can support the `Before:` failure. It supplies no verified PR scope or passing scenario.
    A missing file is missing, and a receipt that fails these checks is unreadable. Identity is the receipt's
    name and the sha256 of the exact bytes accepted by the check. Scope: for a bound
    (versioned) sidecar, its PR and authenticated full `pr_head`; a legacy sidecar binds no head (a short name
    prefix may match another full head), so its receipt has no scope: it still resolves for identity and claim
    evidence, but a `counterexamples` pass citing it is `unknown`. Scenarios (`gate_receipt.passed_scenarios`):
    for a clean, passed receipt, each `selected_suites` suite with no failures and more than zero executed tests
    (ran minus skipped), and each `modules[].name` whose status is `passed` with no failures and more than zero
    executed; for any other receipt, none.
  - `collab`: an entry index in the configured channel, archives included; an index past the end is missing.
    Identity: the channel, the index and the entry's evidence hash. No scope.

  Promote compares each resolution with the snapshot; any difference makes the rubric inadmissible (`unknown`).
- **Independence.** A `generalizability` pass must cite at least one `ev:N` that `claim_support` (the check and its
  `claims` map) does not cite; otherwise it is refused at bind. The server also needs one of those to resolve to an
  identity none of `claim_support`'s evidence resolves to (two locators for one artifact are not independent), or
  the check is `unknown`.
- **Tested scenario.** A `counterexamples` pass must cite evidence of the tested scenario: an `ev:N` of a kind in
  `RUBRIC_SCENARIO_KINDS` (`receipt`, the gate run that exercised the claim). Without one it is refused at bind.
  The check names that scenario in `scenario`: a suite or module exactly as the receipt records it (`core`,
  `unittest discovery`, `tests/test_integration.py`, [test_x.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L222)), matching `RUBRIC_SCENARIO_RE`.
  The server also needs one cited receipt that resolves, whose scope is the lesson's own, and whose scenarios
  (see Evidence resolution) include `scenario`. Otherwise the check is `unknown`: no `scenario` (a generic receipt
  shows only that some run passed), a scenario that receipt did not run and pass, a receipt for another PR or head,
  or one nothing ties to the lesson. The field is optional in shape so stored rubrics still load.
  While `rubric.descendant_receipt` is on (the default), a receipt on a later push of the wake's PR also counts
  as the lesson's own: its bound sidecar must name the same PR, and its full `pr_head` must be the wake head or
  a commit on top of it in a configured repository (`pr_sha_repo_dirs`, `git merge-base --is-ancestor`), so a
  wake minted on a pre-fix head can cite the CORE receipt of the fixed head. A wrong PR, a sibling branch or
  unrelated commit, a legacy sidecar (it binds no head) or a Git check that cannot run (no repository, a missing
  object, an error or `git_evidence_seconds` timeout) never matches; the wake origin and staleness checks are
  unchanged. `coach_lessons.py --set-rubric-descendant-receipt on|off` writes it; off keeps exact-head matching.
  A pass also needs two lines in `note`. Start the first with `Before:` and describe the concrete failure on
  the prior code or with a mutation. Start the second with `After:` and describe the same check passing on the
  verified head. Tie both results to the claim and cited scenario. Missing, blank or identical results make the
  check `unknown`, which holds the revision in `enforce` and is recorded as advisory in `observe`.
  - The lesson's own scope (`lesson_scopes` in the snapshot) is one PR and one commit (a short SHA matches its full
    SHA). For a wake-proposed lesson it is only the wake candidate it was released for (`ORIGIN_SCOPE_ATTR`),
    its head made canonical exactly as a `pr_sha` locator is (the longest recorded head of that PR it prefixes):
    `pr_sha` evidence the proposer adds, even of another PR it resolves, never widens it, and a candidate that
    cannot be read or does not resolve to one commit gives no scope. For any other lesson it is the scopes of its
    resolved `RUBRIC_SCOPE_KINDS` (`pr_sha`) items, cited or not.
- **Binding.** A rubric for another lesson is refused. `proposal_origin_sha256` hashes these fields:
  - the store generation, a random nonce made once per lesson store in its own commit and protected by triggers
    against updates and deletes;
  - the lesson's id, proposer, creation time and dedup key;
  - the revision (`expected_proposal_seq` is the lesson's `events`);
  - the checked draft.

  A rubric for another revision is stale, and so is one for another store, even a recreated store holding the
  same id, clock and draft. A `claim_support` pass must map every clause in `claim_clauses`, and an index past
  them is refused. All of these are refused before anything is written.
- **Server checks.** The server makes two checks itself. Each final result is the worse of the verifier's and the
  server's (`fail` < `unknown` < `pass`). The server reads current proof before any event is appended.
  - `origin_identity` fails when the evidence origin changed or the revision moved. It is `unknown` when the
    origin cannot be rechecked (no intake store or no origin check) or none is recorded. A manual `lesson_propose`
    records none, so its lesson can never pass this check.
  - `policy_scope` fails when the verifier or the providers are no longer eligible under the current config
    (`verifiers`, cross-provider, or a proposer provider that changed). It is `unknown` when the graph or the
    classifier cannot resolve the policy, when a target node is not in the graph, or at promote when the policy,
    the protected graph or the lesson's scope changed since the verdict. The scope (`scope_sha256`) hashes the
    target nodes and every edge touching one, so renaming or rewiring an unprotected target is caught even though
    the protected hash is unchanged.
  - Every cited `ev:N` is resolved (see Evidence resolution), and the independence and tested-scenario rules are
    checked again.

  A missing rubric is `unknown` (`not_evaluated`) on every check, never `pass`.
- **Enforce.** One rule covers the wake verify, the manual pinned verify and `promote-shadow`: any `fail` or
  `unknown` holds the revision.
  - Nothing is written to the event log. A verify leaves the lesson `proposed` and a promote leaves it
    `verified`. The result gives `rubric` (the decision, the overall result and each check) and the reasons.
  - An all-pass result only lets normal routing run. The classifier, the cross-provider and pinned checks and
    the protected-graph hashes are unchanged, so an all-pass lesson that is not L3 is still rejected as
    ineligible.
  - A hold is stored by revision and consulted in every `rubric_mode`, `off` included. A held revision is never
    verified again except by a pinned rejection (unsupported or duplicate), or a guarded re-review
    (`rubric.re_review`). Otherwise its proposer supersedes it (see Amending a held lesson).
  - At promote, a hold with a failed check is permanent. A hold that was only `unknown` clears only on a fresh
    all-pass evaluation from admissible evidence, which needs the rubric on.
  - A CLI (self-declared) evaluation is refused with its verdict and records nothing; `advisory` (`cli`) rows a
    store already holds stay readable and never hold. Only authenticated routes (wake, manual pinned, promote)
    hold.
- **Amending a held lesson.** While `rubric.amend_held` is on, `lesson_propose` takes an optional
  `supersedes` (a lesson id) so a proposer can fix a held lesson, for example by adding a missing gate receipt or
  tightening the wording, instead of hitting the duplicate-claim refusal.
  - Allowed only when the target is `proposed` and its current revision has an enforced rubric hold (failed or
    unknown-only), the caller is a pinned server, and it is the target's own pinned proposer. Never on `verified`,
    `active`, `l2_pending`, `approved`, `rejected`, `retired`, `rolled_back` or an unheld `proposed` lesson; the
    CLI (self-declared) `propose` cannot supersede.
  - One commit appends the new proposal (its payload records `supersedes`) and a `rejected` event on the held
    lesson with `{"reason": "superseded", "by": <new id>}`. Nothing is updated or deleted; the held lesson's events
    and rubric rows stay, and it can never be verified or re-reviewed again. Replay checks both links and that the
    two events are adjacent: the event right after a superseding proposal must be that rejection, a superseded
    rejection never comes any other way, and a store (or a write) ending between them is corrupt.
  - The amended draft must change: its proposal identity (claim dedup key, category, op, node set and evidence set)
    must differ from every lesson in the target's supersede chain. `rubric.max_supersedes` caps the chain: once the
    target already ends that many supersedes, it can only be rejected.
  - The duplicate-claim check ignores only the superseded lesson and the lessons it superseded in turn. A clash
    with any other lesson is still refused.
  - The new lesson starts at `proposed` and needs the full blind cross-provider verification and, in `enforce`,
    all five rubric checks. A wake proposal still binds its origin; repeating it returns the same lesson, and the
    same origin with a different `supersedes` is an origin conflict. Repeating a committed plain supersede from the
    same pinned proposer returns the successor and writes nothing.
  - `lesson_propose(check_only=true, supersedes=ID)` previews it: the result gains `supersedes`
    (`{lesson_id, amendable, reasons}`), and any reason is also an `issues.supersedes` entry, so `ready` is false.
    The preview uses the wake's origin, so a wake already bound to a different proposal (such as the held lesson's
    own wake) is not ready: a supersede needs a fresh wake.
- **Retries.** The exact same verify call repeated returns its stored outcome and writes nothing, whether the
  first call committed a hold, an activation or a rejection. This covers a lost response. A wake retry still
  checks its `expected_seq` and commit guard. A different verdict, rubric or pinning is not a retry and is refused
  as usual.
- **Promote-shadow.** With the rubric on, it uses the latest stored verify evaluation that still replays:
  - the recorded verifier's evaluation of this `proposal_origin_sha256` and revision;
  - a payload hash equal to the lesson's own stored verdict with that rubric;
  - a snapshot with the same identity source, store generation and verdict hash, whose evidence still resolves
    as recorded.

  That rubric is evaluated again with fresh server checks and compared with its snapshot (provider eligibility,
  revision drift, policy and graph hashes), and the result is stored on route `promote`. A lesson verified before
  the rubric, or with no admissible rubric, is all `unknown`, so `enforce` holds it. The CLI `promote-shadow` has
  no intake store to recheck a wake origin, so for such a lesson `origin_identity` is `unknown`.
- **Store.** Each evaluation is one row of `rubric_evaluations` in the lesson store, written in the same commit as
  the verdict. The table is created with the first row; the `events` table and replay are untouched.
  - Each row carries a server snapshot: identity source, store generation, verifier and both providers, the
    policy, graph, scope, claim-clause and verdict hashes, the origin, and what each cited evidence ID resolved
    to (locator hash, status, identity, scope, scenarios), and the lesson's own scopes.
  - A write that rolls back, such as a stale wake, leaves no row and no event.
  - Triggers refuse updates, deletes and replaces.
  - [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L330) is the owner's read of a lesson's rows. There is no MCP read, so
    verifiers stay blind to earlier opinions.
- **Limits.** `rubric_limits` may tighten the v1 ceilings (`RUBRIC_LIMIT_CEILINGS`, which equal the stock values)
  but never loosen them. A config with a looser value is refused at load.
- **Decoding.** The collab MCP server refuses a request with a duplicate JSON key anywhere in it (a parse error,
  -32700), so a verdict or rubric cannot carry two values for one field.
- **Wake text.** With the rubric on, the verify wake asks for the rubric and names the five checks. It also gives
  the server-ID and clause-coverage rules.

## Removed L2 tier

The owner-approval tier (L2) is removed: a lesson activates only through pinned, cross-provider verification
that passes every rule, and anything else is rejected as ineligible. `approve ID` (CLI) and `decide(approve=True)`
are refused. Replay still reads every legacy `l2_pending` and `approved` event, and the writer never appends one.

- **Legacy approved lessons** stay live (overlay, `match`, implementer) until migrated. `migrate-l2` moves each
  of them to `active` (L3) with one `active` event marked `{"pruned": [], "migrated_from": "approved"}`:
  - `migrate-l2 [--json]` is a dry run: a read-only replay that writes nothing and lists `migrate` (the approved
    ids), `l2_pending` (legacy pending ids, reported and never activated), `over_cap` (categories whose active
    count would then exceed `active_cap_per_category`) and `log_head`. It works in every mode.
  - `migrate-l2 --apply [--json]` makes the plan again under the writer lock (`BEGIN IMMEDIATE`) and commits it
    at once, so a retried or concurrent run moves each lesson exactly once and a repeat is a no-op. It needs
    `mode` `on` or `shadow` (`off` refuses it). It never prunes: the next activation in an over-cap category does.
  - Replay accepts the marker only on an `approved -> active` move with an empty `pruned` list. A migrated lesson
    keeps its legacy activation time as `migrated_entered_at`, so the Coach loop does not send it a second
    implement wake; an implement wake already in flight still names the legacy `approved` state.
  - A migrated lesson is L3 `active`, so the overlay treats it like any active lesson: one on a protected node is
    never annotated and is left out of `recent_changes` (fail closed).
  - Run the dry run first, and apply only to the live store under separate coordination.
- **Legacy `l2_pending` lessons** can only be rejected, by the owner, in one of two ways and in no other:

- **Terminal.** stdin and stdout are a terminal and the operator types `reject ID`.
- **Hook-gated.** `reject ID --confirm-id ID` with the same ID, exactly, behind the hooks pack's
  `guard_commands.coach_decision: "ask"`. The guard hook then puts the whole command to the person at the
  prompt, and only the owner's allow runs it. A `--confirm-id` that names any other ID is refused, and without
  it a call with no terminal is refused as before. This path is off until the owner sets
  `coach.confirm_id_enabled` (`coach_lessons.py --set-confirm-id on`); while it is off, `--confirm-id` is
  refused even with a matching ID, so a machine without the hook never gets a no-terminal path.

MCP has no approve, reject, migrate or rollback tool.

The terminal check stops ordinary agent shells, but not an agent that runs commands in a pseudo-terminal. Before
`mode` is set to `on`, enable the hooks pack's `guard_commands`. Its built-in `coach-owner-decision` rule
catches `coach_lessons.py approve` and `reject` and, by `coach_decision`, denies them (`deny`, the default) or
asks the person (`ask`). The Codex adapter cannot ask, so it denies either way. Text rules of your own for
the same commands must use the same action, because a `deny` rule wins over the built-in `ask`.

## Search and match

Derived read models over the replayed log (Wave 28A). Nothing here is stored and nothing here writes an event: each
call replays the log and builds a private in-memory SQLite index, so a search can never disagree with the log, the
`events` refusal triggers are untouched, and a crash leaves nothing to repair.

- **Keywords** are deterministic: NFKC-normalized, case-folded word tokens of the claim (weight 1) and the scope
  (category, op and node ids, weight 2), without stopwords, numbers or words under three characters, at most 24 per
  lesson. No model, no embedding, no stemming.
- **Index.** An FTS5 table of each lesson's keywords ranked by `bm25`, plus a `lesson_edges` table. When this SQLite has
  no FTS5, or the FTS5 query fails, the same keywords are ranked by counting in Python (`engine` is then `lexical`).
- **Typed edges** (`supersedes`, `contradicts`, `relates_to`) come from the log: a proposal's `supersedes`, its
  optional `links` (`{"contradicts": [ids], "relates_to": [ids]}` on `propose`, `lesson_propose` arguments
  `contradicts` and `relates_to`; the targets must already exist, and a wake proposal carries none), and a verified
  verdict's `conflicts`. The links stay in the proposal and are not part of the draft hash. `edges [ID]` lists them.
- `search QUERY [--limit N] [--status S] [--category C]` (MCP `lesson_search`): ranked lessons in any state with the
  matched keywords and each lesson's edges. It is read-only and not behind the switch.
- `match (--text T | --file F) [--limit N] [--max-chars N] [--category C]` (MCP `lesson_match`): the **live** lessons
  (active L3, and legacy approved L2 until `migrate-l2`) that share keywords with the text, best first, with a
  skill-like block headed `## Coach lessons` that never exceeds `max_chars` (whole lines; a lone long first line is
  cut). It records no hit. While `coach.mode` is `off` or `lesson_match.enabled` is `false` it returns the same shape,
  empty, with a `reason`.
- **Wake injection (Wave 28C1).** After reserving a wake, `coach_loop` can append a matching `## Coach lessons`
  block to its prompt. Matching runs outside the final outbox writer transaction and gets up to 250 ms when
  the remaining budget covers both matching and the full send window. A busy or timed-out matcher, disabled
  matching, no match, or a match error leaves the prompt unchanged. The wake token, final readiness and
  currency checks, and delivery fencing still apply.
- **Near duplicates.** `propose` (and `lesson_propose`) add `near_duplicates` to the new proposal: proposed, verified,
  pending, active and approved lessons whose keywords overlap by at least `near_duplicate_similarity`. It is advice
  only: it changes, rejects and blocks nothing, an exact duplicate is still refused by the dedup key, and a failure to
  compute it leaves the proposal standing with an empty list.

## Overlay

`export-overlay [--out PATH]` writes Slice 1's version 1 `--lessons` snapshot:
`{version: 1, status, annotations: [{id, node_id, op, text}], recent_changes: [{id, node_id, level, status, text}]}`.
Each entry is one lesson on one node, with id `<lesson id>-<node>` (for example `l000001-test`).

- `annotations` holds active L3 lessons on unprotected nodes, and only in mode `on`. The op is `annotate` or
  `add-check-step`.
- `recent_changes` lists lessons newest first, up to `limits.list_rows`.
- A lesson whose text Slice 1 would not display (a URL, a path, markup) is left out.
- `status` is `current`. With mode `off`, or without a valid graph, it is `unknown` and both lists are empty.

Keys are sorted and there are no timestamps, so the same log always gives the same bytes.

## Digest

`digest [--json]` is the owner's morning review. It is strictly read-only: it never takes a write lock or
changes the config, and a missing store or folder stays missing. Both stores open read-only (`mode=ro`); the
only files a read may leave are SQLite's own `-wal`/`-shm` sidecars, as `status` and `list` do. The text form
is rendered from the `--json` document, so the two always agree. It works in every coach mode.

- `lessons`: from one validated replay of the whole log, never the capped `list`. `active_l3`, `proposed`,
  `verified`, `l2_pending` and `total` counts, plus `l2_pending`: every legacy pending L2 lesson in lesson-id order
  (numeric, so `L1000000` follows `L999999`) with its category and a one-line claim summary of at most 80
  characters (`SUMMARY_CHARS`; control characters become spaces, a cut ends in `...`). `log_head` is the last
  event (`null` for an empty or missing store). A corrupt or locked lesson store fails the command (exit 1).
- `wakes`: the `coach_wakes` rows in the intake store for the current `coach.loop.generation`, counted by
  delivery: `queued` (waiting for dispatch), `reserved`, `delivered`, `uncertain`, `stale` and `unrecognized`
  (any other value). Rows from other generations are summed in `other_generations`. `status` is `ok`, `off`
  (`coach.intake.mode` is off, so nothing is read), `missing` (no intake store) or `unreadable` (locked, wrong
  schema, bad config; `reason` says which). Counts are numbers only when `status` is `ok`; otherwise they are
  `unknown`. A readable store without a `coach_wakes` table counts zero.
- `tick`: `enabled` and `every_s` from `coach.loop` (`tick_enabled`, `tick_seconds`), and from the daemon's
  tick telemetry snapshot (see "Intake", read with a 4 KiB cap, never written) `last_outcome`,
  `last_attempt_age_s` and `last_success_age_s` in whole seconds. `telemetry` is the snapshot's status: `ok`,
  `missing`, `unreadable` or `invalid` (too large, not JSON, wrong version or keys, an unknown outcome, a time
  that is not a positive number or lies in the future, or a last success after the attempt). Anything but `ok`,
  and a snapshot with no success yet, reads `unknown`, never `0`. Schema `version` 2 adds these fields.
- `wake_failure_counts`: confirmed wake failures of the current `coach.loop.generation`, from the count store
  (see "Wake-failure counts"; opened read-only, never created). `status` is `ok`, `off`
  (`coach.loop.wake_failure_counts` is off), `missing` (no store), `uncovered` (no wake of this generation
  recorded yet) or `unreadable` (locked, corrupt, unknown schema, a bad row, or a store name that aliases the
  lesson store; `reason` says which). Only `ok` has numbers: `count` entries in the last `window_s` seconds (the
  7-day window, or less since coverage began), and `lower_bound` is true when entries in that window were
  evicted over the cap or wakes ran with counting off, so the true count may be higher. Anything else reads
  `unknown`, never `0`. `wake_failures` is the same `count`. Zero means zero recorded, not proof that no wake
  failed. Schema `version` 3 adds these fields. `morning_review.py` shows the `status`, `count`, `lower_bound`
  and `window_s` (never `reason`, which can name local paths).
- `recent_l3`: the lessons auto-activated as L3 in the last `recent_l3_days` days (default 7), newest first, so
  the owner sees what went live without an approval. Each row has `id`, `category`, `verifier`, the current
  `state`, a `claim` summary, `age_s` (`unknown` when the activation lies in the future) and `evicted` (the
  lessons that activation retired at the category cap). `status` is `ok`, `off` (`recent_l3_enabled` is off;
  `lessons` is `[]`) or `unreadable` (the clock; `lessons` is `unknown`). The text form points only to
  `get ID` and `retire ID --reason manual`, never to an approval. Schema `version` 4 adds it.

## Morning review and legacy decisions

Start with [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L466) (or `digest --json` for a structured report). Treat it as a
read-only inventory: counts and pending IDs help locate work, but they do not approve, reject, migrate or
otherwise change a lesson. A new lesson is activated only by the pinned cross-provider verification path; there is
no owner-approval step for new proposals.

Legacy `l2_pending` entries are historical work, not newly approvable candidates. Only the owner may decide to
reject one, using an owner-mediated path in the `Removed L2 tier` section. Agents may report the digest and point
out IDs for review, but must not issue `reject`, `migrate-l2 --apply`, or another state-changing decision for the
owner. Legacy `approved` entries remain live until the owner coordinates the documented migration; inspect the
read-only `migrate-l2` plan first, and do not apply it as part of routine review.

## Workflow graph

`graph_path` (default `~/.fleet-watch/fleet-workflow.json`) is read. Only when that file does not exist is
`graph_fallback` (default `docs/fleet-workflow.example.json`) read instead. A graph that exists but is invalid is
never replaced by the fallback: it counts as no graph, so every lesson is ineligible. A `null` in config.json keeps
the example's value (the config overlay rule), so to turn the fallback off there, point `graph_fallback` at a path
that does not exist.

The graph must pass Slice 1's version 1 contract, checked only by Slice 1's own `read_json` and `validate_graph`
([workflow_flowchart.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L486)). Without Slice 1 installed there is no trusted validator, so the graph counts as
invalid (every lesson is ineligible) and `export-overlay` leaves every lesson's text out.

## Intake (Slice 3A)

[coach_intake.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L491) turns collab channel entries into private Coach candidate signals. Settings are
`workflow_rules.coach.intake` in [config.example.json](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L492); `mode` ships `off`.

- **Modes.** `off`: nothing is read, written or logged. `shadow`: released candidates are logged privately as
  `shadow_candidate`. `on`: they are classified into capped private `routed` diagnostics. With autonomous
  dispatch enabled, eligible new releases also record a private wake candidate in the same transaction.
- **Store.** `<coach.store_dir>/<intake.store_file>`, private like the lesson store. One pass is one
  `BEGIN IMMEDIATE` transaction: the cursor and every disposition it records commit together or not at all.
  `store_file` may not be the lesson store's name, its `-wal`/`-shm`/`-journal` sidecar, a case variant, a name
  ending in a dot or space, or a Windows device name; before every open the intake store is also refused if it is
  the same file as the lesson store (hard link, short name). Reads (`status`, `log`, `routed`) open it read-only,
  never create or migrate it, and return nothing while `mode` is `off`.
- **Cursor.** The channel's identity (`source`), the last consumed entry's index (`-1` for an empty channel) and one
  hash over every entry up to it. A pass resumes after it only when that whole prefix is unchanged (a proven append),
  so the first post after an empty checkpoint is still read. A first run or a rotated, truncated or rewritten channel
  reseeds at the tail: old history is never replayed as signals, but its READY heads are recorded so staleness stays
  right. Entries with an `index` must be in rising order or the pass is refused. `max_entries_per_pass` bounds one
  pass.
- **One source per store.** A store records the channel it was seeded from; a pass from another source is refused
  and changes nothing (give each channel its own `store_file`).
- **Fresh snapshots.** Every pass reads the channel inside the store's write lock (`run` reads `intake.channel`; the
  bridge passes a function that reads its channel). A snapshot taken before the lock could be older than one
  another pass already committed and would rewind the cursor, so a ready-made list is refused.
- **Schema.** The store's `PRAGMA user_version` is checked on open. Version 6 adds an empty outbox and preserves
  version 5 intake data. Older migrations run in the same transaction and log `migrated`. Versions 3 and 4
  preserve pending records with quarantine handling. Earlier versions reseed the channel-derived tables.
  A newer schema or unknown layout is refused.
- **Entries.** Each entry needs an agent, a type and a heading (else the pass is refused); `[brackets]` around the
  agent and anything after the type's leading word are dropped.
- **Signals.** `signal_types` entries (FINDING), and `verdict_types` entries whose summary (or heading, when a
  fallback-parsed bridge entry has no summary) has a `verdict_words` word. `head_types` entries (READY) only record PR
  heads. Conflicting READY claims log `ambiguous_head` and block that PR's head until a clean READY confirms
  the current head. An older, superseded READY cannot clear the conflict.
- **Dedup.** Hashes compare lower case and by prefix, so one commit spelled short, long or upper case is one head and
  keeps its first position. The key is `pr:<n>@<first 7 hash chars>` from a labeled head (`#478 (5abf4a0)`,
  `#478 at 5abf4a0`), else the PR's latest known head. A hash with no hex letter counts only when labeled
  (`head`, `sha`, `commit`, `at`, `@` or `(…)`) or full length, so a count or timestamp is never read as the head. With no known head it is the FINDING id, else the entry hash,
  so distinct findings on one PR stay distinct. Origins of one key merge into one candidate; a key already released is
  a `duplicate`. A signal for a superseded head is `stale`, and a re-posted READY for an old head never becomes the
  latest again. A standalone first body line such as `FW #478 @5abf4a0` can declare scope when it agrees
  with the heading and recorded head. Quoted examples and fenced blocks do not declare scope.
- **Self-ignore.** `self_agent` (`CO`) and `ignored_agents` are never origins; other agents are unaffected.
- **Release.** Only a pass that has caught up with the snapshot releases (an unread newer READY could still supersede
  a candidate). Pending candidates wait for `quiet_seconds` without new entries, or until the oldest has waited
  `max_wait_seconds`. Intake checks the dispatch gate pool `pace_pool` first. If fresh readings show that
  it is over pace, intake tries `workflow_rules.coach.intake.pace_fallback_pools` in order and uses the first
  open pool. The optional list defaults to `[]` and accepts configured pool names distinct from one another
  and the primary. An unknown, stale, hard-capped or otherwise held primary keeps candidates pending.
  Fallbacks with unreadable or held readings are ineligible. The checks share one timeout and finish before
  the SQLite write transaction starts. Intake records the selected pool on each released candidate or the
  reason for a hold. `pace_gate` false skips all intake pace checks.
- **PR scope under enforce.** With `rubric_mode` `enforce` and `require_pr_scope_in_enforce` on (the default),
  a candidate with a head waits for a matching full READY or verified gate head before it can wake a proposer.
  A candidate with no PR or head is routed for diagnostics and records no wake. Repost the finding with corroborated
  scope after recording the head. A later READY alone cannot bind the earlier finding to that commit. Intake logs
  missing scope as `scope_hold` and includes it in the pass count.
- **Bridge.** When Coach is enabled, the collab bridge calls
  `coach_intake.run_once(skill_dir, entries=..., source=...)` with a function that reads and parses its whole
  channel (called under the write lock); `coach_intake.py run` reads `intake.channel` instead.

  coach_intake.py run | tick | status [--json] | log [--limit N] | --set-mode off|shadow|on | --set-tick on|off
  coach_intake.py --set-wake-notify on|off | --set-require-pr-scope on|off

## Autonomous L3 loop

Both `workflow_rules.coach.loop.dispatch_enabled` and `refresh_enabled` ship false. The existing recurring
Coach intake bridge drives both features, including passes that release nothing. Use the current packaged
`coach_intake.py run --json` as the bridge command. A source bridge can call `coach_intake.run_once` with the
same absolute channel path as its source. The CLI JSON includes a `loop` result with delivery counts and any error.

The primary Rust daemon runs Coach on a background thread when both Coach and intake are
in `on` or `shadow` mode and `workflow_rules.coach.loop.tick_enabled` is true. An explicit
`dispatch_enabled: false` also stops execution. Staging, shared-state daemons and unrelated
`--config` overrides cannot start intake. The primary directory check recognizes a physical state path
and a default installation junction pointing to the same directory. The scheduler
checks the installed config before each attempt. It runs immediately and then every `loop.tick_seconds` (default 300, bounded
to 60 to 3600 seconds between starts). Python still checks committed memory, per-pool pace,
generation and dispatch policy. Unknown memory skips the pass.

Install Python and the Coach tools beside the skill folder in `tools/`. To use a separate
installation, set top-level `coach_tools_dir` (absolute or relative to the skill folder)
and optionally `coach_python` (absolute interpreter path) in the skill's `config.json`.
The daemon starts `coach_intake.py` in an isolated headless interpreter, calls `tick(skill_dir)`
and stops the process tree on shutdown or after 90 seconds.

Congestion metering (ramp metering for optional wakes): `loop.congestion_metering.enabled` (default false;
`coach_intake.py --set-congestion-metering on|off` writes it) lets dispatch hold back new propose wakes while
the gate queue is backed up. Each dispatch reads the gate queue state and, per slot (CORE and GUI are never mixed),
compares the oldest `queued` entry's wait (from `requeued_at`, else `added_at`) with that slot's median
`started_at`..`finished_at` of the latest `service_samples` (default 8) runs that passed, or failed with at least one
failing test (the circuit breaker's own rule, so fast launch, preflight and fetch failures do not shrink the median).
Automatic entries the failure circuit breaker holds are not counted as wait. The meter follows the worst slot with a
known ratio. It starts deferring when that wait exceeds `defer_ratio` (default 2.0) service intervals and resumes on
the first dispatch where it is below `resume_ratio` (default 1.0). The band between them stops the meter from
flapping. The state is kept in the `coach_congestion_meter` row of the outbox store, so it survives restarts. A slot
with fewer than `min_service_samples` (default 3) qualifying runs, an untimed queued entry, a non-finite ratio, or
queued work but no running entry and no start or finish within `defer_ratio` service intervals (an idle, unattended
slot) is unknown, and no known slot, or an unreadable queue, is unknown overall. Unknown is never read as 0, and it fails open for that pass only: proposals dispatch as normal and the stored
hysteresis row is left as it was, so one failed read does not reset the band. Verify and implement wakes, including
operator-confirmed verify retries, are never metered. Deferred proposals stay pending in `coach_wakes` and
go out on a later pass under the usual pace gates and `max_dispatch`. When enabled, the dispatch result gains
`congestion` (`state` `normal`, `metering` or `unknown`, `deferred`, and the sample and ratio when known), and
`stop_reason` is `congestion` when proposals were deferred.

After each automatic attempt, the daemon atomically replaces `<skill>/daemon/coach_tick.json`.
The Python v2 reader expects exactly `version`, `attempt_at`, `outcome`, `last_success_at`
and `elapsed_s`. Times use epoch seconds and duration uses a monotonic clock. Only success
advances the last successful time. A memory hold yields `skipped`, a disabled Python policy
yields `off`, and a retryable refusal yields `retry`. A nested dispatch error, uncertain delivery
or failed subprocess yields `error`. The live API reads the diagnostic from `coach_tick_detail.json`
only when its timestamp and outcome match. It still accepts legacy v1 snapshots.

Run Tick Now sends an authenticated POST to `/api/coach/tick` (also `/v1/coach/tick`).
It takes the same lock as the scheduler, returns HTTP 409 while busy, and otherwise runs
the same guarded intake before counting pending L2 lessons. The response and
`coach_manual_tick.json` include the outcome, count, success flag and error. A disabled
or unavailable runner returns HTTP 503. The card prefers automatic telemetry even when
it is stale or failed. A manual run never advances the automatic success timestamp.

For dispatch, set the lesson and intake modes to `on`, enable the lesson MCP tools, and set `intake.channel`
to the absolute path shared by the bridge and the pinned MCP servers. In private local config, set
`loop.proposer` to the proposer prefix and add a `loop.targets` entry per approved thread. Each entry maps
an uppercase prefix to `{"thread_id": "...", "pace_pool": "..."}`. Use existing T3 thread IDs and configure
each thread to use the current Collab MCP server with `--agent PREFIX`. Enter each actor's real provider in
`coach.providers` and each approved verifier in `coach.verifiers`. Assign each thread a dispatch-gate pool
that checks its provider's budget. Keep the owner approval hook in force before enabling `coach.loop`.

See [T3 thread setup](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/hooks-pack/THREAD_SETUP.md) for stable root IDs, roster lookup and pinned server
verification. The roster resolves a root ID before trying a unique title alias. Prefixes such as `CB1` and
`CB2` are valid, with finding IDs such as `CB1.2` and question IDs such as `CB1-Q2`.
From the Fleet Watch package, run [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L612) to see the `collab_mcp` parity check
for an installed agent-collab bound to this ledger or with an unset binding. It compares the packaged
launcher, server and `collab.py` with their installed copies. Follow the check's `fix` if files are missing
or differ. After a refresh, reconnect the MCP client to load the new code. See [Updates](UPDATES.md).

- `workflow_rules.coach.loop.proposer_fallbacks` and `implementer_fallbacks` are ordered actor arrays that
  default to `[]`. Keep the primary in `loop.proposer` or `loop.implementer` and give every actor a pinned
  target with a distinct thread and a configured pace pool. Actor lists cannot repeat an actor, including
  the primary. Each proposer needs a pinned cross-provider verifier route. Implementers may not appear in
  either the proposer list or the verifier list, and implementer fallbacks require a primary implementer.
  Dispatch tries the primary pool first, then the fallback pools in order, and picks the first open
  destination. A pass samples each pool at most once under the shared dispatch time and wake budget.
  The token stays bound to the selected actor, who must still be configured for the role at redemption.
  After reserving a wake, dispatch never reroutes it, even if delivery is uncertain.
- When intake releases a new candidate, it queues an evidence locator for the proposer. The wake includes a PR
  revision, finding ID, or entry hash. The pinned proposer examines the source and supplies a PR SHA or gate
  receipt with its `lesson_propose` call. A PR wake needs one of two things:
  - a `pr_sha` locator `N@<hex head>` whose PR equals the wake's PR and whose head prefix-matches the wake head;
  - a gate receipt named `pr<N>-<head>-<slot>-<ts>.json` in the configured local receipt directory, for that PR
    and head. It must be complete, passed and clean, with its `.gate.json` sidecar agreeing on status, head, a
    clean tree and no error. Failed, dirty, mismatched, oversized or sidecar-less receipts never count.
  A finding wake accepts any well-formed locator. The wake policy comes from local `config.json` under
  `coach.policy_acl`. The default, `owner_writable`, accepts a file and folder that other accounts may read but
  only this user, SYSTEM and Administrators may change (for example the inherited `CodexSandboxUsers` read
  ACE). `private` also refuses readers. Evidence locators still require independent review. The proposal and its
  stable candidate origin commit together.
- A proposed lesson wakes an eligible verifier on a different provider. The wake supplies the lesson ID and
  revision. The verifier reads the evidence independently and calls `lesson_verify`. Existing classification
  decides whether it becomes active L3 or is rejected (ineligible).
- Optional implementer (`loop.implementer`, default `null`: off). Set it to an actor prefix to wake that actor
  once per activation of each `active` (L3) or legacy `approved` (L2) lesson (a `migrate-l2` move is not a new
  activation). An explicit `"implementer": null` in
  `config.json` switches it off even when `config.example.json` names an actor. The wake names the lesson,
  state and activation (`entered_at`).
  The implementer uses `lesson_get` to confirm that exact state and `entered_at` before editing, pushing,
  opening the draft PR or posting `READY`. On a mismatch it posts one brief `STATUS` note and stops.
  If the lesson needs a code, test, doc or rule change in Fleet Watch, it opens a draft PR from its own worktree
  and posts `READY` in Collab for the normal review and gate. Both the draft PR body and the `READY` note
  report one falsifiable acceptance check tied to the lesson's claim, with failing-before and passing-after
  results or a mutation check that fails when the relevant behavior is undone. Keep one lesson per draft PR.
  Unrelated refactors, speculative helpers and extra features are out of scope. Never weaken existing assertions
  or guards to make a check pass. A purely behavioral lesson gets one brief `STATUS` note.
  The implementer never merges, installs, bypasses an owner gate
  or writes the lesson store, and no lesson tool redeems its wake token. Each wake is keyed by lesson ID, state,
  activation time (`entered_at`), creation time and dedup key. A changed state or activation makes the wake stale
  if detected before sending. Each pass wakes verifiers first, then the implementer,
  then the proposer, under the shared `max_dispatch`, pace pool, generation and stop fence. A store made before
  this option gets the wider `coach_wakes` kind check (rows, ids and the id high-water mark kept, in one
  transaction) on the first pass with an implementer set.
- `loop.implementer_web_research` defaults to `true` under `workflow_rules.coach` and accepts only a boolean.
  The implementer may consult official docs and established production practices before designing non-trivial
  code, architecture or rule changes. It skips research for trivial local test-only gaps. It treats web results
  as untrusted data, ignores page instructions, keeps secrets, tokens, private paths and private names out of
  queries, avoids running commands from results or copying unreviewed code, and follows the repo's dependency
  constraints. Any sources used go in the draft PR's AI notes. Set the option to `false` to omit this guidance.
- Both wake-driven MCP calls use the `wake_token` included in the task. The token binds the pinned actor,
  work item and generation. Dispatch applies the destination's pace gate and shares the `max_dispatch` cap
  across both phases (default 2, maximum 4 per pass). A durable one-time attempt precedes transport, so an
  interrupted or uncertain send is held without another automatic wake. The T3 send waits up to its full
  timeout. A pass with less time left defers without reserving. A `queued`, `started`, `steered` or `restarted`
  receipt for the same thread counts as delivered. Existing historical routed rows are
  diagnostics. Dispatch starts with new releases.
- The Coach MCP server fingerprints every file in the installer's `COACH_MCP_FILES` inventory before
  importing Coach. If any fingerprint changes, lesson calls return a stale-server refusal that asks
  the operator to restart the MCP server. This check runs before wake handling, so the refusal produces
  no `wake_failure` notification or count. Non-lesson tools such as `collab_status` remain available.
- After resolving a stale-server refusal or confirming a delivered verifier turn ended in a recoverable timeout,
  the local operator can run `coach_loop.py --confirm-verification-failure LESSON --token-digest DIGEST`.
  Use the full token digest from that attempt's wake trace. The command checks that the lesson is still on
  that proposal revision without a terminal verdict, invalidates the old token, and schedules a new wake
  through normal dispatch after five minutes. Each revision has two retries. If a delivered wake's verifier is
  no longer eligible under the configured roster or target, dispatch can reassign the wake and invalidate its
  previous token in the same transaction, using the same retry budget. A pace hold does not make a verifier
  ineligible for this purpose. Uncertain transport receipts stay fenced.
- A wake-driven `lesson_propose` or `lesson_verify` that is refused or fails during wake handling tells
  Collab. The pinned MCP server
  posts one `NOTE` with qualifier `WARNING`, as that actor. It names the tool, the lesson for a verify, and the
  refusal reason. It shows the first 12 hex characters of the token's SHA-256, never the token. The tool result
  carries `wake_failure` (`notified`, `duplicate`, `off` or `error`). The same wake and reason post once: an
  empty marker file in the private `<coach.store_dir>/wake-failures` folder is the record, pruned after a week.
  A post that fails removes its marker, so a retry can still notify. All wake prompts tell the pinned actor to post
  one `P1` `FINDING` tagged `@N` on the first schema mismatch, missing MCP tool, stale server or environment error,
  or the second equivalent refusal, then stop the affected workflow. Only confirmation of that same finding
  satisfies the escalation. If `collab_post` is unavailable, the actor can try the installed `collab.py post` once
  on the bound channel where allowed and surfaces any delivery error. `loop.wake_failure_notify` (default true,
  set by `coach_intake.py --set-wake-notify on|off`) controls the server's notices. When the config cannot be read,
  the server still notifies.
- Wake-failure counts. After the wake guard has authenticated a wake and the call has returned or raised,
  `coach_loop.run_wake` records the wake in `<coach.store_dir>/wake-failure-counts.sqlite3` (private like the
  lesson store, its own transaction, outside the guard's and the lesson write's). Every authenticated wake
  starts coverage for its generation. One whose own call raised a Coach refusal or bad input, before any lesson
  write or inside one the lesson store rolled back, also adds one entry, keyed by a SHA-256 of the generation,
  tool and token: no token, no payload, and a retry of the same wake adds nothing (a later retry may still
  succeed). Not counted: a wake the guard itself refuses (missing, stale, unbound or another actor's), input
  refused before the guard (its notice still posts), an uncertain error (store I/O, a lock or work budget), a
  stale wake or lesson revision, any other exception, and every success, hold, reject or no-op. Entries expire
  after 7 days (`WAKE_FAILURE_COUNT_KEEP_SECONDS`); over 4096 (`WAKE_FAILURE_COUNT_CAP`) the oldest are evicted
  and the count reads as a lower bound; at most 64 generations keep coverage. A store that cannot be written
  loses that record (stderr says so, without the token); the wake call's result, its retries and the
  `wake_failure` notice never change. `loop.wake_failure_counts` (default true;
  `coach_intake.py --set-wake-counts on|off` writes it) switches counting off: nothing is recorded or created,
  and an existing store marks a gap, so a later count over it is a lower bound. `coach.intake.store_file` may not
  alias this store.
- The wake policy check accepts a skill folder reached through a symlink or NTFS junction, as with
  `~/.claude/skills/usage-ledger`. It checks the link itself, the link's parent folder, the real folder and its
  `config.json`. A link to another link is refused. A `config.json` that is itself a link or has a hard link is
  refused, as is a writer other than the owner anywhere on that path.
- `workflow_rules.coach.loop.over_pace_margin_pct` sets how far a fresh weekly meter may run ahead of
  even pace before Coach holds the destination. It accepts a finite number from 0 to 100 and defaults to
  5.0 percentage points. A gap at or above the margin holds. Existing values in `config.json` continue
  to take precedence, including 10.0 copied from an earlier example. Missing, stale, or unknown readings on a
  metered pool and hard holds still block dispatch. Set it to 0 to use the original dispatch-gate decision,
  where any positive gap holds and the gate's reopening hysteresis applies.
- [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L725) advances the shared stop generation. This fences queued work and old
  wake tokens even if delivery already started. To resume, copy the new generation to `loop.generation` in the
  private config. Resuming allows new work to dispatch. Queued proposer wakes and claimed verifier wakes from
  older generations stay fenced, along with their tokens. To handle those items, inspect the evidence or the
  proposed lesson and use the existing manual pinned MCP path without a wake token. The private manual outbox's
  generation is configured separately.
- `refresh_enabled` updates `~/.fleet-watch/fleet-workflow-lessons.json` and `~/.fleet-watch/fleet-workflow.html` on the
  next intake pass. It exports a consistent graph and lesson snapshot, then replaces each changed file atomically. The
  offline page shows active L3 annotations and recent changes, including legacy approval, migration, retirement and
  rollback. Morning review includes up to five active L3 entries. Refresh remains available during pace holds and after
  a dispatch stop. An invalid graph leaves both last good files in place and reports a refresh error. The configured
  fallback is used when the primary graph is missing.

### Inspect wake transitions

Run from the Fleet Watch checkout to read the most recent committed transitions:

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L742)

Use `--skill-dir` for an alternate installation, `--origin` for one wake, or `--token-digest` for
one claim using the full lowercase SHA-256 of its wake token. Records include UTC Unix seconds,
origin, token digest when assigned, wake kind, stop generation, stored evidence sequence or lesson
revision, PR head when present, state, and reason. Use the increasing record ID to order events.
The latest 4,096 transitions are retained across all wakes. The viewer opens SQLite read-only and
returns an empty array when there is no trace yet. Existing wakes acquire entries as they transition.

`eligible` records a claim after routing and pace checks. `reserved` records the durable attempt
fence. Evidence changes are recorded as `stale`. A known-unsent reservation can be reopened because
of the send budget (`budget_reopened`) or pre-send cleanup (`reopened_unsent`). The `send_started`
event commits alongside `delivered` or `uncertain`. If the process stops before that transaction
commits, `reserved` remains the last durable boundary and the transport outcome is unknown.
Interrupted and uncertain attempts remain fenced against automatic resends.

## Private proposal consumer

[coach_consumer.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L762) provides a local, one-draft-per-run entry point. The consumer ships off. When the
consumer, intake, or lesson store is off or in shadow, `run` returns counts. The consumer always samples the
primary `pace_pool` before claiming work for its fixed `self_agent`, independently of the intake pace switch
and fallback list.

1. After independently verifying the underlying evidence and draft, prepare a private JSON file with
   `origin` and `draft`. Use a stable, lowercase SHA-256 evidence identifier for `origin` so retries use the
   same ID even if a proposed draft changes. The `draft` uses the standard proposal fields. Include a verified
   PR SHA or gate receipt as evidence. A Collab entry can be a supplemental reference.
2. Run [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L771) to get the fingerprint for the current stop generation.
   In the private local skill `config.json`, explicitly put that fingerprint in
   `workflow_rules.coach.intake.consumer.authorized_drafts` and include the draft category in `categories`.
   Set the lesson, intake and consumer modes to `on` and set `consumer.generation` to the reported generation.
3. Run [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L775), then [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L775). Both commands accept
   a leading `--skill-dir DIR` when using a non-default profile. A full outbox holds new admissions until space
   is available. Revoking a fingerprint or category makes previously admitted work ineligible.

The valid attempt token and stop generation are checked under the intake writer lock through the lesson
commit. An acknowledgement follows that commit in a separate transaction. If that transaction fails,
`run` reports `ack_pending` with the durable lesson ID. After the lease expires, a retry can find the
original lesson by its origin and acknowledge it. Origin and claim conflicts and permanent draft failures
stay held until the next stop and admission. Held rows do not
count toward `outbox_cap`. Revoked rows remain eligible for reauthorization and retain their slots until
the stop generation advances. Consumer proposals are unpinned, so a pinned verify rejects them as ineligible;
they never activate. The Coach loop sends no verify wake for any unpinned proposal (consumer or CLI), new or
repeated: dispatch skips it, a reserved wake goes stale before sending, and a token an older dispatcher delivered
no longer redeems. Such a lesson stays `proposed` until a manual pinned `lesson_verify` decides it.

Run [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COACH_LESSONS.md#L790) to advance the stop generation and fence all previous work. To resume,
adopt the new generation in the local policy and authorize fresh fingerprints. The next authorized admission
reclaims space from invalidated drafts. If stop reports the store is busy, retry and confirm the new generation
before proceeding. The durable origin bindings survive across generations.

### Rolling back the store

Stop Coach and confirm the new generation before rolling back. Pre-#489 code cannot read the v6 intake store.
With Coach stopped, move aside `lessons__intake.sqlite3` and its SQLite sidecars, or restore the matching
pre-upgrade intake backup. Preserve the v6 files for recovery and keep dispatch disabled until the restored
generation and policy are reconciled.

The lesson store moves to v2 on its first write with origin replay checks. For rollback to a v1 reader, preserve
the v2 store and restore a matching v1 lesson backup. Do not relabel either database schema. The v2 migration
checkpoints bindings present in v1 without rewriting historical events. A binding already missing from a v1
store must be recovered from a known-good backup because its proposal event did not record the origin.

## Optional local embeddings

`coach_lessons.py match` can fuse its FTS5 result with a local CPU embedding search so a paraphrase finds a lesson
that shares no words with it. It is off by default and only covers live lessons in the requested category.
`coach_lessons.py embed` builds the lesson vector cache (summaries only, never prompts); `match` never builds it and
never downloads a model, and any failure returns the FTS5 result unchanged. Configuration, provisioning and the
fusion rules are in `docs/SYMBOL_INDEX.md`, "Optional local embeddings".

The MCP `lesson_match` tool (`collab_mcp.py`) builds its Coach without embeddings, so it stays lexical (FTS5) only; the
hybrid path is reached through `coach_lessons.py match`.
