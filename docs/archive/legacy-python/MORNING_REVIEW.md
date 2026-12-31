# Morning review

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/MORNING_REVIEW.md)

Run the digest from the Fleet Watch checkout to collect open yes/no decisions.
The digest reads the work queue, optionally checks the collaboration channel for
request timestamps, and leaves both inputs untouched.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/MORNING_REVIEW.md#L7)

Items with a known approval start appear oldest first. The longest waits are
flagged, and waits without a known start appear last. At-the-device and phone
tests have their own section and share the digest's item numbering. The optional
overnight section summarizes saved gate and usage data. Missing readings show as
unknown.

## Queue tags

The digest recognizes `blocked approval` and `need approval from <name>` when
`AGENT_COLLAB_OWNER` supplies the name. It also reads the original owner phrase
in existing queues, and the earlier names listed (comma-separated) in
`AGENT_COLLAB_OWNER_ALIASES`. Add tags to the state, next, or blocker field to identify
and date an exact request.

```markdown
# Waiting on others
- **Publish the draft** · state: blocked approval · next: Publish the agreed draft [approval-key: docs/publish] [approval-version: v2] [approval-since: 2026-11-20 21:00 UTC]
```

Use a stable key for the decision and the exact version or full head for its
scope. The wait starts at `approval-since`, or at the earliest matching channel
`QUESTION` with the same key and version tags in its body. The digest shows an
unknown wait when neither source gives a valid start. An edit timestamp measures
time since the last queue edit.

The channel is read through the collab store (`channel_archives`), so a
`QUESTION` that `collab.py rotate` moved into an archive still sets the wait.
When the rotation archives can't be verified, the digest uses the live file
only and says so (`channel_state: history_incomplete`) instead of showing a
shorter wait as if it were complete. The live file keeps its `## Log`
boundary: a `QUESTION` above that heading never counts. Without the repo's
[collab.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/MORNING_REVIEW.md#L43), the digest reads the live file only.

Use `[approval-kind: device]` to route a manual device test. For a secret ask, use
`[approval-kind: secret]` with `[secret-var: SERVICE_TOKEN]` and
`[secret-location: staging/vault]`. Give the variable name and storage location
only. The digest renders a command template for the secret ask.

For requests whose text is masked, add a nonsecret identifier such as
`[approval-scope: staging/worker-rotation-v1]`. Change it whenever the masked
decision changes, even if the key and version stay the same. Keep credentials
and contact details out of all tags. A masked item without a valid scope stays
in the digest and has a null summary hash.

A bold queue bullet that is not a readable item is skipped and counted
(`malformed_count`). `malformed_diagnostics` lists the first 20 such rows
(`queue_reader.MALFORMED_DIAGNOSTICS_MAX`) by physical line and a fixed reason
(`unclosed_title`, `empty_title` or `no_known_field`), with `omitted_count` for
the rest. It never includes row content or paths. A queue ending in an
unfinished item stays unreadable.

When the Coach loop refresh is on, a separate, unnumbered **Coach L2 preview**
lists up to five pending L2 lesson IDs in digest order, then `+N more`. It
points to the read-only `coach_lessons.py list --state l2_pending` view and
`--help`. It never prints an approve or reject command.

After it, an unnumbered **Coach recent auto-L3** list shows the lessons the
Coach activated as L3 in the last `coach.recent_l3_days` days (default 7),
newest first, up to five, then `+N more`. Each row has the lesson ID, its
current state, its verifier, its age, a redacted claim summary and, on the next
line, the lessons its activation evicted at the category cap. It points only to
`coach_lessons.py retire ID --reason manual` (undo one) and `--help`, never to
an approval. With `coach.recent_l3_enabled` off (`coach_lessons.py
--set-recent-l3 off`) it says so; an unreadable clock reads unknown. The JSON
carries `status`, `window_days`, `total` and the shown rows, never the digest's
`reason`. Approval numbers are unchanged.

## Record an approval

After receiving explicit approval, copy the key, version, and summary hash from
the reviewed digest's JSON. Supply the originating thread or chat reference.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/MORNING_REVIEW.md#L84)

The shared ledger appends a timestamped record. It treats the same approval from
the same source as a retry. A digest suppresses an item only when its key,
version, and summary hash match a recorded approval. A changed version or
summary needs a fresh decision. An unmasked item's hash covers its full text,
including portions shortened in the digest. Older hashes from before this
change stay on record. Review affected items again if they reappear.
`check-approval` exits `0` for a match, `1` for an absent record, or `2` on error.
An invalid ledger stops approval processing and preserves the file for repair.
The ledger is capped at the saved-state reader's 4 MiB limit.

## Weekly first-pass acceptance

`digest --weekly-kpi` (or `weekly_kpi: true`) adds a read-only `weekly_kpi` object and a text section. Other output
and JSON keys are unchanged, and nothing is written.

- A handoff is one PR named by exactly one READY entry heading inside the look-back. A PR is a repository and a
  number: a bare `#42`, `FW #42` and `fleet-watch #42` are the gate queue's `github_repo`, while a
  `weekly_kpi_repo_tags` word (`APP #42`), `owner/repo #42` (or `owner/repo#42`) and another repository's pull URL
  are their own, so FW #42 and APP #42 never share a READY, verdict or gate. A tag mapped to a canonical `owner/repo`
  (`weekly_kpi_repo_aliases`, or a map in `weekly_kpi_repo_tags`; none by default) is that
  repository, so `APP #42`, the repository's pull URL and its gate runs are one PR; an unmapped tag, or one mapped to two repositories, stays its own. Any other word before the number
  (`PASS #42`, `CORE #42`, `HOLD #42`, `TC #42`, `GUI #42`) is not a repository. A heading naming more than one PR or
  repository stays unscored. Its work class is the first
  keyword group (gui, docs, coach, gate, collab, tooling, else other) found in that heading.
- Its first review verdict is the first later entry (by time, then channel order: a verdict posted before the READY
  in the same minute is not later) whose heading names only that PR and states exactly one of `ACCEPT` or `REVISE`
  as a verdict (advisory verdicts and `QUESTION` entries are ignored; so is a mention that only waits for, needs,
  negates, plans, quotes or asks about one: `waiting for ACCEPT`, `needs ACCEPT`, `not ACCEPT`, `ACCEPT pending`,
  `ACCEPT?`, `Ready for ACCEPT on #701?`: a `?` in the verdict's own clause makes it a question, while one in a later
  clause, as in `#701 ACCEPT; should we follow up?`, does not; a `.` ends a clause only before whitespace, so a pull
  URL's dots never do, and a `:` before whitespace ends it, so `#701 REVISE: what if it is stale?` is a `REVISE`
  while `ACCEPT on https://github.com/org/repo/pull/701?` is a question). The KPI also ignores clauses that recount
  an earlier verdict, such as `Merged #701 after ACCEPT` or `prior REVISE`. A current verdict can still count
  with review context in the same clause, as in `#701 re-checked after fixes ACCEPT`, or in a separate clause.
  The handoff is accepted on the first pass when that verdict is `ACCEPT` and the PR's first
  finished gate queue run made with receipt binding on did not fail. That run is known from the run
  record's own `bound_run` and `repo` (a failed run writes no sidecar, so it can't come from the sidecar) or, on a
  record from before them, from its sidecar version. A failed first gate counts against it; a handoff with no
  verdict and no failed gate is `unscored`.
- Each class shows an honest `num/den`. Below `weekly_kpi_min_samples` the rate is `unknown`, never `0%`. The weakest
  handoff is the lowest rate among classes with enough samples (ties: larger sample, then name), with one candidate
  area (pre-handoff checks when gate failures lead, otherwise READY handoff completeness) and Coach categories
  already pending, for the owner to review. It never edits a prompt, rule or lesson.
- An unreadable gate queue or Coach store shows as unknown; an empty or missing channel shows no data. Without gate
  evidence (`weekly_kpi.gates_known` false) a failed first gate run can't be ruled out, so counts stay but every
  `rate` and the `weakest` class are unknown, the status is `gates_unknown`, and the text says gate evidence is
  unavailable instead of claiming every class passed first time. A readable, empty queue scores normally.
- When the channel's rotation archives can't be verified (`channel_state` `history_incomplete`) the first-pass
  verdicts may sit in the missing archives, so `weekly_kpi.history_complete` is false, every `rate` and `weakest`
  are unknown (counts stay) and the status is `history_incomplete`. A live-only read (`channel_archives` false, or no
  `collab.py`) of a channel whose header records a rotation is incomplete the same way, while the digest's
  `channel_state` stays `ok`.
  The marker is taken from the same text the entries were read from, so a channel that grows or becomes
  unreadable between two opens can never hide it.
- The channel is read through the store's read-only history path in every mode: the digest and the KPI never stage,
  flush or cache anything in the channel's read index.

## Configuration

Set overrides in `workflow_rules.morning_review` in the skill's `config.json`.
Pass `--skill-dir DIR` to select another skill directory.

| Key | Default | Purpose |
| --- | --- | --- |
| `enabled` | `true` | Enable digest and ledger commands |
| `queue_path` | `work-queue.md` | Queue path relative to the skill directory, or absolute |
| `channel_path` | `null` | Optional channel path relative to the skill directory, or absolute |
| `stuck_count` | `3` | Number of longest known waits to flag |
| `overnight` | `false` | Include the gate and usage summary by default |
| `overnight_hours` | `12` | Gate lookback in hours |
| `approvals_file` | `morning-approvals.json` | Ledger path relative to workflow state, or absolute |
| `channel_max_bytes` | `16777216` | Maximum channel file size in bytes |
| `channel_archives` | `true` | Read the channel through the collab store, so QUESTIONs that `collab.py rotate` archived still count; `false` reads the live file only |
| `weekly_kpi` | `false` | Include the weekly first-pass acceptance section by default (`digest --weekly-kpi` shows it once) |
| `weekly_kpi_days` | `7` | Look-back in days for READY handoffs |
| `weekly_kpi_min_samples` | `5` | Scored handoffs a work class needs before its rate or weakest-handoff status is shown |
| `weekly_kpi_repo_tags` | `[]` | Short project tags that name a repository other than the gate queue's, so `APP #42` is not `FW #42`; a `{tag: "owner/repo"}` map also canonicalizes them |
| `weekly_kpi_repo_aliases` | `{}` | `{tag: "owner/repo"}`, e.g. `{"app": "acme/widget-app"}`: READY and verdict headings and gate runs of a tag join that repository's PR |

To preserve historical grouping when upgrading from builds with implicit project tags, add the
shorthand used in your existing channel to `workflow_rules.morning_review.weekly_kpi_repo_tags`
in your local `config.json` before the next digest or audit run. Keep any existing tag list or alias
map as configured. For example, a local `["app", "web"]` list keeps those tags separate from the
default repository. Saved reports and gate records require no rewrite.

The `fw` repository label, `usage-ledger` skill directory, and existing service names
remain compatibility identifiers for earlier notes and installs.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/MORNING_REVIEW.md#L177)

While disabled, commands stop after reading configuration. The digest reports
that it is off. Both ledger commands exit `1` to indicate they did not confirm or
record an approval.
