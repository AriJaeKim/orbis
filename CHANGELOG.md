# Changelog

All notable changes to Orbis are recorded here. Versions follow the `VERSION` file.

## [Unreleased]

### Daemon/Core

- **Collab blackboard HTTP & MCP:** Exposed `blackboard.sqlite3` over `GET`/`POST /v1/blackboard`, `POST /v1/blackboard/ack`, and MCP tools `blackboard_post`, `blackboard_read`, and `blackboard_ack` (77 canonical MCP tools total), with ordered delivery and expired backlog lease fencing. (#892, #902)
- **SQLite WAL & idle CPU:** Migrated daemon state to SQLite WAL with `0.9` rollback snapshots, bounded reader caches, corrupt derived-index quarantine, on-demand HTTP listener wakeups, bounded connection reuse, and lower idle CPU and ESTOP admission latency. (#885, #888, #895, #904, #907, #915, #942, #959)
- **OBP/1 WebSocket sync:** Added OBP/1 frame and scalar delta codecs with golden vectors and `/v1/sync/stream` WebSocket sync with TLS 1.3 session resumption. (#882, #905, #920)
- **Binary diagnostics & version:** Added `fw-daemon --version`, build-frame stamping across native binaries, and `GET /v1/diagnostics/binaries` (`fleet-watch ops diagnostics-binaries`). (#917, #924)
- **Pacing & caps:** Honored explicit per-provider `hard_cap_pct` up to `95%` in worker dispatch and slot refill (`85%` default when unset), hardened clock-skew-immune quota window validation and monotonic burn-rate intervals, and rejected stale or invalid `team_gate.json` snapshots in `/v1/live`. (#871, #910, #931, #955)
- **Async build hygiene, RAG & Coach:** Moved `POST /v1/hygiene/run` sweeps to background workers with persisted root/child cursors, bounded local Git reads and RAG retrieval (skipping cue-free lookups and capping first-turn pointers at 1,536 bytes), added session SHA-256 RAG dedup in hooks, and added SimHash-64/BM25 Coach pre-proposal dedup. (#869, #872, #891, #906, #912, #954)

### CLI & MCP

- **21 CLI commands:** Standardized CLI JSON envelopes and exit codes and added `fleet-watch completions` and `fleet-watch config`. (#893)
- **Compact & deferred MCP:** Defaulted `fw-mcp` to compact text responses without duplicate JSON and deferred MCP tool discovery (`tool_search` / `tool_call`) with ranked compact signatures. (#867, #897, #920)

### Security/Auth

- **Private push alerts & webhooks:** Added revocable opaque push registrations (`POST /v1/push/register`, `POST /v1/push/unregister`), signed webhook triggers with bounded retries, SHA-256 audit-chain verification in `doctor`, and ONNX artifact SHA-256 pinning with canonical path checks. (#886, #896, #909, #914, #922, #953)

### Web/Desktop/Mobile

- **Four-tab navigation:** Consolidated navigation into `Now`, `Chat`, `Work`, and `System` across Web, Desktop, and Expo Mobile, starting `Now` with three static requests and blocking inline scripts. (#877, #878, #880, #900, #908)
- **Desktop IPC & HUD:** Restricted desktop IPC, added tray navigation, and sent compact XREAL HUD diffs. (#911)
- **Android native shell:** Opened `com.fleetwatch.app` on native `Now` with Keystore session storage, staged verified dashboard generations, UnifiedPush alert deduplication, and VPN reconnect hardening. (#883, #884, #886, #898, #923, #930, #953)

### Tooling/CI

- **Service templates, benchmarks & lints:** Added opt-in `deploy/systemd/orbis-daemon.service.txt` and `deploy/launchd/com.orbis.daemon.plist` user service templates, `tools/perf_v0100` paired benchmarks, `tools/ai_lint` static checks, generated `docs/ERROR_CODES.md`, and zeroed internal module wiring debt. (#875, #889, #914, #916, #927, #950, #956)

## [0.9.0] - 2026-12-31

**Before you upgrade:** The daemon now offers stable releases only. Drafts, prereleases and tags marked `dev`, `rc`, `beta`, `nightly` or similar no longer appear as updates. The new collab blackboard is storage only, with no API or caller until `0.10.0`.

### Daemon/Core

- `/v1/models` caches results for a limited time and shares concurrent loads. `POST /v1/models/refresh` requests fresh data. Orbis also caches `ModelRegistry` reads and `/v1/local-llm/status`, and guards RAG and Colab probes against panics. (#855)
- Warm `/v1/projects` summary scans run without the lock. `/v1/live` sends compact schedules, hides prompts from `ui:read` clients and accounts for alert bands in ETag checks before returning 304. Schedule overflow drops the oldest entries first. The Markdown renderer blocks attribute injection. (#858)
- **Windows Local LLM:** With default Local LLM settings on Windows, the Local LLM status and Start button use the installed Colibri profile (`qwen4-35b-a3b-colibri`). An incomplete installation reports `colibri_unavailable` and Start stays disabled. Custom settings and `QWEN4_BACKEND=llama` keep llama.cpp. (#418)
- **Token Economics pricing:** Models with prompt-size price tiers are priced per call. A total that combines several calls above the lowest tier keeps the provider-reported cost or stays unpriced. Orbis no longer guesses a tier for it. (#845)
- **Backlog paging:** `GET /v1/backlog` accepts `cursor` and returns `next_cursor`. Pages seek by rank, priority and sequence instead of skipping rows. Offset paging still works, and the web panel still uses it. Pruning uses indexed boundaries. (#836)
- **RAG:** FTS5 queries are bounded and can be interrupted. BM25 order is kept. Incremental merges are tuned, managed vector shards use WAL, and RAG stats read one SQLite snapshot. (#845, #837, #830)
- **Collab blackboard (storage only):** `blackboard.sqlite3` is a SQLite WAL store with row caps, TTL expiry and a SimHash loop breaker for repeated posts. Database maintenance covers it. No `/v1` route, MCP tool or client uses it yet. (#846)
- **Rollback safety:** Context policies, the prompt journal and onboarding grants are protected across rollbacks. Context-policy v3 upgrades are journaled, recover after an interruption and fail closed on a stale or unknown journal. A policy with a newer schema is left unchanged. (#853)
- **Schedules:** Schedules apply the step-down ladder and keep it across restarts. Shared step-down releases are kept, and idle disabled ladder locks are skipped. Schedule previews use the correct offsets and cron day matching, and late failures are recorded. Schedule admission, output writes, provider outage budgets and PR watch handle failures more safely. (#813, #815, #809, #848)
- **Dispatch and quotas:** Classifier and doctor probes have time limits. Exhausted quota readings are kept, active delegates are retained, and dispatch filters models by capability. Captioned media stays off text-only routes. Restricted CLI effort levels need a fresh quota forecast. (#844, #821)
- **Refill and claims:** Automatic burn refill runs only when live quotas allow it and reports actual admissions. Claim Git probes are fenced, refill timers are stable, delivery-ledger integrity is checked, stale CPU deltas expire, and JSON help returns the correct exit code. Pro routing offload targets are honored, and per-model burn overrides are reported. (#828, #847, #818)
- **Auto and Coach:** Auto reports deterministic domains, and GLiClass suggestions need a probability margin. Coach lesson activation needs verified pins. Coach SQLite rows are immutable, with replay guards and matching deduplication. Coach overrides are filtered. (#825, #831, #829, #849)
- **Polymath research hook:** The opt-in `polymath_research` hook names enabled Polymath Packs that match a prompt, once per session. It replaces the need for a scheduled Polymath loop, which stays available and off by default.
- **Compression:** HTTP and ZIP compression use zlib-rs. Response compressors are reused. (#835, #830)
- **Turn tracking:** Orbis rechecks the newest active turn, counts late activity and respects UTF-8 boundaries. (#826)

### Security/Auth

- Exports and logs redact `orb_v1.` tokens and `pairing_code` values. Operators can set `ORBIS_HOST_CPU_CEILINGS` and `ORBIS_HYGIENE_EXCLUDED_DIRS`. `rust_live_doctor` checks the HTTP port and `install.ps1` verifies downloads. (#859)
- Encrypted mobile device keys survive restarts, expire after 90 idle days and can be revoked individually. Peers renew sessions with Ed25519 signatures. Browsers verify saved sessions and show when a connection cannot be confirmed. (#860)
- **Update channel:** Update notices and signed program-slot selection share one stable-channel policy. It rejects drafts, prereleases, invalid SemVer and development tags. Notices are cached per channel in `updater-channel-notices.json`. (#850)
- **Operator audits and installers:** Operator outcomes are recorded durably, with filtered audit text. The Windows and POSIX installers were hardened, and the Windows installer broadcasts `PATH` changes. (#850)
- **Credential masking:** Redaction masks obfuscated, encoded and incomplete credentials. Write scans inspect install scripts, npm lifecycle scripts and hook edits. (#831)
- **Hooks and guards:** Hook waits are bounded and follow timeout policies. Guard configuration errors are reported. Hook installs are serialized. Config sync ignores stale cycle outcomes and leaves toggles unchanged when sync state cannot be saved. The Git guard inspects commands run through `git for-each-repo`. (#849, #827, #810, #806)
- **Threat patterns:** Skills guard, threat patterns and the provenance ledger share one pattern registry. (#594)
- **Trace history:** Stored traces no longer keep home directory paths. (#845)
- **Colab CLI login:** `fleet-watch colab login` uses a Google Desktop OAuth client with S256 PKCE on a loopback port. It stores tokens in the owner-only file `~/.orbis-colab/oauth.json`. `colab status` and `colab teardown` check account idle through the daemon. (#851)

### Orchestration/Peers

- Set Burn Time Goals per provider or model in the dashboard. Dispatch and slot refill use `by_deadline` to target a deadline or `to_on_pace` to return usage to pace. (#857)
- **Peer reconciliation:** Dense ranges are compared by SHA-256 fingerprints, and matching halves are skipped. Peers that reject the probe fall back to sketches. `POST /v1/peers/reconcile` is an alias of `POST /v1/peers?scope=reconcile`. Records are validated per key. The signed JUnit receipt and mutation canary toggles reconcile as read-only metadata and never change local policy. (#843)
- **Research proposals:** `POST /v1/backlog/propose` stages proposals for review. They join the runnable backlog only after review. (#812)
- **Cross-client delegation:** Delegate launch and model IDs match across Web and Desktop. (#852)
- **CI self-healing:** Budget settlement, log classification and repair diff checks were hardened. (#823)

### Web/Desktop

- **Desktop event stream:** Desktop receives daemon events through a Tauri `Channel` instead of polling. It reconnects with backoff from the last applied event and reloads threads and delegates after a reset or lag. (#840, #852)
- **Desktop state directory:** Desktop resolves the state directory the same way as the daemon. Dev builds have less debug info. (#840)
- **Rich media on Desktop:** Desktop renders media, HTML previews and artifact cards. RichText keeps emphasis across code, links and lines. (#802, #807, #808)
- **Thread clearing:** Web and Desktop threads offer Clear & Restore and Clear Context. (#725)
- **Home:** Web and Desktop have Home cockpits with quick access. Home shows live active prompt counts, uses aligned five-hour reserve limits and keeps focus across polls. Desktop shows Keep free (5h) % and warns above 50%. (#817, #819, #833, #832, #824)
- **Themes:** All four interface styles derive from the active theme palette on Web and Desktop. (#814, #816)
- **Web event stream:** Browser tabs share one dashboard event stream. (#834)
- **Global Agent Rules:** A 401 on load or save keeps unsaved edits. After sign-in, the panel asks you to save again or reloads. (#852)
- **Web fixes:** The slash composer, demo isolation, unread state and CSS boot path were hardened. The ESTOP banner shows when it should, and SSE resumes correctly. Dashboard styles and scripts moved into ordered bundles. (#838, #852, #854)

### Mobile

- **Drafts:** Unsent drafts, including uploaded file IDs, are saved in local SQLite for each host. They survive restarts and host switches. If a message cannot be queued, the thread keeps a recovery notice with its text. (#839)
- **Delivery:** Queued messages stay with their host. Reconnecting starts a new delivery epoch, so a delayed message cannot steer a later turn. (#839)
- **Android:** Interrupted APK updates are recovered, WebView renderer retries are bounded and lifecycle callbacks are guarded. (#839)

### Tooling/CI

- **Release checks:** CI checks native notice packaging, catalog proofs, mobile and APK builds, and versions. (#841)
- **Test runs:** `tools/verify.py` runs the Web and Android Node tests. PRs validate fresh references, and Windows smoke tests run in parallel. (#380, #442)
- **Docs:** Added a Diataxis documentation index and archived retired Python notes. The feature catalog covers the changes above. README and the release checklist list 19 CLI commands and 79 desktop IPC commands. (#842, #805, #822)

## [0.8.2] - 2026-12-29

**Before you upgrade:** `0.8.2` reads `0.8.1` state without a migration. This build cannot confirm an owner on the computer, so secret prompts (`request_secret`) fail at once with `503 owner_confirmation_unavailable`, and T3 approvals and questions must still be answered in T3. The command guards block or ask about more commands. Before going back to `0.8.1`, follow the [rollback steps](docs/RELEASE_CHECKLIST.md#5-rollback-procedure): `0.8.1` ignores the limits saved by Set up this computer.

### Approvals, replies & secrets

- **T3 approvals and questions:** Web, Desktop and Mobile have cards for the requests T3 is waiting on. Replies need a signed-in browser whose owner was confirmed on that computer. No build can confirm an owner yet, so replies are refused and the mobile inbox is read-only.
- **Secret prompts:** Requests nobody can answer are refused at once instead of waiting up to 10 minutes. Collecting a secret needs a one-time claim, and secret files are written only after their owner-only permissions are checked.
- **Browser login setup:** The login card shows the terminal command, `fleet-watch auth init`.
- **Send as Queue:** Chats and Orbit offer Send as Queue when a full-access T3 thread cannot be steered.

### Linked computers

- **Set up this computer:** The CLI (`fleet-watch onboard`), Web and Desktop show a plan of what this computer will share, apply it after review, and check whether a handoff would be accepted. A saved setup limits which computers may send work, and for which projects, providers and models. An unfinished setup refuses linked work.
- **Fleet refresh:** Peers refresh independently and skip resending unchanged agent history.

### Routing & pacing

- **Catch Up:** A provider behind weekly pace gets priority and parallel streams until it reaches pace. Saved caps and five-hour reserves still apply and can now hold workers that previously started.
- **Model ranking:** Automatic routing ranks all enabled models by tier, capability, quota, burn settings and supported effort. Tier rules can pin models found by discovery.
- **Model drift alerts:** Orbis reports new models and changes to effort levels or option names. Webhook delivery is opt-in through the API.
- **Account Watch triage:** Auto threads with `always_delegate` on can send posts to a read-only research worker.

### Chat & media

- **Media in chat:** Web chat adds an image gallery, audio and video players, a PDF viewer, sandboxed HTML previews and artifact cards. Mobile adds an image lightbox, attachment, HTML preview and artifact cards. Mobile opens Orbis Web for audio and video playback.
- **Local media streaming:** The daemon streams local audio and video with seeking and checks file signatures. Files whose contents do not match their type may be refused. Direct uploads accept up to 64 MiB of video and 32 MiB of audio.
- **Thread list:** `/v1/threads` polls share one scan, and refill planning no longer runs on the heartbeat. The web drawer shows threads before child summaries and keeps its rows when a refresh fails.

### Safety & recovery

- **Stricter command guards:** The shell and protected-branch guards find dangerous commands behind more Bash and PowerShell syntax, such as aliases, here-documents, `eval`, `xargs`, computed scripts, Git settings, and command options of `tar`, `ssh`, `sed`, `awk`, `perl` and `vim`. When a guard cannot read a command to the end, it asks. It also asks when `awk`, `perl`, `vim`, or a computed PowerShell type or alias path runs a command that is only known at run time. The guards read text and are not a sandbox.
- **Colab and search settings:** Clear Lock limits how long it waits for a stalled probe and keeps the lock until the provider confirms zero sessions. Fleet and Settings keep edits made while search settings are applied or refreshed.
- **Install and local files:** A failed macOS or Linux install restores the previous files. Editable JSON settings accept a UTF-8 byte order mark. Daemon logs rotate at 1 MiB with one backup.
- **Build cleanup:** Orbis can remove idle Cargo outputs and clean, merged worktrees in folders you list. It is off by default.

### Tooling

- **Smaller agent payloads:** `orchestrator_capabilities` has a `summary` view, live, fleet, schedule, handoff, approval and doctor reads have compact views, and review briefs group callers by file.
- **Release patches:** The patch builder streams files from the previous release ZIP instead of holding them in memory.
- **Architecture map:** The map is generated from separate fragments to reduce merge conflicts.

## [0.8.1] - 2026-12-29

**Before you upgrade:** Upgrading from `0.8.0` to `0.8.1` preserves existing state and peer-wire formats (upgrade linked computers together before saving `0.8.1` routing tiers, model pins, or efforts, as `0.8.0` peers reject config sync snapshots containing new tiers with `unsupported_config_field` and new model pins or efforts with `invalid_auto_routing_model_for_tier` / `invalid_auto_routing_effort_for_tier`). Two behavioral changes take effect immediately: previously saved Pro Routing Rules now execute in Auto dispatch when enabled, and Burn mode now enforces the 85% hard cap across all worker paths. Downgrading from `0.8.1` back to `0.8.0` requires restoring built-in `light`/`standard`/`complex` rules with `0.8.0`-compatible models/efforts and removing any saved `classifier_label` policy fields first; see the [v0.8.1 release checklist](https://github.com/AriJaeKim/orbis/blob/v0.8.1/docs/RELEASE_CHECKLIST.md#5-rollback-procedure).

### Routing, model catalog & pacing

- **Live Pro Routing Rules & sundowned model resolution:** Saved `auto_routing_rules` now load with `enabled: pro.enabled` and steer Auto dispatch in order (trying primary and fallback models before tier defaults), resolving `sundowned`/`superseded_by` model IDs while keeping legacy IDs available as explicit pins and carrying saved legacy `burn_mode_models` choices over to their successors. Effort levels are clamped to discovered model capabilities when available, and `ml_target` allows eligible Claude targets under ML isolation.
- **85% burn cap & live step-down ladder:** Worker pacing now enforces the 85% hard cap even in Burn mode, `step_down_enabled` drives a live ladder that offloads light work to unmetered providers when available, then lowers effort before failing over, downgrading models, or holding work, the dashboard warns when `reserve_5h_pct` (`Keep free (5h) %`) exceeds 50%, and `doctor` flags a missing RAG index in an explicitly selected state directory.
- **GLiClass labels & high-risk policy narrowing:** Local ONNX `/v1/auto/classify` sends descriptive `classifier_label` prompts to GLiClass, stops offering `high_risk_sensitive` as a classifier choice, and narrows `ach`, `patient`, and `contract` matching in the deterministic high-risk policy rules.

## [0.8.0] - 2026-12-28

**Before you upgrade:** Upgrade linked computers together and keep their system clocks within 5 seconds of each other so peer metadata reconciliation stays consistent alongside backlog-claim failover and signed configuration sync. See the [v0.8.0 release checklist](https://github.com/AriJaeKim/orbis/blob/v0.8.0/docs/RELEASE_CHECKLIST.md#4-upgrade-to-080) for upgrade and rollback steps.

### Linked computers & failover

- **Backlog claims follow the failover lease:** When `backlog_main = lease_leader` is set, claims replicate with the active failover lease, closed tasks on a takeover host are no longer re-offered, and claim fencing numbers never decrease when merging peer records.
- **Signed configuration sync & peer metadata reconciliation:** Linked peers sync configuration snapshots and deltas over signed peer requests, and signed config archives can be exported and previewed on the same computer; peer metadata reconciliation rejects peer timestamps more than 5 seconds ahead and records which peer's value won for each reconciled backlog metadata record.
- **Cross-PC handoffs & peer routing:** Handoffs survive restarts, retry cancellation after restart, reject replayed checkpoints on expired standby copies, and clear dropped mirror flags. Peers route by measured latency and fence stale schedule writes and retries.

### Web, Desktop & Mobile

- **Unified 0.8.0 interface:** Consolidated navigation across Settings, Chats, Usage, and fleet maps, with Material 3 appearance, linked chats, and live daemon trace inspection.
- **Chat & dashboard reliability:** Confirmed sent prompts before updating history, preserved new Orbit drafts across chat switches, paused mobile queued follow-ups when failure persistence fails, cancelled in-flight chat loads when returning to an open chat, and confirmed Maximize Usage writes with the daemon before reporting saved.
- **Android & Desktop hardening:** Added offline host switching and VPN/network reconnect recovery on Android, closed stale Android bubbles and late WebView cookie writes, and guarded Desktop settings, update checks, approvals, keyboard focus, and modal accessibility against stale refreshes.

### Colab, usage & search

- **Managed Colab leases & per-runtime CU limits:** Rejected launches release reservations while uncertain timeouts keep them until verified. Clear Lock checks local owners, profile locks, and remote sessions before retiring a lease, and daemon restarts preserve lock state and redacted errors. The dashboard accepts a per-runtime CU limit (blank defaults to 10 on T4, 25 on L4, 50 on H100/A100/G4).
- **Bounded binary search & pacing:** Binary search retains only requested results in memory and reports index sync failures. Team Gate decisions and quota windows are validated across readers, and automatic burn guards against clock skew with monotonic schedule timeouts.

### Performance, security & tooling

- **Local Git, caching & context trimming:** Switched Git inspection to local reads, added HTTP caching, cut idle dashboard redraws, and trimmed resource snapshots, delegation briefs, and wave reports.
- **Install, MCP & release hardening:** Masked home paths in `doctor --json` by default, restored Windows installs on copy failure, verified signed release history and patch bases, and shortened oversized MCP answers under low `--max-output-bytes` instead of returning an internal error.

## [0.7.0] - 2026-12-26

**Before you upgrade:** Upgrade linked computers together. `0.7.0` failover leases last 32 seconds and `0.6.0` accepts only 45, so schedules and refills stop in a mixed group. Rolling back needs a few steps first; see the [v0.7.0 release checklist](https://github.com/AriJaeKim/orbis/blob/v0.7.0/docs/RELEASE_CHECKLIST.md#5-rollback-procedure).

### Automatic work

- **Burn-only projects:** A project pool can refill all the time or only while a provider is behind its weekly pace. Refill pauses when the backlog has nothing to claim.
- **Refill follows live usage:** Refill starts one worker, measures what it uses per hour, then sets how many can run from the weekly budget, the five-hour reserve and the time to reset.
- **Refill workers can edit files:** Workers for tasks that change code no longer start in a read-only workspace.
- **Refused starts no longer strand a task:** With failover on, a refill that is refused before launch, or a scheduled run that waits for a busy console, can be tried again.
- **Long runs on linked computers:** A refill worker on another computer is followed until it ends. A healthy long run is no longer marked as in review.
- **File conflicts between tasks:** Before leasing a task, Orbis checks its file scope and test-merges the branches. Overlaps in generated files are allowed; others get `409 file_scope_conflict`.
- **Merge trains:** `plan` orders open pull requests that combine without conflicts and `build` makes one test commit from them, over HTTP and the CLI. Neither merges anything or runs CI.

### Linked computers

- **Failover clock:** Failover time keeps counting during sleep and ignores clock changes. A Cloudflare R2 bucket or private GitHub repository can optionally give the deciding vote.
- **Claim numbers:** Each backlog claim has a number that goes up. An older number is refused with `409 stale_fencing_token`.
- **Signed requests:** Linked computers can verify requests against pinned Ed25519 keys and either log or refuse failures. Logging is the default.
- **Live threads in Fleet:** Fleet groups running threads and delegates by computer.
- **Tailnet connections:** Peer calls reuse TLS settings, support Tailscale IPv6 addresses and can keep connections open. Settings sync skips unchanged data.

### Security

- **Saved secrets are encrypted:** Stored secrets and new computer keys are encrypted, and deleted database rows are overwritten. A `links.key` from an earlier version stays as it is, so `0.6.0` can still read it.
- **Scoped access tokens:** Bearer tokens can be limited to a scope.
- **Script approval covers the content:** A changed script needs approval again. On Windows, scripts run with memory, process and rights limits.
- **One rule for outbound addresses:** Previews, search, providers, connectors and MCP servers refuse cloud metadata addresses.
- **Secret check in shared notes:** Real passwords that contain symbols such as `%` or `$` are no longer mistaken for placeholders.

### Updates and recovery

- **Supervised daemon:** `fw-daemon --supervise` restarts the daemon after a crash. New service installs use it.
- **Signed update metadata:** `fleet-watch update --verify-tuf DIR` checks an update folder.
- **Settings recovery:** Settings are served from memory and roll back to the last good copy after repeated crashes. Two daemons sharing a state directory no longer overwrite each other's settings.
- **SQLite:** Databases use pooled connections, wait for locks and keep their WAL files small.
- **Account watch:** One invalid saved alert no longer stops all later checks. It is moved to a quarantine file.

### Usage, search and history

- **Fleet scorecard:** A local analytics store records pull request outcomes, CI changes and host samples, with CSV, JSON and weekly Markdown export.
- **Token costs:** Costs are summed in billionths of a dollar, with the higher rates for one-hour cache writes and fast mode. Every screen uses the same cache hit rate.
- **RAG engines:** Hybrid BGE-Small, 1-Bit Binary Compact and external HTTP engines can be selected. Searches for names such as `module::function` rank the exact match first.
- **Tool and subagent history:** Tool calls and subagent runs survive a restart, with secrets redacted. The default limits are 7 days and 64 MiB.
- **Web page tools:** `preview_snapshot` and `fetch_url` read public pages.

### Web and desktop

- **Custom providers show only what you entered:** Cards no longer fill in 25% or 40% for a missing reading. Deleting a provider also deletes it from the daemon, and a failed save shows the error with a Retry button.
- **Core check:** Settings > Core asks the address for `/v1/health` and says **Verified, not active** when it answers. The page keeps using its own daemon.
- **Settings search:** Matching cards, switches and provider tabs appear at the top.
- **Desktop:** The window pauses its refresh work while hidden. On Windows and macOS, closing it hides it to a tray icon.
- **Themes:** All presets share one set of contrast-checked colors, and `xreal-hud` is new.
- **Live streams:** Reconnects are spread out and resume when the page comes back online or into view.
- **Worktree deletion:** Large worktrees are removed from view at once and deleted in the background.
- **Windows installer:** Provider commands work when PowerShell blocks scripts.

## [0.6.0] - 2026-12-25

- **Android loads packed dashboard files:** The APK contains the dashboard page, scripts and styles. On each page load the app runs `HEAD /`, which keeps the session cookie current, and reads `GET /assets/manifest.json` from the saved server. It loads a packed file only when the server reports the same content hash. Everything else, including files changed by an upgrade or overlay, comes from the server.
- **Custom providers in the web chat:** Prompts to a saved custom provider, such as Unsloth, or to a Core that uses one, now carry the private daemon bearer connected in Settings, so the daemon uses that provider. If no bearer is connected, Orbis does not send the prompt and says how to connect one.
- **Gemini meter timeouts:** The `agy --help` check waits up to 30 seconds instead of 5 and no longer lets `agy` update itself. A failed check records its stage, duration, binary date and redacted error output.
- **One failed poll keeps the reading:** Codex and Gemini cards keep a recent reading through one timed-out or failed poll and say that the poll failed. A second failure in a row shows the error.
- **Provider cards show the real error:** Claude, Codex and Gemini cards name the meter error and show the last good reading with its time. Pacing stays on Hold while a reading is unknown or stale.
- **Copied sign-in files are cleaned up:** Orbis removes provider homes left by killed runs every 10 minutes, not only at startup. Homes in use are left alone.
- **Slow phone connections:** Request bodies get 5 to 15 seconds to arrive, depending on size, instead of half a second. A body that stops arriving for 4 seconds is answered with `408`. Native HTTPS enforces the same limits.
- **Faster dispatch checks for Gemini:** Orbis checks an `agy` build once, for at most 5 seconds, instead of before every dispatch, peer or delegate request. A check that gets no answer is retried after 30 seconds.
- **Steer a running chat:** While a turn runs, Web and Desktop keep the message box open and offer Steer and Queue. Ctrl+Enter (Cmd+Enter) steers. Each message shows **Steered** or **Queued** as the daemon reports it in `delivered_mode`. A refused message returns to the message box with the reason. Steer goes ahead of messages queued for the next turn. Running T3 threads offer the same controls on the web. Emergency stop refuses steers. API clients can also set `delivery_mode` (`steer` or `interrupt`) on `POST /v1/prompt`; the apps do not send it.
- **Account watch triage:** Each account watch turn now carries read-only triage instructions. Edit them in Settings > Account Watch, or with `triage_instructions` or `triage_instructions_path` in `/v1/x-watch`. Queued posts can include body text and media links from the feed. Links to private hosts are removed, and these turns no longer add workspace search results.
- **Faster first message:** `POST /v1/prompt` with `async: true` answers 202 before RAG runs. It can also create the chat with `create_thread`, so the web and Desktop send a new chat in one request, show the work card at once and show "Sent" on the 202. If the prompt is refused before it is accepted, the daemon keeps no empty chat and the web saves your draft. `create_thread` with an ID that another request used returns 409 `create_thread_exists`. Stop and ESTOP also work while RAG is searching, before a provider starts. Prompt traces add `accepted_at`, `rag_ms`, `spawned_at`, `first_event_at` and `first_token_at`.
- **RAG file walk limit:** When a symbol index is available, a prompt that does not mention files, notes, documents, meetings, summaries or logs spends at most 15 ms listing workspace files, then RAG uses what it found.
- **Chats open at the bottom:** Web and Desktop chats open on the newest message and keep your place when you have scrolled up.
- **Collapsed subagent pills:** Subagent activity starts as a compact pill with status and model; an expanded pill stays expanded during live updates.
- **Faster long chats:** Long chats and sidebars mount a bounded window with a control to load older items, live text updates once per frame, and hidden panels wait to repaint.
- **Faster dashboard polling:** `GET /v1/peers` and repeat `GET /v1/live` polls answer from memory and refresh in the background, so what they show can be one poll old. Settings changes, other mutations and `refresh=1` still rebuild first. `GET /v1/live?view=summary` returns status and counts for lightweight clients, with `304` while nothing has changed.
- **Faster first page load:** The daemon compresses the dashboard page at startup instead of during the first request.
- **RAG statement reuse:** Pooled SQLite readers keep a bounded set of prepared statements (16 on desktop, 8 on mobile, 4 on smart glasses).
- **Faster thread and delegate lists:** `GET /v1/threads` and `GET /v1/delegates` now return slim, paged rows from a cached index and no longer read every message log or delegate file. Thread rows leave out messages. Delegate rows leave out task packets, receipts and logs, and shorten the summary. Read `/v1/threads/{id}` or `/v1/delegates/{id}` for the rest, or pass `view=full`.
- **Subthreads are paged:** Thread lists and thread details return exact subthread totals, the running subthreads and the 20 newest others. Read older ones with `subthreads_limit` and `subthreads_cursor`, or with "Load older subthreads" on the web.
- **Experiment evaluation:** Epochs can pin their evaluation inputs with `eval_inputs_sha256`, and `heldout_case_floor` sets a minimum score for one held-out case. Split means no longer depend on score order.
- **Regression receipts:** Shard reports and cancellation records no longer take up places in the 25-receipt sample. The summary and panel show pass and fail counts by test lane, with `unknown` for receipts that name none.
- **Latency accuracy:** Doctor's soak percentiles use the same nearest-rank method as Orbis telemetry. Provider profiles report a missing timing as `null` and keep a measured 0 ms as `0`; zeros saved by earlier versions become `null`.
- **Retrieval telemetry:** Completed TreeIndex searches are now counted.
- **Model Drift:** Settings accept an exact five-point gap between enter and exit thresholds, and telemetry adds `baseline_samples`.
- **Task claims across computers:** One Main computer grants a timed lease for each backlog task, so two computers cannot start the same task. Agents claim, renew, release and complete tasks through HTTP, MCP (`backlog_claim` and four related tools) or `fleet-watch backlog`. A computer that cannot reach Main gets no lease. Linked computers must choose Main first (`fleet-watch backlog main`).
- **Slice splitting:** `POST /v1/backlog/split-slice` and `fleet-watch backlog split-slice` divide a slice into child tasks with optional file scopes. Tasks with overlapping file scopes in one project are not leased together. Repeating the split of a parent with unfinished children is refused.
- **Claims in the Backlog views:** Web and Desktop show the computer and remaining lease time, with a **Force Release** button.

- **Global emergency stop:** Adds `/v1/estop` and Web emergency-stop controls (Desktop reports when a steer is refused) so new prompts, steers, scheduled runs, and dispatch are blocked and idle warm processes are retired until cleared; already-running turns finish unless stopped separately.
- **Saved reasoning effort per thread:** Thread settings now persist reasoning effort per thread across sessions.
- **Web XSS escaping fixes:** Escapes untrusted dynamic strings rendered into dashboard HTML views.
- **Custom provider API key prefix enforcement:** Custom provider upserts and secret lookups require `ORBIS_CUSTOM_PROVIDER_KEY_*` or `FW_CUSTOM_KEY_*` environment variable prefixes across the daemon and Desktop so ambient system or built-in provider credentials cannot be probed or forwarded. Legacy entries remain listable and deletable with `api_key_status: missing`; to restore them, rename the environment variable to use one of those prefixes and re-save the provider.
- **T3 fresh-context watchdog and schedule admission hardening:** Adds a watchdog for T3 threads with a queued fresh-context restore (default: after the turn has run 15 minutes and been idle for 5 minutes), aligns scheduled admission with saved pacing holds, burn overrides, and pre-reset burn windows (failing closed on unreadable pacing state for non-lead runs), lets non-lead scheduled workers fail over across healthy providers when only a lead preference is set, and fixes `PATCH /v1/projects` workspace validation for existing canonical paths.
- **Live status policy enforcement and TLS socket options:** Enforces file and RAG disclosure policies on `GET /v1/live` with immediate cache invalidation on policy changes, filters peer local model lists by fleet sharing settings, and routes write timeout, nonblocking, nodelay, and read deadlines to active native TLS sockets.
- **Android and mobile security hardening:** In-app Android APK updates now require an `https://` server URL (`http://` over an active VPN is no longer accepted). Also tightens Android WebView/session handling, moves mobile secrets to device-only keychain storage (with v1-to-v2 key migration), disables Android backup, and replaces iOS arbitrary network loads with local networking only.
- **T3 chat, core, and release workflow hardening:** Fixes T3 chat cache/thread handling, provider ML calibration isolation, and `release.yml` `!cancelled()` job guards.
- **Documentation, catalog, and receipt retention parity:** Syncs README counts, `docs/FEATURE_CATALOG.md`, `docs/ARCHITECTURE_MAP.md`, and `tools/storage_retention.py` receipt retention bounds with live daemon stores.

## [0.5.1] - 2026-12-22

- **Background permissions now default to full access:** Scheduled, direct, ad hoc and interactive runs start Antigravity, Claude, Codex and Gemini CLIs with full access unless a managed limit, a permission you chose for the thread, Plan, read-only or calibration lowers it. X watch turns start with auto-accept edits. Scheduled Antigravity runs no longer stall on unanswerable tool prompts. `supervised` saved before 0.5.1 no longer limits these runs, even if you chose it. Select Supervised again on each thread you want limited.
- **Limits now cover Orbis tools:** Below full access, Orbis MCP tools that change state are refused, custom harnesses do not start, and provider launches stop if a client config overrides the limit or cannot be read.
- **Diagnostics redaction:** Diagnostics redaction fails closed, streamed output is scrubbed for exact secret values, and large hook output spills to a file.
- **Tool schemas and arguments:** Sanitizes tool JSON schemas and coerces arguments to the schema type only when the conversion is safe.
- **Slot scaling:** Effective slot counts follow live RAM and CPU headroom.
- **Parallel burn and Never hold (auto):** Burn mode keeps at least two streams unless you set the floor explicitly. Never hold (auto) skips pacing holds and picks its own concurrency; explicit holds, stale meters, quota caps and host limits still apply.
- **Preview URL blocking:** Preview open and screenshot refuse cloud metadata, link-local, credential-bearing, non-HTTP(S) and unparseable URLs. Loopback, LAN, Tailscale and public addresses still work.
- **Cancel stops the whole process tree:** Delegate cancel, delegate and script timeouts, and preview capture stop child processes and report survivors.
- **SSE replay:** Reconnecting clients receive retained missed events and are told when events were lost. Open approval and secret prompts are re-sent when authentication is required.
- **Compaction hooks:** Writes a checksummed snapshot before compaction. Opt-in settings hold one proactive Claude Code compaction per session, ask for a clean stop near the clear threshold and restore only changed items.
- **Clear before compact:** Automatic context management now clears first and keeps compaction as the fallback for small windows, blocked clears and handoffs that are missing or do not fit. The doctor adds a `context_precedence` check.
- **Delegated-child checkpoints:** An opt-in hook checkpoints a delegated Claude or Codex child at 100K tokens, then starts a fresh child from the verified checkpoint, at most three times per task.
- **Gemini Helium for ML work and the Claude ML isolation toggle:** ML work can now target `gemini-helium`. The `claude_ml_context_isolation` setting (on by default) now governs Claude's ML exclusion across routing, dispatch, mailbox, threads, schedules and shared skills; turning it off lets Claude receive ML context.
- **Lexical cache test:** Isolates SQLite reader-pool reuse in the lexical cache WAL test, fixing a flaky failure.

## [0.5.0] - 2026-12-21

- **Guided Onboarding & CLI Auth UX:** Adds guided first-run and remote onboarding flows, an interactive AI setup prompt, and streamlined provider CLI authentication checks.
- **Cross-Provider Shared Skills & ML Isolation:** Shares enabled agent skills across providers while enforcing fail-closed ML isolation so ML-tagged skills and instructions are excluded from Claude runs.
- **Multi-Peer Failover, Drain & T3 Checkpoint Mirroring:** Adds Web and Android peer auto-failover with `daemon_draining` SSE notices, encrypted persistent peer links with 3-peer spillover and portable offload, graceful shutdown drain with epoch-fenced schedule and backlog failover leases, and T3 Code thread checkpoint mirroring with automatic transfer and tombstones.
- **Per-Thread Profiles, Dual Bookmarks & Clear Transactions:** Adds per-thread profile storage and lifecycle controls alongside dual `.json`/`.md` thread bookmarks and an atomic 6-step thread clear transaction.
- **Hook Health Doctor & Repair:** Adds durable per-client hook diagnostics (`GET /v1/hooks/health`), dry-run and apply repair (`POST /v1/hooks/repair`), and live Hook Health controls in Settings.
- **Headless Gemini Permission Limits:** Enforces configured tool and sandbox permission limits for headless Gemini runs and reports blocked tools explicitly.
- **Performance, Retention & Client Reliability Fixes:** Speeds up Dynamic RAG queries with cancellation, WAL caching, and zero-reparse thread reads; reduces hot-path overhead and leaks across `fw-meters`, `fw-hooks`, `fw-mcp`, and `fw-core`; bounds daemon wake and token retention with cleaner restart recovery and subprocess containment; fixes Auto cloud failover, SSE reuse, intermittent thread image loading across Web, Desktop, and Android, Android WebView/back-callback leaks and PiP-safe lifecycle, and Web thread-click anchoring, layout, and pointer reflow issues.
- **Token-Efficiency Installer:** Preview, apply, and restore provider token-efficiency settings for Claude Code and Codex from Settings → Safety & Hooks → Token Efficiency or `fleet-watch token-efficiency` (Gemini is inspection-only). Defaults Claude runs to `MAX_MCP_OUTPUT_TOKENS=12000`, respects `CLAUDE_CONFIG_DIR` and `CODEX_HOME`, rolls back partial writes on failure, and keeps up to 20 local backups for one-click restore.
- **Default-ON Context Lifecycle:** Automatic compaction, clearing, bookmarks, and restore default to enabled for new policies (preserving explicit settings and legacy opt-outs), with default compaction caps of 155,000 tokens for Claude and 250,000 tokens for Gemini when the model window permits. Preserves compaction, pending clear, and verified handoff state across restarts, and rejects CLI requests early when a verified handoff does not fit.
- **Unified Cross-Provider Thread Mailbox:** Adds a private atomic mailbox sidecar (`thread-messages.json`) sharing the monotonic sequence and lock with `wake_inbox`, exposing `POST /v1/messages`, `GET /v1/messages`, `POST /v1/messages/{id}/ack`, and `fw-mcp` `message_send`/`message_poll`/`message_ack` tools with cursor pagination. Enforces server-stamped sender identity, 4 KiB redacted UTF-8 body caps, `dedupe_key` idempotency, bot-loop breaking, verified recipient bindings, and fail-closed ML/Claude isolation with persisted refused receipts while preserving legacy wake history.
- **T3 Mailbox Delivery & Verified Bookmark Restore/Failover:** Delivers mailbox messages over T3 with Queue and Steer preservation, journaled retry deduplication, and urgent notifications without copying restricted bodies. Restores verified bookmarks after clears and cross-machine transfers while preserving pinned turns, system instructions, and ML restrictions across native, recorded web, Auto, scheduled, and failover routes, using shared per-thread restore reservations and cloud-only context-capacity retries.
- **Context Lifecycle & Thread Mailbox Web UI:** Adds live Settings monitor panels for Context Lifecycle & Clear/Restore (per-thread health, policy overrides, `400`/`409` validation and conflict locks, dry-run evaluation, manual bookmarks, native clear, and verified restore) and Thread Mailbox (paginated inbox, discard/ack controls, verified recipient discovery, 4096-byte UTF-8 composer, and fail-closed ML guards), bundled in the embedded daemon web assets alongside updated OpenAPI and generated clients.
- **Desktop Tauri IPC & UI for Context Lifecycle and Thread Mailbox:** Adds twelve Tauri IPC commands proxying to the local daemon and mounts native desktop panels for Context Lifecycle and Thread Mailbox in the Panels workspace, with local path/query validation, bounded browser-mode body-read timeouts, preserved in-flight composer edits, superseded-action guards, and fail-closed isolation.
- **Account Watch Wake Drain & Pre-Truncation ML Isolation:** Automatically drains queued `account_watch_item` wakes to their configured target threads in the primary daemon using acyclic lock ordering, round-robin thread fairness, completion-anchored backoff, and deferral to held quota-recovery prompts. Preserves full item links and titles, strips control characters, rejects feed URLs with control characters, verifies durable acknowledgement on interactive reconciliation, and classifies complete un-truncated payloads for ML isolation before formatting.
- **Scheduled Legacy `/api/*` Alias Retirement:** Removes the eight `0.5.0`-sunset `/api/*` compatibility aliases (`/api/hooks/`, `/api/hooks/toggle`, `/api/local-llm/config`, `/api/local-llm/start`, `/api/local-llm/status`, `/api/local-llm/stop`, `/api/thread`, `/api/thread-output`); callers must use the canonical `/v1/*` endpoints.

## [0.4.0] - 2026-12-20

- Send a correction during a turn. For T3, choose Auto, Steer or Queue. Check an unconfirmed delivery without sending the message again, backed by cross-process queue locking and lock-free committed markers (`.done`).
- Stop checks the accepted prompt ID so a delayed request cannot cancel the next turn. The interrupt API still accepts an empty request to stop the current turn.
- Open child conversations from the collapsible Subthreads tray (keeping only running subthreads inline and rolling idle/finished ones into the tray), load earlier messages and expand long replies. Orbis reuses unchanged T3 history.
- Locally saved T3 conversations retain supported image attachments for offline reading, up to 64 images and 32 MiB per thread.
- Hourly Account Watch over sanctioned Atom/RSS feeds with two-phase outbox handoff, durable inbox persistence, and 4-file peer stamp refresh.
- Bounded restart continuation lineage and lifecycle events in `prompt-turns.sqlite3`, with crash-cut recovery for unwritten turns, durable replies before settlement, held restart notifications, and delegate recovery envelopes.
- Added Gemini Helium (`Lightweight`), Astra 6.3, and Fable routing plus model catalog updates and token-mix visibility.
- The daemon verifies execution roles before applying pacing rules. Delegated workers cannot start another worker. Task packets specify permissions and worktree requirements. Result receipts record the outcome.
- `POST /v1/dispatch/evaluate` and the `dispatch_evaluate` MCP tool return a proposed worker, model, effort and fallback choices without starting a run. The daemon records outcomes for later routing decisions.
- Added prompt adapters for four model families. The execution journal tracks T3 requests across retries and HTTP 502 responses.
- Project memory stores notes in SQLite by project ID. Edit notes in the web panel, through `/v1/projects/{project_id}/memory` or with the three project memory MCP tools. A delegate prompt can include up to five matching notes from its parent thread's project.
- The Model Drift panel shows model health and lets you edit thresholds and run probes. PR Watch shows check status and CI logs and lets you rerun failed checks.
- Desktop controls now read license status, export a diagnostics archive, and load and save the delegation policy.
- Authenticated thread views can display local image thumbnails from allowed folders. The mobile options sheet uses 99% opacity and a 32 px background blur. The default provider changed from `bonsai` to `auto`.
- Raised the desktop Vite requirement to `^6.4.6` for CVE-2026-140097 and set the development server host to `localhost`.

## 0.3.2

Reliability, session persistence, token-guard, RAG evaluation, and compute-routing release for **Orbis** (7 merged PRs on `dev` since `v0.3.1` / `74a11dc2`, bumping workspace manifests to `0.3.2`).

### Added

- **Leave-and-Return Thread Turn Persistence & Mobile Orbit Clearance (`#352`):** Persists user prompts and replies on the daemon for ordinary chats (`log_in_thread`) with credential redaction and clear-generation guards, and clears the mobile Orbit button from floating action pills.
- **Stay Logged In Persistent Sessions (`#346`):** Adds 30-day persistent `HttpOnly`/`SameSite=Strict` session cookies with daemon TTL enforcement and clock-rollback logout revocation.
- **Output Timestamps (`#347`):** Displays local timestamps on thread/output messages.
- **Token Guard Hooks & Meter Patterns (`#343`, `BL-0034`):** Ports prompt-cache cold-miss detection, mid-session rule-edit guard, bounded command-output filtering, and surgical read guard into Rust hooks and meters.
- **3-Tier Compute Escalation for Auto Schedules (`#351`, `BL-0035`):** Routes `provider: auto` schedules across Tier 0 local/Colab, Tier 1 fast cloud, and Tier 2 targeted escalation by compute needs and provider availability.
- **FTS5 Incremental Merge & Hybrid RAG RRF Eval (`#345`, `BL-0016`/`BL-0017`):** Adds FTS5 incremental merge benchmark and 3-query hybrid RAG lexical-vs-vector RRF evaluation.

### Changed & Improved

- **SQLite Memory Bounding (`#350`):** Configures SQLite `soft_heap_limit` to bound daemon database memory growth under sustained load.

## 0.3.1

Feature, efficiency, security hardening, and modularity release for **Orbis** (6 merged PRs on `dev` since `v0.3.0` / `2cc1ec5b`, bumping workspace manifests to `0.3.1`).

### Added

- **Cursor-Paginated T3 Outputs, History & Traces (`#335`):** Added cursor-based pagination for T3 outputs, history, and traces alongside full-message expansion in the dashboard.
- **Criterion Benchmark Harness for Export Scrubbing & Transcript Processing (`#342`, `BL-0027`):** Added repeatable, offline Criterion benchmarks (`scrub_export` in `fw-core` and `transcript_tail` in `fw-meters`) with `test = true` correctness assertions.
- **Watched Repository Re-Check in Research Dedup Pre-Filter (`#341`, `BL-0038`):** Added `[WATCH]` active-repo re-check exception in `tools/research_dedup.py` so actively tracked repositories are re-evaluated instead of permanently skipped.

### Changed & Improved

- **Efficiency Wave 1 — Live Polling Responsiveness & Dialog Focus (`#340`):** Raised daemon HTTP worker/queue/connection headroom (`64` workers, `64` pending, `160` max connections), added stale-while-revalidate probes, added `503` retry and Coach refresh deduplication, and stabilized desktop dialog focus.
- **Web CSS Modularization (`#326`, `BL-0015`):** Extracted 21 modular stylesheets from `web/index.html` into `web/assets/styles/`, removing over 5,100 lines from the monolith while preserving visual parity.

### Security

- **Security Hardening P2 (`#337`):** Unified authority parsing, parameterized RAG SQL filters, enforced owner-only credential file ACLs, and added sandbox/HTTPS enforcement tests across daemon and desktop.

## 0.3.0

Major feature, token-economics, RAG hygiene, security, and mobile UX release for **Orbis** (69 merged PRs on `dev` since `5e74740f`, bumping all workspace manifests to `0.3.0`).

### Downgrade

Back up `toggles.json` before upgrading. After you apply Engine preferences,
0.2.x rejects the new `engine_settings` field. Restore the backup before
restarting the older daemon. This also rolls back later preference changes.
Ensure your Colab warm runner (`qwen4_colab_warm_server.py`) supports `--expected-daily-cap`.

### Added

- **Antigravity Token Guard (`#317`, `BL-0034`):** Protects prompt prefixes against cold-miss invalidation, bounds large file reads, and preserves middle error blocks in compact output.
- **90% Optimal Cache-Hit Goal Marker & Mobile Token Economics (`#318`):** Visual optimal cache-hit goal line and responsive mobile Token Economics chart/card polish.
- **RAG Withdrawal & Tombstone Purge (`#321`):** Unchecking sources, excluding paths, or deleting local files purges stale symbol/document/FTS5 rows and managed built-in vector shards; default `lesson_search` omits rejected, retired, and rolled-back Coach lessons.
- **Guarded Coach Loop Runtime Worker & `"Run Tick Now"` (`#320`, `#322`):** Single-flight automatic and manual Coach intake in `fw-daemon` with Windows junction-safe primary state resolution and live diagnostics.
- **Polymath Investigation Loop (`#311`):** Opt-in investigation loop with bounded advisory guardrails.
- **OSS Competitor & Ecosystem Harvest Loop (`#310`):** Opt-in weekly, read-only Improvement Loop (`oss_competitor_harvest`) with a non-overridable permissive-license gate (MIT, Apache-2.0, BSD-2/3-Clause, ISC, CC0-1.0, Unlicense only) and 6,144-byte prompt cap.
- **Authoritative SQLite `/v1/backlog` Ledger & RAG Projection (`#304`):** Durable SQLite backlog ledger with reconciler and RAG index projection.
- **Tailscale MagicDNS Pairing & Serve Guidance (`#309`):** Automatic MagicDNS pairing URL derivation, Serve telemetry, and live host prefill.
- **Auto-Loaded Bounded Additive Project Rules (`#307`) & Pure Replayable Policy Evaluator (`#316`):** Project rules auto-loaded with credential redaction; deterministic replayable policy evaluator in `fw-core`.
- **Guarded Managed Worktree Auto-Cleanup (`#306`):** Safe scheduled cleanup and quarantine for merged managed worktrees.
- **Zero/Low-Token Model Capability & Load Drift Engine (`#305`), Advisory Local Decision Engine (`#303`), & Transcript Tail Compaction Benchmark (`#315`):** Tracks provider/model drift without burning inference tokens, adds opt-in GLiClass ONNX local decision support, and amortizes transcript tail compaction with a Criterion benchmark.
- **Retained Schedule Run Artifacts (`#312`) & Press-and-Hold Run Now (`#323`):** Authenticated schedule history cards with retained artifacts, scheduled-task auto-open, press-and-hold **Run Now**, direct T3 thread open, and immediate active-chat working console.

### Fixed

- **HTTP Accept & Health Probe Isolation (`#308`, `BL-0013`):** Isolated HTTP accept and `/healthz` probes from blocking handlers so dev/prod dashboards stay responsive under load.
- **Security, Colab Admission, Engine Settings & Dashboard Polish (`#322`):** Enforced same-origin `Origin` checks on all cookie-authenticated mutations while preserving Bearer API clients; added durable `colab_balance.json` + `--expected-daily-cap` fail-closed admission; added typed `EngineSettings` validation (`<= 100,000` ceilings) and pre-hydration Apply safety; About displays the live daemon version from `/v1/health` with local fallback licensing; connected Orbit Hooks guard telemetry.
- **Mobile Main Console Layout & Scheduler Orphan Recovery (`#323`):** Removed the 70px mobile Orbit right gutter, stretched scheduled run cards to full mobile width, right-aligned `Collapse`, fixed Markdown bold-code and `file:///` rendering, added cross-process exclusive scheduler lock orphan-`pending` recovery, and bounded busy-console retries.
- **Verified File Visibility (`#281`), Honest Scheduler State (`#300`), Desktop Pacing Persistence (`#301`), & Modular Refactors (`#270`, `#302`, `#314`, `#319`):** Split `web_host_routes.rs` (9 submodules), Coach lessons, `dynamic_rag`, and `provider_ingest`; added ESLint `useEffect` guard for Desktop (`BL-0014`).
- **Android Main Console bubble and notifications (0.2.1):** Main Console conversation notifications now post whenever Android notifications are allowed, even under the Android 12+ and One UI default "Selected conversations can bubble". The old gate refused to post the first notification, so the conversation channel never existed and could never be selected. The app also asks for `POST_NOTIFICATIONS` once on first launch, creates the Orbis Messages channel when it is granted, resumes a pending **Float as Bubble**, and only suppresses the shade notification when Android will show an expanded bubble.
- **One default skill directory (#203):** `fw-daemon`, `fleet-watch`, and `fw-mcp` resolve the same default folder through `fw_core::skill_dir`, and `fw-mcp` honors `FW_SKILL_DIR` and `FLEET_WATCH_SKILL_DIR`. Explicit `--skill-dir` and `--state-dir` still win.
- **Windows console and `--run` after `--stop` (#205):** `fw-daemon.exe` is a console program, so PowerShell waits for it and shows its JSON. Background runs release any console they were given and spawns keep `CREATE_NO_WINDOW`. `fw-daemon --run` from a terminal clears `stopped.json`; supervised runs report `stopped_marker_present` instead of exiting silently.

## 0.2.0

Major feature, security, and cross-platform release for **Orbis** (PRs #14, #20, and #29–#151).

### Added

- **File Visibility Modes & Path Tester (#126, #147):** Explicit `specific`, `exclusions`, and `full_access` workspace visibility modes with global and per-project exclusions, strict legacy policy decoding, atomic policy saves, confirmed Reset Policy, and a live Path Tester across workspace browsing, Git summaries, and RAG scans.
- **Post-Quantum Hybrid TLS 1.3 (#143):** Configurable TLS 1.3 hybrid key exchange (`X25519MLKEM768`) on native HTTPS and peer delegation with certificate management and opt-in enforcement.
- **Custom User Cores (#139):** Daemon-backed custom Core profiles, schema-driven editor (`docs/custom-core-template.md`, `docs/custom-core.schema.json`), and dispatch validation.
- **Appearance Studio & Ultra Clear Glass (#36, #43, #124, #127, #141, #144, #145):** Theme and glass surface customization across Experience Mode, Settings, Chats, and Visualizer, independent Orbis orbital ring rotation toggle, and opaque native controls.
- **Projects, Priorities, Standing Grants & Feeds (#76, #128, #130, #138):** Persistent projects with inline priority editing, full project queues with pillar coverage, standing grants, opt-in personal RAG, and project-routed chat feeds and model selection.
- **T3 Code Integration & Runtime Discovery (#71, #123, #136, #142):** Local T3 Code thread sync, replies, handoffs, runtime discovery, Ways of Working templates/rules, and unified Devices, Agents & Reviews hub in Monitor.
- **Searchable Favorites Model Picker, Cost-Aware Pace Goals & Custom CLI Harnesses (#77, #109, #116, #122, #125, #129):** Provider-grouped composer models with pinned favorites, cost-aware pace goal recommendations replacing the repeated quota grid, first-class Codex API Key profiles (DPAPI/0600 store), user-defined CLI harnesses, and opt-in Model Capability Calibration and design audit loops.
- **Side Chat Drafts, Instant Send & Queue/Steer (#135, #140, #146):** Per-thread Side Chat drafts, receipt-aware Queue/Steer actions, instant send display with inline retry, and collapsible live sub-thread summaries.
- **Domain/Project RAG Collections, Native Coach SQLite & Economics (#20, #84, #119, #131, #132, #133, #134):** Streaming zero-alloc Thread RAG scoring with SQLite read PRAGMAs and compact cosine prefiltering, project- and domain-isolated RAG vector collections with live stats, native Coach SQLite lesson replay/injection, chat context usage in Engineer/Complex modes, and opt-in token/cache economics.
- **Daemon Reliability, Recovery & t3code Ports (#29, #30, #32, #34, #35, #37–#42, #44–#47, #49–#63, #65, #67–#70, #72–#74):** KeepAwake sleep inhibitor, DueHint idle-tick skip, login-shell PATH hydration, launcher-loss watch, crash-loop protection and restart continuation (recovering interrupted runs on daemon start), fair three-lane queued prompt ordering and delegate mode limits, workspace leases, secret-reference redaction and resolver registry, scoped pairing grants with replay protection, strict managed-policy parsing, webhook triggers, native process resource sampling and pricing telemetry, usage-limit recovery and MCP tool exposure, Windows verbatim argv/spawn builders, HTML preview validation and MIME sniffing, bounded SQLite maintenance, Jira ADF/Markdown and diff helpers, and incremental transcript reading.
- **Context Compression, Portable Handoffs, Tailnet Delegation & Security Guards (#80–#83, #85–#90, #92–#96):** Two-stage context compression policy, portable thread handoff export/import for external editors, Tailnet cross-machine delegation balancing, native Orbis mobile client and rolling preview builds, Local LLM start/stop controls with `ChildGuard` lifetime management, project trust and static security screening for Agent Skills, bounded `fw-hooks` shell parsing, prompt-prefix diffing, and batched delegate wakes.
- **Full macOS Compatibility (#115):** macOS login startup, CLI discovery, and Intel + Apple Silicon release support verified on macOS CI.
- **Android Companion App, Voice Bridge, Picture-in-Picture & Floating Bubbles (#14, #101, #105, #107, #108, #111, #149, #151):** Origin-gated microphone permission (`android.permission.RECORD_AUDIO`) and native voice input bridge, native Android Picture-in-Picture (PiP) mode (`supportsPictureInPicture`, Android 12+ auto-enter / API 26–30 `onUserLeaveHint` fallback, Phone Settings PiP toggle + **Enter PiP** button, and compact `html.fw-pip-mode` layout), native Android message and page bubbles (`BubbleMetadata.Builder(pendingIntent, icon)` with `FLAG_MUTABLE`, `LocusId`, and accurate `BUBBLE_PREFERENCE_SELECTED` gating), per-project/chat notification controls, inline image previews, and native Photo Picker integration.
- **Release Documentation Gate (#137):** Automated `tools/check_release_docs.py` check verifying version parity, changelog notes, design docs, and link integrity before packaging.

### Changed

- **Version Alignment:** Bumped `VERSION`, all 6 Rust workspace crates (`fw-cli`, `fw-core`, `fw-daemon`, `fw-hooks`, `fw-mcp`, `fw-meters`), `desktop` (`package.json`, `package-lock.json`, `Cargo.toml`, `tauri.conf.json`), `mobile` (`package.json`, `package-lock.json`, `app.json`), `android/fw-app` (`AndroidManifest.xml`, `MainActivity.java`, `build_fw_apk.py`), and lockfiles to `0.2.0`.

### Fixed

- **Performance Fast Paths (#48, #75):** Zero-alloc feedback scrubber, output compactor, and ANSI stripper fast paths in `fw-core`.
- **Mobile & Web Hydration, UX & Navigation (#31, #33, #64, #66, #78, #79, #91, #100, #104, #106, #110, #112, #113, #114, #118, #121):** Removed hardcoded dummy projects, hydrated real daemon workspaces and Monitor meters, auto-refreshed `fw_session` on 401, prevented sheet-dismiss reloads, moved Settings to the mobile Chats header and floating nav orb, kept Phone Settings last in General and Android-only, fixed Agents contrast, and folded Orchestrator outputs independently.
- **Scheduled Claude Runs & Local Contention (#97, #98, #99, #102, #103, #120):** Scoped scheduled Claude runs with safe CLI exit diagnostics, per-model credential failover in `fw-meters`, session-frozen curated memory, opt-in SQLite heartbeat telemetry, and Local LLM slot coordination.
- **TypeScript ES2020 Compatibility (#148):** Replaced `Array.at(-1)` in `desktop/src/instantSend.test.ts` for clean `tsc --noEmit` across CI targets.

## 0.1.3

Steering, scheduling reliability, and legal attribution release for **Orbis**.

### Added

- **T3-style live steering & per-thread follow-up queue (#25):** Users can keep typing while a turn runs, switch between **Queue | Steer** modes, manage a per-thread `sessionStorage`-backed queue strip with **Send now (Steer)** / **×** / **Resume queue**, and rely on `PromptSteerQueue::carry_over` so mid-turn steers are never dropped on completion, error, or interrupt.
- **Third-party MIT attribution (#27):** Added `pingdotgg/t3code` MIT License copyright and permission notice to `NOTICE` and updated `THANKS.md` (excluding upstream trademarks and visual assets).

### Fixed

- **Ad-Hoc immediate dispatch (#24):** Ad-Hoc sends now dispatch directly to a new thread without stalling behind the current thread's turn.
- **Scheduled `auto` runs restricted to tool-capable CLIs (#26):** Scheduled tasks and built-in loops with `provider: "auto"` now route exclusively to quota-eligible tool-capable CLIs (`claude`, `codex`, `antigravity`/`gemini`), never to toolless local chat endpoints (`qwen4`, `local`, `bonsai`, `colab`), failing closed with `no_tool_capable_provider` instead of recording hallucinated reports as success.
- **Crate versions & manifests:** Bumped all six Rust workspace crates (`fw-cli`, `fw-core`, `fw-daemon`, `fw-hooks`, `fw-mcp`, `fw-meters`), `desktop/package.json`, `desktop/src-tauri/Cargo.toml`, `tauri.conf.json`, and lockfiles to `0.1.3`.

## 0.1.2

T3-parity feature release for **Orbis**, plus hotfixes and CI reliability.

### Added

- **Webview documentation media (#9):** Regenerated the README screenshots (desktop dark/light, Orbit visualizer, mobile) and the walkthrough GIF directly from the live Orbis Webview (`web/index.html?demo=1`) with synthetic demo data only.
- **Native Orbis delegation & mobile composer (#10):** `fw-mcp` `delegate_task` / `task_status` / `task_list` / `task_cancel` tools over loopback `/v1/delegates`, the Agy runner in `fw-daemon`, validated `delegate_mode` and `max_agents` on `POST /api/prompt`, and a mobile composer height fix.
- **13 orchestration MCP tools (#11):** `orchestrator_capabilities`, `thread_list` / `thread_read` / `thread_launch` / `thread_send` / `thread_interrupt` / `thread_organize`, `schedule_task` / `schedule_list` / `schedule_delete`, and `worktree_list` / `worktree_create` / `worktree_remove`, with per-thread prompt serialization and process-tree interruption in the daemon.
- **`request_secret` & inline HTML visuals (#12):** File-only MCP secret broker with a masked UI modal (unconsumed secret files are swept on cleanup and shutdown), sandboxed HTML/chart visual cards under a strict CSP shell, safe local/data media embeds, and clickable thread chips.
- **`mcp_server_update` & live Maximize Token Mode (#15):** Unified MCP server manager (default-off behind `mcp_manager.mcp_tool: true`) and live Maximize Token Mode persistence through `/v1/toggles`.
- **`device_*` & `preview_*` MCP tools (#16):** Authenticated Android/iOS device tools and a shared headless browser preview toolset.
- **Auto parent-thread wakeups, delegate worktree isolation & PR/CI watch (#19):** Parent threads wake automatically through `/v1/wake/inbox` when delegated tasks finish, delegates accept opt-in `isolation: "worktree"`, and a default-off PR/CI watch (`/v1/prs` plus MCP tools) runs with bounded CLI timeouts.
- **"Update or install" provider CLI commands (#22):** Provider CLI controls are now **Update or install CLI** and **View Update / Install Script**, and every generated command is idempotent on Windows PowerShell 5.1 and macOS/Linux (`claude update` or the official installer, `npm install -g ...@latest`, official installers for Orbis and Ollama, `ollama pull` for Bonsai).

### Fixed

- **HTTP keep-alive connection-exhaustion guard (#16):** Non-SSE daemon responses send `Connection: close`, the active-connection cap is raised to `MAX_ACTIVE_CONNECTIONS = 128`, and a 15s write deadline keeps health checks responsive on mobile/cellular clients.
- **macOS CI & build reliability (#18):** Drains unread request bodies on head-level HTTP rejections to stop macOS `ECONNRESET`, replaces tight timing literals in daemon/hook tests with named constants, canonicalizes macOS temp paths, and de-collides `fw-mcp` sandbox directory names. MCP loopback requests now send headers and body in one write to prevent Windows loopback write-split races (#19).
- **Provider Test Connection for CLI OAuth (#21):** **Test Connection** now uses the same CLI OAuth rule as `/v1/providers/auth` (subscription auth, enabled, CLI on PATH), so signed-in CLIs no longer report "Auth required".
- **Auto-mode `invalid_request` & duplicate error bubble (#21):** The daemon ignores a `resolved_model` that is not a valid model id, the composer no longer sends display labels as `resolved_model`, and prompt submission is single-flight so a second Send tap cannot create a duplicate bubble.
- **Settings -> Engine `HTTP offline` (#21):** The `/v1/rag/engine` and `/v1/loops/catalog` panels retry transport failures with a short backoff, merge overlapping loads, and reload when the Settings sheet opens or the browser comes back online.
- **iOS native gear overlap (#21):** The page tells the iOS shell (via a same-origin `fwChrome` script message) when Settings opens or closes, and the shell hides its native gear so it no longer covers the Settings Close button.
- **Crate versions & manifests:** All six Rust workspace crates (`fw-cli`, `fw-core`, `fw-daemon`, `fw-hooks`, `fw-mcp`, `fw-meters`) and the desktop app are versioned `0.1.2`, both `Cargo.lock` files match, and stray UTF-8 BOMs were removed from the crate `Cargo.toml` files.

## 0.1.1

Hotfix and usability release for **Orbis**.

### Added

- **Cross-platform checksum-verified install scripts (`install.ps1`, `install.sh`, `install.cmd`):** One-line install for Windows PowerShell (`irm ... | iex`), macOS, and Linux with mandatory fail-closed SHA-256 verification against `SHA256SUMS.txt`, PowerShell 5.1 strict-mode & `iex` scope isolation, and opt-in service setup.
- **Engineer & Complex Trace Copy Controls:** One-click **Copy** / **Copy All** / **Copy Trace** buttons (with clipboard fallback and `user-select: text`) on execution trace rows, tool calls, thinking blocks, tasks, and live working cards.
- **Main Console Live Orchestrator Feed & No Project Mode:** Pinned **Running now** and **Orchestrator Outputs** live feed at the bottom of Main Console, **No Project** option in the Project selector, and a 2-hour / 10-thread ephemeral sidebar window with an expandable older-threads toggle.
- **CLI Install/Update Helper:** Updated CLI install commands to `@latest` and added an **Ask AI to Install / Update** button in the script modal.

### Fixed

- **Activity-Based CLI Idle Watchdog:** Replaced the fixed 3-minute CLI wall-clock timeout with an activity-based 180s silence watchdog (resetting on every stdout/stderr chunk, up to a 4-hour active safety ceiling) and stderr-only timeout classification so long-running agents are not misreported as `"updating or signed out"`.
- **Main Console & Thread Switching:** Preserved Main Console content across thread switches (stripping in-flight working bubbles), guarded cross-thread replies with `originThreadId`, and fixed Ad-Hoc mode to create and open its own separate `adhoc_...` thread.
- **Provider Auth & Auto-RAG Routing:** Added real loopback TCP probes for local LLMs and PATH checks for subscription CLIs in `/v1/providers/auth`, wired `project` and `rag_auto_inject` into `/api/prompt`, added `docs.sqlite3` fallback in `detect_local_rag_index`, and fixed Project Create defaulting to ON.
- **Updater & Live Web Reliability:** Cut over default updater repo to `AriJaeKim/orbis`, fixed thread 404s and false offline prompt queueing, and added ETag auto-reload.

## 0.1.0

Initial public open-source release of **Orbis**.

### Added

- **Native Rust runtime (`fw-core`, `fw-daemon`, `fleet-watch`, `fw-mcp`, `fw-hook-shim`):** Low-memory loopback daemon, versioned JSON/CLI/MCP contracts, turn meter, compactor, scheduler, utilization evaluator, and honest `unknown` telemetry (never fake zeros).
- **Orbis Webview-First UI (`web/index.html`):** Glass and Alabaster themes, 3D Orbit topology visualizer, Live Background & Custom Live Wallpaper, detachable cross-container element rearranging, Default / Creative / Engineer / Complex modes, and desktop + mobile responsive parity over Tailscale.
- **Tauri v2 Desktop & Android Companions:** Cross-platform native desktop app (`desktop/`) and Android companion (`android/`) with Bubbles API support on compatible devices.
- **Fast Local RAG & Coach Loop:** Native in-process SQLite FTS5/indexed symbol lookup, relevance gating, inline collapsible RAG Trace cards in Engineer & Complex modes, and optional Coach Loop lessons.
- **Live Streaming & Pacing:** Bounded Server-Sent Events bus (`/v1/events/stream`), per-provider pace tracking, Maximize Usage Mode, 24/7 Autopilot Loops, and fail-closed dispatch gates.
- **Signed & Air-Gapped Updates:** Ed25519 + SHA-256 verified update manifests with offline bundle support and a 1-button removable auto-updater.

### Known limitations

- Availability of provider meters depends on configured local sources; missing or stale readings remain `unknown` and are never reported as `0`.
- The iOS directory (`ios/`) is an unsigned source archive / preview build rather than a signed App Store distribution.
