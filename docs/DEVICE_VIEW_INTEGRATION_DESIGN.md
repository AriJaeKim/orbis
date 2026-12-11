# Device view integration: proposal for review

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DEVICE_VIEW_INTEGRATION_DESIGN.md)

**Status: design proposal.** Nothing in this document is wired into the app. The proposal assumes a Settings mount, a local desktop pairing authority and read-only scope; implementation, wiring and live reads each need separate review. All 20 runtime scenarios below are not_run, and each names the isolated fixture inputs needed to reproduce it.

## Mount and lifecycle

Mount a Device card in the existing Settings scrolling page alongside its integration panels. SettingsScreen owns the Device controller and view; App owns the screen. App.show_screen already calls on_show/on_hide, and F5 calls the current screen's refresh. Build lazily with Settings; show unavailable without source access during construction. On show request refresh; on hide stop timers and invalidate pending callbacks; on return start a new generation and refresh. Only the Tk thread touches widgets. Before App._destroy destroys root, dispose any constructed Device controller, cancel timers, invalidate callbacks and release subscriptions. Disposal must be idempotent; preserve existing close confirmations and Both shutdown ordering. A cancelled close leaves the view usable.

The existing SyntheticDeviceSnapshotHost and panel accept synthetic dicts and retain synthetic labels; the bytes presenter is separate. Use them only for an explicitly labeled fixture preview. Never pass real data through the synthetic decoder or relabel it synthetic. A real view requires a separately reviewed real-source decoder, minimal model and host, or an explicitly reviewed separation of shared rendering from provenance.

No process helper is proposed. If a later approved source needs one, first define owner, process identity, tracked descendants, reporting, cancellation, deadlines, and shutdown including unresolved descendants. Existing direct-child reporting is not proof of descendant cleanup. Surface unresolved shutdown rather than claiming success; the descendant-report contract remains deferred.

## Source and authority

The proposed source is the local desktop pairing authority, which must own a coherent registry and produce bounded versioned snapshot bytes to the local UI. The actual owning component, named owner, endpoint, storage, lock protocol and authenticated local-owner identity are not yet identified or verified. They must be named and reviewed before real-source implementation. Absent or unverifiable source means unavailable, never verified empty. The Android LinkStore stores a phone-side link; it is not evidence of a desktop registry or revocation authority. Earlier companion_store and cache descriptions are proposals, not established implementation.

The authority owns atomic reads, generation, durable writes and authentication decisions. A read-only adapter off the UI thread accepts a bounded complete response from the approved local-owner channel, validates provenance and schema, and provides an allowlisted presentation projection. Review transport, identity, access controls, source identity, byte limit and error semantics first. Fail closed if any are unverified. Keep credentials and keys out of UI, logs, clipboard and errors; show only approved device fields, treat names as text, and never echo raw response or exception text. A list describes a snapshot, not proof that a prior session ended.

The proposed Device view is read-only. Removal is out of scope and would require a separate design review with local-owner authorization, durable commit, concurrency, cache invalidation and uncertain-result contracts. Paired channels must not gain removal authority. Do not automatically retry a possibly committed operation. A successful removal requires verified durability and revocation; a five-second in-flight deadline is unproven.

## Refresh and staleness

Propose one request at a time, on show and F5 and every 30 seconds while visible, coalescing requests. Tag requests with source identity and generation; discard late results after hide, source change, disposal or newer generation. Re-evaluate freshness even when reads fail. Use a testable clock and monotonic elapsed age, with explicit sleep/resume, invalid clock, future timestamp and source-change handling; revalidate on resume.

Proposed real policy, awaiting approval: fresh only for age below 300 seconds; equality is stale. This matches the synthetic model but does not approve real-source behavior. Failure, malformed or partial input, changed source or unverifiable time becomes unknown; expiration becomes stale. Neither state displays a current count or asserts empty. Historic data, if retained, must be labeled historical. Only a complete verified fresh zero-row snapshot can be called verified empty. Refresh does not change access.

## Runtime scenarios and evidence

### Stage B offline fixture contract

[device_source_contract.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DEVICE_VIEW_INTEGRATION_DESIGN.md#L31) is unwired and accepts only an injected fixture transport, fixture identity and clock. The transport returns identity, trusted and complete fixture flags plus bounded versioned JSON bytes; these flags are test inputs, not evidence of an authenticated real owner. Strict schema validation rejects duplicate keys, unknown fields, malformed/partial data, duplicate IDs and excess size. Its only output is an unknown/stale state or a count for a complete fresh fixture; IDs, raw responses and exceptions never leave it. Request generations invalidate late results on a new request, identity change or disposal. Fixture time is in a caller-provided monotonic domain including elapsed sleep; rollback invalidates the clock until explicit source reset. Future timestamps are unknown and age >= 300 seconds is stale. A future real adapter must separately establish authenticated identity, transport completion, schema, clock and sleep behavior; these fixture conventions do not establish them. The Stage A gate remains default-off and this module creates no reads, timers or UI wiring. The 20 runtime scenarios remain not_run.

The table below defines these 20 scenario IDs and the isolated fixture inputs each one needs. All are not_run. Static checks and visual review only establish offline evidence. The stages below are proposals, not permissions: A lifecycle and isolated presentation, B named source and isolated actual-reader integration, C separately authorized local-owner mutation/auth, D permitted interactive and visual review. Use isolated fake identities and credentials, never production. Evidence is required from the actual implementation.

| Scenario | Stage | Steps and evidence required |
| --- | --- | --- |
| verified-empty | B | Return a complete verified zero-row snapshot; capture actual reader and verified-empty view. |
| unverifiable-list | B | Inject missing, malformed, unreadable, partial and stale reads separately; capture unknown/stale UI and no-write trace. |
| display-allowlist | B | Inject fake secret sentinels into unrelated fields and failures; capture UI, logs, clipboard and errors against approved schema. |
| cancel | C, D | Open fake-device confirmation; cancel and Escape; capture unchanged store and no revocation call. |
| write-failure | C | Fail before durable replace; capture no success, uncertainty and retained row. |
| commit-result-uncertain | C | Lose acknowledgement or verification after possible commit; capture uncertainty and no automatic repeat. |
| removed-vs-remaining-auth | C | Remove fake A in isolated actual store/auth fixture; show A refused and B accepted after durable commit. |
| last-device | C | Remove sole fake device; show verified empty only after durable removal and revocation evidence. |
| paired-channel-refusal | C | Request self and other removal over fake paired channel; record refusals and unchanged store. |
| concurrent-pair-remove | C | Interleave adding C and removing B under actual lock protocol; inspect final A/C without B. |
| concurrent-list-remove | B, C | Interleave list and commit; show coherent generations and no unverified current state. |
| lock-failure-timeout | B, C | Inject unavailable lock and timeout for read and removal; capture unavailable UI and isolated before/after store bytes. |
| crash-recovery | C | Inject crashes before/during/after replace and before acknowledgement; inspect recovered storage, unrelated rows and UI. Requires authorized subprocess harness. |
| same-tick-cache-change | C | Replace isolated generations with matching size/times where supported; demonstrate actual auth cache refuses removed identity after its documented boundary. |
| owner-channel-boundary | C | Compare local-owner and unsupported/non-owner requests; record authorization decisions and mutation trace. |
| stale-age-boundary | A, B | Inject clock at 299.999, 300 and 300.001 seconds; capture actual evaluator and approved comparator. |
| source-change-and-clock | B | Change source and inject invalid, unknown and future timestamps separately; capture invalidated freshness and unknown view. |
| inflight-deadline | C | Block a fake request authenticated before removal beyond proposed five seconds; measure actual cancellation/deadline and future auth refusal. Do not claim an unenforced bound. |
| dialog-keyboard | C, D | In a permitted interactive test, open, tab, Escape, cancel and reopen; record focus on Cancel, nondefault destructive control and named target. |
| layout-theme | D | Render the Device card from the synthetic fixture host at 360px width in the light and dark themes; record clipping, contrast and focus. No rendering is claimed. |

Stage A cannot prove live registry, authentication, removal or access. Independently test navigation, F5, hide/show, in-flight races, sleep/resume, repeated dispose, cancelled close and quit while busy. Any process helper also needs descendant-report evidence.

## Decisions and rollback

The proposal specifies Settings, the local desktop pairing authority and read-only scope. The concrete source component and named owner, local-owner authentication and privacy schema, and freshness boundary remain to be identified and reviewed before real-source work. Any later mutation needs separate approval. Put any integration behind a default-off gate: gate-off stops reads, cancels timers, discards pending results and removes current claims. Verify gate-off and shutdown with isolated fixtures. Revert wiring and adapter changes if necessary; rollback must never delete or mutate the registry. Reverting this document has no app effect.
