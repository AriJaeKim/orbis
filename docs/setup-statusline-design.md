# S1 statusline wrapping proposal (not implemented)

## Contract
Statusline is off by default and independent of advisory hooks. Preview the exact
settings change before opt-in. Never run an existing statusline during discovery.
Read only the explicitly selected Claude settings file. Preserve unrelated keys,
unknown fields, formatting disclosure and user edits under the same transaction
checks as hooks. Existing unsupported shapes are a refusal, not a reset.

## Composition and ownership
Prefer a single Fleet Watch wrapper command plus a private versioned wrapper configuration
under SetupPlan.data_root. Capture the previous statusLine object verbatim in
that private configuration; the receipt contains only its hash and the wrapper
identity. Do not copy command text into logs, public summaries or the queue.
A setting already owned by another installation is not ours to replace.
The wrapper invokes the prior command once, passes the original stdin without
modification, preserves its output and exit behavior, and appends Fleet Watch output only
when that is safe. Both child runtime and captured output must be bounded. If Fleet Watch
fails, preserve the original result; never retry a side-effectful command.

## Shell boundary (review gate)
Do not assume shlex.join is portable to cmd.exe or PowerShell. The integration
must explicitly determine Claude's documented statusline shell contract on the
platform and test quoting with spaces, non-ASCII and metacharacters. No generic
shell fallback or rewriting a user's command. Until that contract is verified,
show statusline as unavailable rather than installing a guessed wrapper.

## Apply, undo and recovery
Prepare the private wrapper config first, then journal the prior settings bytes
and exact hashes. Use the reviewed storage adapter only after fresh preflight.
On crash, classify both artifacts; never claim two files were atomically changed.
Undo restores the prior object only when the current statusLine exactly matches
our owned wrapper. If manually changed/deleted, preserve the user's version and
release ownership. Ambiguous ownership refuses. Never delete the settings file.
Recovery copies are protected, outside Claude's folder, bounded for verified
transactions; unresolved recovery evidence is retained with a visible warning.

## Tests and outstanding decisions
Pure tests: opt-in, absent/prior/unsupported statusLine, ownership, manual edits,
duplicate keys, exact input drift and receipt privacy. Native disposable tests:
quoting, stdin/output fidelity, failures/timeouts, crash at each two-artifact
boundary, DACL/mode preservation, no live settings. Integration needs C review,
the installer gate (#296), verified shell behavior, frozen/source coverage and
the serial full gate. This note authorizes no integration or live execution.
