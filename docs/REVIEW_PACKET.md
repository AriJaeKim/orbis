# Review packet

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET.md)

[review_packet.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET.md#L3) renders one pinned diff as a compact, path-grouped outline a reviewer reads first. It is
read-only and local: it never starts a reviewer, never posts, and carries no prior verdict, so a blind packet stays
blind. It is opt-in; run it by hand or from a script.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET.md#L7)

## What it shows

- **Identity:** the full head SHA, the base (merge base of `--base` and `--head`) and the range `<base>..<head>`.
- **Files, grouped by folder, in path order:** status (renames show the old name), risk tier, `+`/`-` counts, the
  exact-diff anchors (each `@@` hunk header plus a digest of the file's `git diff -M -U0` chunk), the changed Python
  functions, and the indexed callers of each (spans, from [symbol_index.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET.md#L18)).
- **Receipts:** `exact` (a bound gate receipt for this exact head), `mismatched` (another head, base, merge, PR or
  repo), `failed`, `skipped` (`--skipped`, with its reason) or `unverified` (missing, unreadable, legacy or unknown).
- **Risk:** `high-risk`, `routine`, or `manual-review`. A path in neither glob list is unknown, and any unknown path
  (or an empty diff) makes the packet `manual-review`: it fails closed.

## Unknown stays unknown

A caller count is a number only when the symbol index covers this checkout and holds the changed file exactly as it is
at head. Otherwise the callers read `unresolved` with the reason (stale index, no index, unreadable files), never `0`.
A truncated caller list reads `unknown(truncated)`.

## Budget

`--max-tokens` bounds all emitted text (tokens = ceil(UTF-8 bytes / `chars_per_token`)), for the outline and `--json`.
Identity, receipt and omission lines are reserved: `min_tokens` is the smallest budget accepted. Under pressure the
packet drops detail in a fixed order: caller spans, then symbols and extra hunks, then receipts fold into counts, then
file rows (high-risk kept longest). It then says how many files, lines and risk tiers were omitted and prints the
`git diff -M -U0 <base>..<head> -- <path>` that retrieves the exact diff.

## Untrusted text

Paths, names, labels and reasons are data. Secrets and absolute machine paths are redacted, control characters are
removed and each field is clipped (`workflow_rules.review_packet.redact`, `max_field_chars`).

## Settings

Every tunable and the `enabled` switch live in `workflow_rules.review_packet` in [config.example.json](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET.md#L45)
(the skill folder's `config.json` overrides it). Off, the tool prints one line, exits 0 and runs no git. Exit 2 is a
bad argument, config or git failure.

## Compact mode (Slice 5)

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET.md#L51)

An extension of the same renderer, gated separately by `workflow_rules.review_packet.compact.enabled` (default off).
Off, or without `--compact`, behavior, output and exit codes are unchanged and nothing extra is read; a malformed
`compact` block is never validated while it is off. Base and head are resolved to full SHAs once and pinned.

Per file it adds old/new hunk ranges, bounded redacted changed-line excerpts (clipping is stated), the hunk digest,
a retrieval anchor, and old/new symbol outlines (deletions included) from blobs at the pinned SHAs. Candidate caller
edges (kind, path, line) come from the existing index, which is never rebuilt. An edge set is one of `verified`,
`verified-empty`, `partial`, `stale` or `unresolved`, so an empty result is never confused with a missing one.
Receipts reuse the bound-receipt check: exact PASS shows counts; anything else shows as failed, skipped, mismatched or
unverified. No verdict comes from a PR body, a missing receipt or omitted data.

Each file reports a read state (`ok`, `binary`, `oversize`, `input-over-budget`, `file-cap`) and an `exact_read` of
`required` (non-routine files, or any clipped, redacted or unavailable data) or `advised`. A reviewer must still do a
targeted read for anything marked `required`.

Git can emit a deletion section and a creation section for one type change, such as a regular file becoming a symlink.
The standard and compact packets show one `T` row with both sides and require an exact read for the file-mode headers.
A hunk selector can still retrieve either side. When risk-first or production-inline would display the type change inline,
the command directs the reviewer to the pinned Git diff.

The whole serialized output is budgeted with the existing token estimate (an estimate, not a count). When over budget
the packet drops detail in a fixed order (edges, outlines, excerpts), then collapses receipt lines to counts, then drops
low-priority rows with per-tier omission counts. Identity, warnings, receipt summary and high-risk anchors are always
kept; if `min_tokens` cannot hold them the packet is refused (exit 2). Tunables: `compact.max_tokens`, `min_tokens`,
`max_input_bytes`, `max_file_bytes`, `max_input_files`, `max_anchors_per_file`, `max_hunks_per_file`,
`max_excerpt_lines`, `max_excerpt_chars`, `max_outlines_per_file`, `max_edges_per_symbol`, `max_edges_per_file`,
`git_deadline_s`. No savings figure is claimed: the packet-first vs raw-first comparison is not yet measured.

Compact mode pins once: the CLI resolves `--base` and `--head` to SHAs a single time, and the receipt checks and the
packet both use those SHAs. Git reads are bounded before they are buffered: the diff is streamed (memory stays near
`max_input_bytes`; past it the changed lines are dropped and each file reads `input-over-budget`), blob sizes are checked
with `git cat-file --batch-check` so a blob over `max_file_bytes` is never read (its outline says `oversize`), and every
git call shares the `git_deadline_s` deadline. Suite totals of an exact receipt appear in the compact packet only; the
legacy packet is unchanged.

## Hunk drilldown (Slice 11)

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET.md#L94)

Expands one hunk of the pinned diff, so a reviewer need not reread a whole file diff. It reuses the compact packet's own
anchors (range text and hunk digest, copied from `--compact` output) and builds no second index. Gated by
`workflow_rules.review_packet.compact.drilldown.enabled` (default off, and it also needs `compact.enabled`). Off, the
command prints one line, exits 0 and runs no git; the compact and legacy outputs are unchanged either way.

The selector is bound to the diff it names: `--base` and `--head` must be full commit SHAs (a ref name or short SHA is
refused, since it could move), base must be head's merge base, the new and old paths must name exactly one changed file,
and the range must name exactly one hunk whose digest starts with the given digest (the compact digest, or up to 64 hex
characters). Only the two pinned commits are read, never the working tree. A selector that cannot be honored exits 2 with
a stable code: `unpinned-ref`, `unknown-object`, `base-not-ancestor`, `no-such-file`, `ambiguous-file`, `no-such-hunk`,
`ambiguous-hunk`, `digest-mismatch`, `bad-digest`, `selector-incomplete`, `unsupported`.

`status` is `exact` only when the lines are byte-identical to the hunk body (including any inter-hunk context) in `git diff -M -U0 BASE..HEAD`.
Otherwise `status` is `fallback`, with a `fallback.code`, the full list in `fallback.codes` and a notice to read the full
diff (`retrieve_argv` gives the argument list, see below): `binary`, `input-over-budget` (a diff cap was passed; no lines), `oversize` (the
file's diff is over `max_file_bytes`; no lines), `output-over-budget` (the hunk does not fit `--max-tokens`; no lines),
`redacted`, `line-clipped`, `sanitized` (control characters or non-UTF-8 bytes replaced) and `no-newline-marker`. The last
four still show the cleaned lines, marked as not an exact copy. `exact_read` is `required` for every fallback and for any non-routine
file; only a routine file with an `exact` result is `advised`. The answer carries no verdict, receipt or approval. It reuses the compact caps and redaction and adds no new
tunables. No token saving is claimed until the blind paired benchmark verifies one.

### Portable selectors (Slice 12)

With the drilldown on, each file row of the compact **JSON** packet that has a text hunk carries
`selector: {"path": ..., "old": ...}` (`old` only for a rename). Together with the packet's `base`/`head` and a hunk's
`range` and `hash` it is the complete selector, so none of `--hunk-path`, `--hunk-old-path`, `--hunk-range` or `--hunk-digest` has to be copied by hand:

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET.md#L127)

The selector is data, never a command: nothing it holds is executed, and it is checked exactly like the flags (same codes,
same pinned-SHA, path and digest binding, no second index). It must be one JSON object with exactly the keys `base`, `head`,
`path`, optional `old`, `range`, `digest`; a repeated or unknown key, a non-object, `NaN`, a lone surrogate or a text over
`max_diff_line_bytes` is refused (`bad-selector`, `selector-too-large`, exit 2). Give one source only: `--selector-json` or
`--selector-file`, never together or with `--base`, `--head`, `--hunk-path`, `--hunk-old-path`, `--hunk-range` or `--hunk-digest`, and only with `--expand-hunk`. Off, the off line is
printed before any selector file is read.

A row gets a `selector` only when its path is byte-exact under the packet's own cleaning. A path that was redacted, clipped
or had control characters replaced is never echoed: the row carries the need `selector-unusable`, no `selector`, and
`exact_read` is `required` even for a routine file, at every clipping level. The compact text and the legacy packet
are unchanged, and with the drilldown off the JSON has no `selector` key.

Two #792 follow-ups close in this flow. A literal TAB is kept in the drilldown's exact hunk lines (tab-indented code,
Makefiles, Go, TSV can be `exact`); every other control character is still replaced and still falls back as `sanitized`, and
the compact packet's excerpts clean exactly as before. The retrieval hint is now `retrieve_argv`, a literal argument list
`["git", "diff", "-M", "-U0", RANGE, "--", ":(top,literal)PATH", ...]` to run without a shell, so paths with spaces or glob
characters round-trip; if a path would be altered by cleaning, the list names the whole range instead of echoing it. The old
`retrieve` string is gone from the hunk answer. No token saving is claimed until the blind paired benchmark verifies one.

Slice 13 pins one git policy for every diff whose bytes are hashed, staged or retrieved: `--no-ext-diff --no-textconv --no-color`
(`GIT_DIFF_POLICY`), so a configured `diff.external` or textconv driver cannot change them. `retrieve_argv` now reads
`["git", "-c", "core.quotepath=off", "diff", "--no-ext-diff", "--no-textconv", "--no-color", "-M", "-U0", DIFF_FILTER, RANGE,
"--", ":(top,literal)PATH", ...]`, where `DIFF_FILTER` stands for git's diff-filter long option set to `ACDMRT` (added, copied, deleted, modified, renamed, type-changed), written in the real argv with its two leading dashes. The offline benchmark's `stage-followups` adapter (docs/archive/legacy-python/REVIEW_PACKET_EVAL.md) stages these exact
hunks and whole diffs for both arms from one frozen catalog.

## Risk-first packet (Slice 16)

`--risk-first` is a view of the compact packet for a reviewer who should read the dangerous hunks first. It is OFF by default
(`review_packet.compact.risk_first.enabled`, written by `--set-risk-first on|off`) and needs `compact.enabled` as well. Off,
no other command changes by one byte, and a `--risk-first` request prints one line, exits 0 and runs no git and opens no index.
It adds no tunables, no index, no daemon change and no provider call: every cap is the compact one.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET.md#L165)

The packet shows the pinned base and head SHAs, the exact receipt state (the compact receipt lines), file, hunk and per-tier
totals and the omission counts. **Every high-risk hunk is inline**, and each one is the byte-exact answer `--expand-hunk`
gives (never a clipped excerpt). Every other file is only `path`, hunk `range` and `digest` anchors, with `EXACT READ REQUIRED`
for a non-routine path: expand one with `--expand-hunk` (drilldown on) or read `git diff -M -U0 BASE..HEAD -- PATH`.

If any high-risk hunk cannot be shown exactly (`binary`, `oversize`, `input-over-budget`, `line-clipped`, `redacted`,
`sanitized`, `no-newline-marker`, a path the cleaner would alter, or more hunks than `max_anchors_per_file`), or the high-risk
hunks, identity and receipts do not fit `--max-tokens`, the **whole short view is refused** (exit 2, no packet) and the error
names each file with its code and the exact `git diff` command to read. Under a tight budget only anchor rows are dropped,
lowest priority first, with their counts. An anchor from an older head is refused by `--expand-hunk` (`digest-mismatch`).
Output is deterministic. `tests/test_review_packet_risk_first.py` reports, for one scripted read sequence on a fixed fixture,
the rendered bytes and the initial-plus-follow-up bytes; that is a byte measurement, not a token-savings claim.

## Production-inline packet (Slice 18)

`--production-inline` is a view of the risk-first reader for a reviewer who should not need a second read of any production line. It is
OFF by default (`review_packet.compact.production_inline.enabled`, written by `--set-production-inline on|off`) and needs
`compact.enabled`. Off, no other command changes by one byte, and a `--production-inline` request prints one line, exits 0 and
runs no git and opens no index. It adds no index, no daemon work and no provider call: it reuses the pinned diff and the
`--expand-hunk` reader. The fallback stays the default until the separate live before/after token test shows lower total input with zero
coverage regressions.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/REVIEW_PACKET.md#L191)

- **At or under `threshold_bytes` (50,000 exact UTF-8 bytes of the pinned diff, the bytes `diff_argv` prints):** the FULL diff comes back
  inline in one read. Plain text is the validated unified diff in Git order, with zero wrapper bytes. Explicit receipts or skipped checks add review context before the diff. JSON keeps the structured packet. Each file carries the diff's own header lines (the `diff` line with the `a/` and `b/` paths, `old mode`/`new mode`, `similarity index`, `rename from`/`to`, `index`, `---`/`+++`, read from the pinned bytes and checked against the file's digest) and each hunk its raw `@@` header line exactly as git printed it (a one-line hunk keeps its omitted counts), so a mode-only or pure-rename file with no hunk is still shown; a header line is never clipped to `max_field_chars`, and a header that a secret, an absolute path or a control character would alter refuses the view (`header-unusable`).
- **Above it:** every production and unknown-path hunk is inline. Only allowlisted paths collapse to `path`, hunk `range` and `digest`
  anchors for `--expand-hunk`: tests and docs (`risk.routine_globs`) and generated files and lockfiles (`collapse_globs`). A rename
  collapses only when BOTH sides are allowlisted (the stricter side wins), and a high-risk path never collapses. Only collapsed rows use `max_anchors_per_file`. Selected files include every hunk within the input, deadline and output bounds.
- **Fail closed:** nothing is clipped, redacted or silently dropped. If any inline hunk cannot be shown exactly (the risk-first codes:
  `binary`, `oversize`, `input-over-budget`, `line-clipped`, `redacted`, `sanitized`, `no-newline-marker`, a path the cleaner would
  alter), or the inline hunks, identity and receipts do not fit the budget (`--max-tokens`, else
  `production_inline.max_tokens`), the whole short view is refused (exit 2, no packet) with the shared pinned `diff_argv`.
- Receipt, risk and omission context is the compact packet's. Output is deterministic.
