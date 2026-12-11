# Phone meters: offline protocol and integration gates

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/PHONE_METER_TRANSPORT.md)

The source checkout contains offline protocol, countdown, export, authorization,
transport and lifecycle contracts. Evidence comes from fixtures with invented data.
Live integration and device acceptance are pending. The E3a protocol and countdown
run without a phone connection. They do not read live files, collect usage, listen on a port, generate or store
credentials, change permissions, build an APK, or wire the Android activity.
The existing app still has no internet permission. E1 arithmetic and its
presentation dictionary are unchanged.
E3b adds an unwired owner for saved observations and retained export state,
tested only with in-memory records and temporary synthetic source files.

## Selected direction and gates

Option B is the working plan: the native Android dashboard would read a small
HTTPS endpoint on the PC's Tailscale address. The existing Windows App/RDP button
remains separate. It is not a return-data API, and scraping screenshots or
intercepting RDP is not proposed. Option A remains open until the deployment
owner identifies the remote-control product and a documented meters-only bridge
can be evaluated. A relay is out of
scope. The separate offline SwiftUI dashboard sample uses fixed rows. Live iOS
integration is outside this contract.

For future E3c, the planned two authentication gates are a revocable per-phone
bearer token over verified HTTPS and a PC check of the caller's Tailscale node
against an allowlist. Mutual TLS is not the plan. A client-supplied node header
is not proof of node identity: the implementation must obtain trusted Tailscale
peer identity and reject missing or ambiguous identity. Use a narrow tailnet
access rule as well. Do not accept arbitrary certificates, bypass a TLS warning,
bind broadly to the LAN, expose a public port/Funnel, or fall back to HTTP.

No authentication is implemented or proven by E3a. Token creation, pairing,
revocation, endpoint and certificate details, secure token storage, node lookup,
tailnet rules, network permissions and the exact PC/phone require separately
approved scope and any required security/access confirmation. Provider OAuth
credentials and Windows passwords are never reused. The endpoint will be
read-only, fixed-path, bounded and nonredirecting, without remote commands.

## Version 1 envelope

The PC encoder accepts an existing, retained `PhoneSnapshot` from E1. It calls
E1 `recheck` at a supplied PC time and returns both the rechecked snapshot and
wire bytes. The caller must retain the snapshot. It never calls `prepare`.

The wire document is at most 4096 ASCII JSON bytes, with exactly these fields:

- `version`: integer 1.
- `request_id`: 48 lowercase hex digits, consisting of a per-process 128-bit
  random session nonce followed by a 64-bit incrementing request counter.
- `source_revision`: integer 1 through 9007199254740991. This identifies genuinely
  new source evidence, not a fetch, request, nonce, render or serialization.
- `snapshot_remaining_s`: finite number from 0 through 60.
- `rows`: exactly four objects in Claude 5-hour, Claude Weekly, Codex 5-hour,
  Codex Weekly order. Each has only `provider` (`anthropic` or `openai`),
  `window` (`five_hour` or `weekly`), `usage_percent` (null or finite 0..100),
  and `current_remaining_s` (null for Unknown, otherwise finite 0..60).

Reject the whole envelope for extra/missing/duplicate keys, invalid types,
wrong row identities/order/count, unsupported versions, nonfinite values,
malformed JSON or oversized bytes. Booleans and numeric strings are not numbers.
Integer-only fields do not accept decimal/exponent spellings. A zero snapshot
budget is allowed only with all rows Unknown. Genuine zero usage is known 0%,
not Unknown. The Java decoder uses a bounded grammar that detects duplicate
keys before schema validation, rather than a parser that silently overwrites.

This is an explicit projection, not arbitrary serialization of source records.
There are no transcripts, prompts, account names/IDs, file paths, raw provider
responses/errors, tokens or other credentials. No account identity is verified.
Labels are local, and there is no Gemini row. Source epoch timestamps stay on
the PC; only remaining lifetimes cross this wire. The opaque source revision
and request correlation are not account identifiers. Payloads are never logged
by these modules. A future transport must bound reads before parsing, disable
HTTP caching, avoid payload logging and avoid persisting readings on the phone.

## Preserve E1 lifetime without synchronized wall clocks

The PC subtracts its current supplied time from the retained snapshot's original
`valid_until`, capped at 60 seconds. Each known row separately subtracts that time
from E1 `current_until`, also capped at 60. The row cap loses nothing because the
snapshot is never valid longer. An unknown or expired row has no lifetime.
This carries the deadline omitted by E1's presentation `to_dict` without changing
E1 or recomputing its source rules on the phone.

E1 still applies Claude's 1800-second observation/source limit, Codex's
`3 * max(interval, 60)` limit, check/container `max(600, 3 * interval)` limit,
timestamp ordering, reset validation and the original 60-second snapshot cap.
Its source boundary is inclusive; snapshot/reset expiry is exclusive. The
wire preserves that distinction. Source observation, local fetch and preparation
are never treated as interchangeable. An HTTP fetch must not renew them.

The receiver uses only injected integer monotonic milliseconds, eventually
Android `elapsedRealtime` (including device sleep), not phone wall time:

1. Immediately before sending, `begin(sent_ms)` creates the next correlation.
   Only one request may be outstanding. A future host supplies a fresh,
   cryptographically unpredictable session nonce at each process start, including
   after reboot; E3a neither reads a clock nor generates a nonce.
2. Accept only a matching, outstanding response and consume that correlation
   even on failure. Reject a lower source revision than previously accepted in
   this process. Round trip is `received_ms - sent_ms`, required to
   be between 0 and 5000 ms. The entire round trip, not half, is deducted from
   every remaining lifetime. This deliberately expires conservatively early.
   The implementation compares RTT plus subsequent elapsed in integer
   milliseconds before a single conversion to seconds, avoiding a floating-point
   subtraction that could extend a fractional expiry by one display tick.
3. For every display recheck, subtract elapsed monotonic time since receipt.
   Hide all numbers at the snapshot deadline (`elapsed >= budget`); hide an
   individual number only after its source deadline (`elapsed > budget`).
   Negative row budget on receipt is immediately Unknown.
4. Retain the receiver and every invalidated row. Pause/disconnect calls
   `invalidate`, clearing numbers and any pending request while keeping the
   source-revision high-water mark. Rollback, invalid clocks, malformed/mismatched
   responses, timeout or replay fail closed. Reconnecting or rereading a response
   never revives it. Only a fresh correlated response with genuinely new source
   evidence may replace an invalidated snapshot.

After correlation and RTT validation, a same-revision poll keeps the receiver's
existing rows, monotonic origin and lifetime budgets unchanged, then rechecks at
receipt. It does not replace values or deadlines from the reply. Thus ordinary
polling retains still-valid readings without renewing them. Expired rows stay
Unknown; an invalidated snapshot stays invalidated. Only a strictly newer source
revision can replace the retained snapshot. The future exporter must keep a
stable revision and original prepared snapshot until actual source evidence changes. Repeatedly
preparing the same inputs or increasing revision per request violates the
contract. E3b must test that ownership; E3a has no source watcher. Revisions must
not wrap or move backward within a receiver session. If the PC loses its
revision state, fail closed until a fresh phone session is established.

On restart there is no pending request, so stored/unsolicited responses cannot
be displayed. A fresh process nonce prevents an old response matching a new
request. Preserving that nonce guarantee is a later host integration/security
gate, not a claim made about the current unwired app. A future HTTP response
must be constructed after its correlated request arrives; serving a cached
response under a new correlation would violate the countdown assumption.

## E3b state ownership and explicit sources

[phone_meter_export.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/PHONE_METER_TRANSPORT.md#L138) adds `SavedSources` and `Exporter`. Neither is wired
to the app, daemon or a listener. The host supplies an absolute directory;
`SavedSources` reads only `claude_meter.json` and `status.json` in that directory
through `readers.load_source`, with its 4 MiB per-file bound, duplicate-key and
UTF-8 checks. It takes two projected passes, not an unbounded retry loop. If
their relevant fields differ, the result is Unknown. Ignored private/error fields
neither escape the projection nor create a new evidence revision. Matching
passes are a race check, not an atomic transaction across independently written
files; E1 still validates source ordering and freshness. No live directory is
selected or read by the fixtures. Authorizing a real source directory remains
part of future integration, with no request-selected paths.

`refresh` receives supplied records; `refresh_sources` uses an explicitly supplied
`SavedSources` instance. `respond` only rechecks/encodes retained state, and never
reads files, collects data or prepares a fresh snapshot. Repeated observations
preserve revision, `prepared_at` and expiry; writing/checking/container heartbeats
alone do not renew them. Missing data, malformed inputs, source rollback,
conflicting percentages/resets at the same observation, and shorter deadlines
can remove or restrict rows, never restore them. Such fail-closed state changes
advance the revision so the receiver applies the loss rather than treating it
as a harmless same-revision poll. A revision is not incremented for a request,
render, correlation or identical read. Revision exhaustion fails closed.

Each row retains its observation high-water mark. Claude requires an advancing
observation with nondecreasing source/write times; Codex requires an advancing
local fetch time, not a claim of account observation. Only advancing valid
evidence may replace a known/invalidated row. A fresh row from another provider
does not renew old rows: those keep their prior exclusive snapshot cap as well
as source/reset deadlines. When represented as an inclusive source budget, the
exclusive old cap is rounded down to the preceding representable float.

Cold start/restart is deliberately conservative: the first valid observation
for each row establishes its baseline and is **not published**. A subsequent
advancing observation is required. Missing initial sources do not bypass this
baseline rule. Thus a restarted exporter cannot re-prepare the same saved
numbers for another 60 seconds. Until evidence advances, the phone gets Unknown.
No revision/checkpoint or meter payload is written to disk. A restarted exporter
may have a lower revision than a still-running phone; the phone fails closed,
and later host integration must establish a fresh phone session instead of
silently resetting the receiver's high-water mark. All clocks are injected.

Offline tests compose `SavedSources -> Exporter -> E3a MeterClock` with invented
data, including regular 20-second polls, source failures and recovery, partial
provider refresh, original expiry, clock/source rollback and process restart.
These are state/contract tests, not runtime connectivity or device verification.

## Fixture evidence and live acceptance

- **E3a:** Python and Java fixtures exercise the envelope and countdown contract.
- **E3b:** Synthetic source files and in-memory observations exercise the bounded
  PC export projection and retained state in [phone_meter_export.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/PHONE_METER_TRANSPORT.md#L188).
- **E3c:** Injected adapters exercise the authorization and transport boundaries.
  Live pairing, trusted Tailscale peer identity, verified TLS, endpoint and
  credential storage, and narrowly scoped network permissions require a reviewed
  implementation and live acceptance.
- **E3d:** Pure Java fixtures exercise foreground lifecycle behavior. The proposed
  adapter polls every 20 seconds with one request in flight and a five-second
  timeout. It clears on pause and before drawing on resume. Preserve sample
  gating, `FLAG_SECURE`, no backup and the separate RDP button. Background
  monitoring and an offline last-known bar are out of scope.

The deployment owner must confirm the remote-control product, PC, phone and
access scope before live tests. Device installation, connectivity, TalkBack,
font scaling, resume, revocation and live freshness checks remain pending. The
review scope also includes signing and foreground-only handling of current data.
Record those results separately from the fixture runs.

## E3c offline authorization decision

[phone_meter_auth.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/PHONE_METER_TRANSPORT.md#L207) is an unwired decision function, not a server or a
verified authentication system. A future host injects three trusted adapters:
`resolve(connection)` returns exactly one connection-bound `Peer` or None;
`allows(node_id)` checks the node allowlist; and `lookup(token_id)` retrieves a
current `Credential` or None. The resolver must derive identity from the real
connection, never from a client-supplied node header. This code does not prove
that an adapter has done so. Missing, ambiguous, malformed or non-allowlisted
identity, malformed headers, invalid or inactive credentials, mismatched node
bindings and adapter errors all deny. An allowlisted node alone is insufficient.

The offline contract accepts exactly `Bearer <32 lowercase hex ID>.<64 lowercase
hex secret>`. IDs select per-phone credentials; the secret is compared with
`compare_digest`, and credentials are looked up on each decision so an updated
store can deny a revoked phone independently. Adapters must give reliable,
current revocation semantics; concurrency and in-flight request policy require
later review. No credentials are generated, provisioned, persisted or logged.
Credential repr omits its secret. Adapter implementations must also avoid logging
headers, credentials and peer identities. Errors are denied without being exposed.

This slice does not implement TLS, a listener, provisioning, secure storage,
Tailscale peer lookup or actual revocation administration. A connection-bound
Tailscale identity source, token generation and storage, adapter trust, races and
the threat model remain gates before integration. Synthetic fakes test the
contract only; they do not establish security or connectivity on real devices.

## E3c offline transport boundary

The unwired server decision accepts only `GET /v1/meters`, an empty body, a
single `Authorization` header and a single `X-Meter-Request-ID` containing 48
lowercase hex characters. It rejects duplicate headers, transfer encoding,
nonzero content length and malformed or over-limit input. Headers are limited
to 24 entries and 4096 ASCII bytes after decoding; the eventual HTTP adapter must
also enforce limits while reading raw input, including request line and framing,
and enforce deadlines before calling this function. Responses have fixed status,
`Cache-Control: no-store`, JSON content type and exact content length; failures
have an empty body. Authorization and connection-bound identity are checked on
every request. The retained exporter supplies bounded correlated responses, so a
repeated request cannot refresh a source observation or extend its lifetime.

The Android fixture boundary uses injected transport and time. Live acceptance requires a network adapter.
A real adapter must verify TLS and the expected peer before sending the bearer
credential, prevent redirects and caching, enforce deadlines and size limits
while streaming, and close connections on all failures. Trusted identity and TLS
results in these fixtures are injected claims, not evidence of real certificate
or peer verification. No listener, provisioning, secret storage, background
polling or device setup is implemented or validated by this slice.

## E3d offline foreground lifecycle

`MeterLifecycle` is an unwired pure-Java coordinator with injected monotonic clock,
serialized scheduler, transport and view. It clears on pause and before resume,
starts at most one exchange, schedules polls 20 seconds apart and times out at
five seconds. It rechecks freshness before drawing and at the adapter-provided
earliest expiry. Epochs reject replies after pause, a new foreground session or
timeout. A timed-out exchange stays in flight until its completion callback, so
an unresponsive adapter can prevent further polls rather than allowing overlap.
Clock errors or rollback fail closed. The fake scheduler and transport exercise
these rules without a device, threads, network or real credentials.

This does not connect `MainActivity`, provide a scheduler or network adapter, or
establish device behavior. A future adapter must serialize callbacks on the
lifecycle scheduler, enforce the deadline, eventually deliver completion, and
supply the earliest per-row or snapshot expiry using the existing `MeterClock`
freshness rules without extending evidence. That adapter and its integration,
as well as the E3c trust, storage and device gates above, need separate review.
No screen fixture exists for this unwired coordinator; its offline state outcomes
are: fresh -> draw after recheck; expired/failed -> clear; paused -> clear and
no polls; timed out -> clear and wait for the old exchange to finish.

## E3c WhoIs identity fixture spike

`tests/test_phone_whois_fixture.py` models a candidate resolver behind a fake;
it does not implement LocalAPI access, a listener, socket provenance, or a
Windows permission check. The injected connection's `direct_verified` flag is
an assumption in the fixture, not a security guarantee. A real host must use
the actual accepted connection's peer address, establish that it is a direct
Tailscale peer on a trustworthy path, and reject proxies, client-supplied
forwarding headers, ambiguous mappings, and stale or unavailable identity.
It must not fall back to a user name, numeric node ID, IP address, header, or
cached identity when lookup fails. The test uses the returned `Node.StableID`
as the node binding and retains the separate per-phone token check.

The fake covers permission denial, absent service, errors, timeout, non-200
responses, malformed/missing identity, unsuitable peer addresses, proxy claims,
and a token presented from a different node. It uses no live Tailscale calls.
Windows LocalAPI discovery and access control, actual response schemas, peer
address provenance across Tailscale paths, stable-ID lifecycle, timeouts and
revocation races remain unverified gates for a separately reviewed integration.
Live device acceptance remains pending. Tailscale’s [WhoIs handler](https://github.com/tailscale/tailscale/blob/main/ipn/localapi/localapi.go)
checks read permission and handles an address; its behavior and Windows access
must be validated against the version actually installed before use.
