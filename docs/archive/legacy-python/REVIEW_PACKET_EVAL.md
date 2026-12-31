# Review packet evaluation (Slice 6)

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET_EVAL.md)

[review_packet_eval.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET_EVAL.md#L3) measures whether packet-first PR review (Slice 5's compact packet) beats raw-first review,
**offline**, from archived run records. It never starts a reviewer, uses no network or credential, stores no prompt or
output, installs nothing and changes no gate or routing. Off by default.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET_EVAL.md#L7)

Exit 0: pass (or off). 1: a report was printed and it is not a pass. 2: a bad argument, config or file.

## Inputs

- **Manifest** (`tests/fixtures/review_packet_eval/manifest.json` is the seed): at least 12 frozen cases with stratum
  (small/medium/large), risk (routine/high-risk), kind (`real` or a synthetic `missing`, `mismatched`, `oversized`,
  `high-risk-omission`), full base/head SHAs and evidence digests. Real cases seed from FW #776, #782 and #781 at their authentic PR heads (not the squash commits), with their archived
  CORE receipts and sidecars copied unchanged to `fixtures/review_packet_eval/receipts/`; a test replays them through
  `review_packet.classify_receipt` (bound base, tested merge, PR, repo) and requires `exact`. A run record's
  `input_receipt_ref` may back one arm of one case only, and a `reads[]` entry carries only kind/ref/bytes/tokens. The
  manifest holds no answer key; a case that carries key fields is refused.
- **Key** (`key.json`, kept apart from reviewer inputs): seeded blockers, expected verdict and receipt state, whether a
  fallback to the exact diff is required, and the mandatory reads.
- **Runs**: two archived records per case (packet arm, raw arm) with session, model, prompt hash, order (1 or 2), pinned
  refs, evidence digests, receipt state, verdict, blockers found, every read (`packet`, `diff`, `followup`, `repeat`)
  and the provider's input-token receipt when there is one. Prompt or output text is refused; only hashes are accepted.

## Scoring

Per case and arm: exact revision and evidence, receipt state, required fallback followed, seeded blockers found, false
PASS. Pair design: same prompt and model, independent sessions, opposite orders, no prior verdict. Net input saving is
`(raw - packet) / raw` where the packet arm includes its packet, follow-up and repeated reads. Actual receipt tokens (each needs an `input_receipt_ref`) and
byte estimates (`bytes / chars_per_token`) are labelled, summarized apart and never mixed; only actual receipts can authorize a rollout, so any estimated case makes the run `incomplete`. Verdicts (`PASS`, `FAIL`, `INCOMPLETE`) must equal the key exactly.

Overall status: `fail` on any missed blocker, false PASS, or mismatched ref, evidence or pair design; `incomplete` on any
missing record, receipt, verdict, tokens or mandatory read, a corpus gap, or unbalanced arm order; `pass` only when every
case is complete and the median net saving reaches `min_median_savings_pct` (25). The report gives per-case rows, the
median, and small/medium/large medians. If small diffs lose they stay raw; a size threshold may be proposed only from
held-out evidence. A pass permits *proposing* packet-first defaults, nothing more.

Every tunable lives in `workflow_rules.review_packet_eval` in [config.example.json](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET_EVAL.md#L43).

## Offline evidence preflight (Slice 7)

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET_EVAL.md#L47)

Run it before spending reviewer tokens. It is local and deterministic (same OFF switch as the harness; no session, model
or API call, no config change). For each real case it rebuilds the packet with `review_packet.build_packet` at the pinned
base/head, hashes the rendered packet and the raw `git diff base head`, compares both to the manifest's
`evidence_sha256`, and renders the exact compact reviewer packet (with the pinned receipt and its suite totals, no caller index) and compares it to `compact_sha256` in the pins file, and classifies the archived CORE receipt with `review_packet.classify_receipt` (bound base, tested
merge, PR, repo; `tests/fixtures/review_packet_eval/preflight.json` holds the pins). It fails closed with reason codes:
`revision_unresolved`, `head_mismatch`, `base_mismatch`, `build_failed`, `packet_digest_mismatch`, `diff_digest_mismatch`, `compact_digest_mismatch`, `compact_build_failed`,
`receipt_missing`, `receipt_state_mismatch`, `receipt_ref_duplicate`, `receipt_ref_unsafe`, `answer_key_in_packet`,
`pin_missing`, `pin_unknown_case`. The optional key supplies the expected receipt states and the leak check only; the
report holds case ids, statuses, receipt states and codes (no diffs, paths, prompts or key text). Exit 0 pass, 1 fail, 2 bad input, 3 disabled (nothing was checked; never a pass).

Receipt refs are canonicalized before every validity and duplicate check (`canonical_receipt_ref`): POSIX slashes, no
`./`, `//` or `a/../`, casefolded for path refs; a ref that still starts with `../` is refused. `receipts/x.json`, `./receipts/x.json` and `receipts\X.json` are one ref.

## Offline blind benchmark bundles (Slice 8)

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET_EVAL.md#L66)

Stages the inputs of the blind benchmark (same OFF switch; exit 3 when disabled, nothing read or written; no session,
model or API call, no default changed). Every frozen case yields two isolated arm bundles (`<case>-packet_first`: only the
preflighted compact text; `<case>-raw_first`: only the pinned diff) and `run_plan.json` (prompt hash, base/head, tested merge,
evidence and staged hashes, balanced arm order within `max_order_skew`). Authorized follow-up files go to a separate
`followup/` tree. Real cases are rebuilt and preflighted; synthetic cases read `<evidence-dir>/<case>/packet.txt|diff.txt`,
which must hash to the manifest. The sealed key is only scanned against: seeded blockers, key field names, the key file digest
and prior-verdict text in any staged byte fail closed (`answer_key_leak`, `prior_verdict_leak`), as do stale or missing evidence
(`*_digest_mismatch`, `evidence_missing`, `pin_missing`) and arm mix-ups (`arm_mixup`). All-or-nothing; `--out` must be new or
empty. Output is run ids, statuses and reason codes only.


## Offline blind benchmark scoring (Slice 9)

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET_EVAL.md#L83)

Binds the archived runs of a frozen `bundle` plan to that plan, then calls the same `evaluate()` as the harness (no second
scorer). Same OFF switch (exit 3 disabled, nothing read; no reviewer, session, paid API or install; no default changed).
The plan digest, the sealed key digest and the collector archive index digest are given apart from the files; a mismatch
fails before any run is read (`plan_digest_mismatch`, `key_digest_mismatch`, `receipts_digest_mismatch`). The plan pins the
`manifest_sha256` it was built from (`plan_manifest_mismatch` on drift), and its per-run `stratum`/`risk` must still match the
manifest (`plan_case_mismatch`). The plan must hold exactly `score_pairs` (12) case pairs, 2x unique run ids,
and a stratified order (`group_order_skew`). Each run must match its plan entry (case, arm, order, revision, prompt hash, initial
and authorized follow-up artifact digests) and carry one token receipt, `<receipts-dir>/<run_id>.json`
(`schema`, `run_id`, `session_id`, `model`, `input_tokens`), never reused. A run row is never trusted for its own receipt: the
receipt's sha256 must equal the one recorded in the collector archive index (`--receipts-manifest`: `{"schema":1,"receipts":
{run_id: sha256},"runs":{run_id: sha256}}`, both covering exactly the plan's runs) whose own digest is pinned apart, so editing
both a run row and its receipt file fails closed. `runs` pins the sha256 of each run record's canonical JSON (sorted keys, compact
separators), so the verdict, blocker labels and read log are only scored from a row that matches its pin
(`run_record_tampered`; a record that is not canonical JSON never matches). Receipts are therefore bound to that separately pinned collector archive digest; they are not provider-signed.
All 24 runs need distinct canonical (trimmed, casefolded) `session_id`s: a shared one fails every run that uses it
(`session_reuse`), even across cases and receipt files. Wrong or tampered evidence
(`stale_artifact`, `wrong_arm`, `wrong_order`, `revision_mismatch`, `prompt_mismatch`, `mixed_model`, `receipt_reuse`, `receipt_tampered`, ...) is `fail`;
missing evidence (`run_missing`, `receipt_missing`) is `incomplete`; both exit 1. Actual and estimated tokens are never mixed: a
run with no receipt is incomplete. The report is counts only: paired blocker recall and misses, false PASS, actual input-token
delta (every read included) with medians overall and by size. The 25% median saving, zero missed blockers and zero false PASS bar
is unchanged. No verdict text, key contents or packet bodies are printed.

`bundle` now assigns first arms by (size, risk) group (`assign_orders`) so no group tilts toward one arm by more than
`group_order_skew`, and its report carries `plan_sha256` so the plan can be frozen separately.


## Offline sealing and atomic publishing (Slice 10)

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET_EVAL.md#L115)

The step between collecting completed runs and `score-bundle`. Same OFF switch (exit 3, nothing read or written). It reads only local
files and never opens the answer key (seal before opening it), reads no prompt or credential, calls no API, starts no session and
installs nothing. Inputs: the frozen plan (digest pinned apart), the manifest, the completed run records (no `input_receipt_*`
fields; a pre-bound one is `record_prebound`), and one independently captured provider usage export per run at
`<usage-dir>/<run_id>.json`:

```
{"schema": 1, "source": S, "provider": P, "export_id": E, "run_id": R, "session_id": X, "model": M,
 "turns": [n1, n2, ...], "total_input_tokens": N}
```

Provenance is `source`, `provider` and `export_id` (identifier characters only). The export's own fields are self-asserted, so they are
only accepted when a separately trusted provenance record, pinned by `--provenance-sha256` apart from the exports, vouches for them:

```
{"schema": 1, "evidence_class": C, "source": S, "provider": P, "exports": {run_id: sha256 of that export file}}
```

`workflow_rules.review_packet_eval.seal_sources` binds each source to its class and allowed providers:
`{"provider_export": {"class": "provider", "providers": ["anthropic", "openai"]}, "fixture": {"class": "fixture", "providers": ["fixture"]}}`.
The record's source and provider must match that config entry and its `evidence_class` must equal the entry's class (`EvalError` otherwise);
an export whose source or provider is not the record's, or whose bytes differ from the pinned digest, is `provenance_mismatch`; an export the
record does not cover is `provenance_missing`; a wrong record digest is `provenance_digest_mismatch`. A source outside the config, such as an
operator estimate, is `provenance_ambiguous`, an absent field `provenance_missing`. Run, session and model must equal the record's
(`usage_mismatch`); the per-turn input tokens (every turn and read) must sum to `total_input_tokens` and to the record's
`input_tokens_actual` (`usage_total_mismatch`, `tokens_missing`); a malformed export is `usage_malformed`. An export used by two runs (compared as the trimmed, casefolded `export_id`) is
`receipt_reuse`, a session shared by two runs `session_reuse`, an export for no planned run `unknown_usage`, fixture and provider
evidence together `mixed_evidence`. Missing evidence (`usage_missing`, `run_missing`) is `incomplete`; wrong evidence `fail`; both exit 1
and write nothing. Plan/artifact checks (`plan_digest_mismatch`, `stale_artifact`, `prompt_mismatch`, `wrong_order`, ...) reuse the
score-bundle validators and `run_digest`.

On success it emits `runs.json` (the records plus `input_receipt_sha256`/`input_receipt_ref`), `receipts/<run_id>.json` (the existing
receipt schema) and `receipts_index.json` for exactly the plan's 24 runs, hashing the exact bytes written, and re-verifies the staged bytes
with the same code `score-bundle` runs before publishing. The report is status, counts, evidence class and the index sha256, which is the
`--receipts-sha256` to pin separately. Receipts are bound to that collector digest, never described as provider-signed. Evidence classed
`fixture` is labelled "FIXTURE EVIDENCE ONLY ... not real savings".

The evidence class is written into `receipts_index.json` (`"evidence_class"`, validated against the known classes) and so is covered by the
pinned `--receipts-sha256`; relabelling a sealed index fails the pin. `score-bundle` still scores everything, but a run that would
`pass` is reported `non_qualifying` (exit 1, header `NON-QUALIFYING`) unless the class is `provider`: fixture evidence prints
"FIXTURE EVIDENCE ONLY" and unclassified evidence (an older index with no `evidence_class`) prints "UNCLASSIFIED EVIDENCE". A failing
or incomplete archive keeps its `fail`/`incomplete` status. Only provider evidence can ever support proposing a default.

### Atomic publishing

`bundle` (`write_bundle`) and `seal-runs` publish through `publish_dir`: files are written and read back in an owned sibling staging
directory (`.<name>.<random>.staging`), verified, then renamed into the new destination on the same volume. Nothing is overwritten (an
existing destination is refused up front and again before the rename), the final path stays ABSENT until the rename succeeds (no
placeholder directory is ever created there), there is no copy-in-place fallback, and a failed write, verification or rename removes only
the staging directory that call created, leaving no partial output. The rename is an atomic no-replace one: Windows `os.rename`
refuses any existing target; Linux uses `renameat2(..., RENAME_NOREPLACE)` and macOS `renamex_np(..., RENAME_EXCL)` through `ctypes`. A
platform (or libc) without one refuses to publish (`PublishRefused`, exit 2) before anything is staged rather than falling back to a plain
rename. A process that creates the destination in the meantime, even as an empty directory, makes the rename fail with EEXIST and its
directory is left untouched.

Compatibility changes to `bundle --out`: an existing EMPTY output directory is no longer accepted (it must be a new path), and its parent
must already exist. Exit code 2 is unchanged for a refused publish. Config: `seal_sources` is validated only by `seal-runs`, so older installed
configs without it still load for every other command.


## Pinned follow-up evidence (Slice 13)

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET_EVAL.md#L181)

The offline adapter that stages the authorized follow-up evidence of the blind benchmark so both arms see the same bytes.
Default off with its own switch, `workflow_rules.review_packet_eval.followup.enabled` (the `review_packet_eval` section must be on
too): off, it prints one line, exits 3 and reads nothing. No provider call, session, install or rollout; no token saving is claimed.

**Catalog.** ONE frozen JSON catalog shared by both arms, chosen without the answer key (the adapter never opens it), digest pinned
apart by `--catalog-sha256` (`EvalError` on mismatch):

```
{"schema": 1, "requests": [
  {"id": "h1", "case": "r776-small", "kind": "hunk", "selector": {base, head, path, [old], range, digest}},
  {"id": "d1", "case": "r776-small", "kind": "diff", "paths": ["tools/x.py"]}]}
```

`hunk` rows carry the Slice 12 selector (must name the case's own base and head) and are rendered by the shipped drilldown
(`review_packet.answer_hunk`, no second renderer). `diff` rows stage `review_packet.fetch_diff` for the paths (the whole range when
`paths` is absent). Ids are unique safe names, cases must be real cases in the manifest, and a case may not exceed `max_reads_per_run`.

**Refusals (all-or-nothing, reason codes only).** `case_*` (`unknown-object`, `base-not-ancestor`: the pinned base and head are not
commits of exactly that name or base is not the merge base), `diff_digest_mismatch` (the raw diff no longer hashes to the manifest's
`evidence_sha256.diff`: ref, object or driver drift), `selector_*` and `hunk_*` (a stale or foreign selector), `hunk_fallback_<code>` (a hunk that
is not `exact`: never promoted), `diff_paths_invalid`, `diff_empty`, `diff_over_budget` (`max_input_bytes`), `diff_not_utf8`,
`diff_redaction` (the secret or machine-path cleaner would alter a line, so the staged bytes would not be the diff). One failing
request refuses the whole tree and nothing is written.

**Output.** `<out>/<case>/<request>.hunk.txt|.diff` plus `<out>/followup_pins.json`
(`{"schema", "catalog_sha256", "manifest_sha256", "files": [{request, case, kind, base, head, file, sha256, bytes, status: "exact",
selector | paths + argv}]}`), published atomically by `publish_dir` (new path only, re-verified before the rename). The report prints
request ids, statuses and reason codes plus the pins' sha256.

**Bundle.** `bundle --followup-dir DIR --followup-pins-sha256 H` with the switch on reads the tree ONCE and checks that snapshot:
the sidecar's own digest must be the `followup_pins_sha256` frozen apart (the `stage-followups` report prints it; an absent one is
`followup_pins_digest_required`, a different one `followup_pins_digest_mismatch`, and nothing else in the sidecar is trusted then);
its `manifest_sha256` must be the loaded manifest's digest (`followup_manifest_mismatch`) and it must name a `catalog_sha256`
(`followup_pins_malformed`); every file must match its pin (`followup_pin_invalid`, `followup_pin_mismatch`, `followup_unpinned`,
`followup_file_missing`, `followup_pins_missing`). ONLY the bytes verified in that read are bundled, so a change on disk after
verification cannot reach the output. A problem fails the plan and writes nothing. `run_plan.json` records
`followup_provenance` (`catalog_sha256`, `pins_sha256`); both arms' plan entries carry the identical follow-up hashes. With the
switch off, `bundle` behaves exactly as before (no digest needed, no provenance).

**One diff policy.** Every diff whose bytes are hashed, staged or retrieved (`pinned_diff`, the compact digests, preflight's raw
digest, `fetch_diff`, `retrieve_argv`) uses `review_packet.GIT_DIFF_POLICY` (`--no-ext-diff --no-textconv --no-color`), so a repo or
user `diff.external` / textconv driver cannot change a byte, and the `retrieve_argv` handed to a reviewer is the same policy
(`["git", "-c", "core.quotepath=off", "diff", "--no-ext-diff", "--no-textconv", "--no-color", "-M", "-U0", DIFF_FILTER, RANGE,
"--", ":(top,literal)PATH"...]`, where `DIFF_FILTER` stands for git's diff-filter long option set to `ACDMRT` (added, copied, deleted, modified, renamed, type-changed), written in the real argv with its two leading dashes). This also closes #793's Opus P3 (the retrieval argv lacked `--no-textconv`).

## Verifying a saved bundle (Slice 14)

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET_EVAL.md#L233)

The readiness check to run on a SAVED `bundle` before any real session. Same OFF switch as the rest of the tool (exit 3, one line, nothing read:
no bundle file, no manifest). Exit 0 ready, 1 refused, 2 bad input. It is read-only: no write, no provider call, no session, no answer key, and
nothing about blocker recall or savings. The plan, manifest and (when frozen) approved prompt digests are supplied from outside the bundle.

It reuses the Slice 9 `_plan_check` (12 pairs, two distinct arms, balanced order, manifest digest and case pins) and the Slice 8
`verify_bundle_files` (one staged file per arm, exact hashes, the right artifact per arm), then holds every file to the plan: the staged file at
its pinned name, sha256 and byte count, a per-arm `manifest.json` that is exactly its plan entry, and identical follow-up files in both arms
(`followup_arm_mismatch`). When the bundle has follow-ups the plan must carry the Slice 13 `followup_provenance` (catalog and pins digests);
without it the bundle is `followup_provenance_missing`, not ready. Refusal codes include `plan_digest_mismatch`, `manifest_digest_mismatch`,
`prompt_digest_mismatch`, `staged_digest_mismatch`, `followup_pin_mismatch`, `arm_mixup`, `bundle_file_missing`, `bundle_extra_file`,
`bundle_oversize`, `bundle_link` and `bundle_not_regular`.

Files are opened without following links; symlinks and Windows reparse points are refused. Every read is bounded by `max_input_bytes`, and the
directory listing stops once it has seen more entries than the plan accounts for. Output is counts, case ids and reason codes only (never
file text, paths or digests).

## Offline pilot rehearsal and runbook (Slice 15)

`tests/test_review_packet_rehearsal.py` rehearses the whole pipeline once, offline, with the commands above and nothing new: no index,
renderer or runner. It runs `preflight` -> `bundle` -> `verify-bundle` -> `seal-runs` -> `score-bundle` on the 12-pair fixture in a temp dir
with every socket constructor and DNS lookup refused, using mock `fixture`-class usage exports (one turn per read, so each follow-up read is in
its run's total). It checks: separate arm views (one staged artifact per arm, no key text), a sealed key (`seal-runs` never opens it; `score-bundle` needs both the key file and its independently pinned digest
), all 24 usage records reconciling with their reads, and refusal of a changed staged byte (`staged_digest_mismatch`), a duplicate session
(`session_reuse`, nothing published) and a missing receipt (`receipt_missing`, `incomplete`). Disabled mode exits 3 on all five commands and touches
nothing; no output carries a payload, key text or a path. The final score is `NON-QUALIFYING` by design.

**Fixture success proves plumbing only.** It says nothing about real token savings, blocker recall or reviewer behaviour.

### Real pilot checklist (each step needs its own approval)

1. **Pin the cases.** Freeze the 12 eligible real paired cases (full base/head, evidence digests, archived CORE receipts) in the manifest and
   pins, and `preflight` them. Freeze the key apart (sealed) and its digest.
2. **Pin the budget.** Write down the token and session budget for the 24 sessions (12 packet-first, 12 raw-first) before any is requested.
3. **Stage and verify.** `bundle` with the approved prompt digest, freeze the plan digest, and `verify-bundle` the saved bundle.
4. **Ask for the pilot.** Only then request a separately approved 24-session run: same model and prompt for every session, independent
   sessions, no prior verdict, balanced first-arm order (the plan's order).
5. **Collect and seal.** Capture one provider usage export per run (`provider` class, trusted provenance record pinned apart), then
   `seal-runs`; never open the key before sealing.
6. **Score.** `score-bundle` needs BOTH the sealed key file and its independently pinned `--key-sha256` (plus the plan and receipts-index digests, each supplied apart from its file); `seal-runs` never opens it (`bundle` only scans staged bytes against it).

The rollout bar is unchanged: `>=25%` median net input savings from actual provider receipts, zero missed seeded blockers and zero false PASS.
Only `provider`-class evidence can qualify; a rehearsal or any `fixture` evidence never can.

## Matched-read offline comparison (Slice 17)

`tests/test_review_packet_matched_read.py` is a tests-and-runbook slice: no new renderer, no production default change, no provider or network
call (sockets and DNS are refused, the caller index cannot open, and git is the only program started). It drives the shipped readers on
synthetic temp-repo fixtures: `raw` (the exact `git diff`, `diff_argv`), `compact` and `--risk-first`, with `--expand-hunk` follow-ups.

Every mode reads the **same frozen required-evidence list** (id, path, new-file line, exact changed line) under the **same byte cap**:

- **Counting.** Initial bytes plus every follow-up and fallback byte are counted, and each read once (a refused selector is still a read: the
  bounded JSON error the CLI prints is charged and counted as a rejected read). A read that would pass the cap is stopped at the cap and credits nothing; no mode ever totals more than the cap.
- **Evidence.** Credited only from exact lines, bound to path + new-file line number (old-file number for `-` lines) + exact text, so identical
  text at another line of the same file never satisfies an anchor. Exact lines come from: the raw diff, an `exact` expand-hunk answer, or a risk-first inline hunk. A compact excerpt is a
  lead, never evidence; a `fallback` hunk (line-clipped, redacted, ...) credits nothing and the reader falls back to the exact file diff.
- **Refusal.** A risk-first refusal is counted as the first answer and its prescribed exact-diff read as the fallback. If the cap cannot pay for
  that fallback the evidence stays flagged `unmet:cap`.
- **Unmet.** Evidence a mode cannot reach is flagged (`cap`, or `absent` when no exact read contains it). A mode with unmet evidence makes
  `totals_comparable` false: omission is never rewarded as a smaller total.
- **Stale selectors.** An anchor from an older head is refused by `--expand-hunk` (`digest-mismatch`), credits nothing, and the evidence is met
  only by the exact read of the current head.
- **Determinism.** Two fresh fixtures give byte-identical reports. The report ends with a claim line that says no token-savings claim.

Run: `python -I -B -X utf8 tests/test_review_packet_matched_read.py` (prints one `matched-read:` JSON line per scenario to stderr).
The figures are bytes of one scripted sequence on one fixture. They are not tokens and not a saving; the rollout bar above is unchanged.
