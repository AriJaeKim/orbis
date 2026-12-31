# Peer computers

1. Enable Orbis login on each receiving daemon. Use a private HTTPS origin with a certificate
   trusted by the web PKI and a DNS name that resolves to an RFC 1918 or Tailscale IPv4 address.
   Tailscale Serve can use its MagicDNS name. For other LAN names, configure the existing
   HTTPS reverse proxy to forward to the loopback daemon with a loopback Host header.
   The daemon still rejects arbitrary Host headers. No firewall or listener changes are automatic.
2. Keep fleet service sharing enabled. In Parallel Work Lanes → Peer computers → Allow incoming read-only work, select the
   installed providers you want this machine to offer and save. Configure the same capabilities
   on the sender to let its local node compete for those jobs.
3. On the signed-in receiver, open Settings > General > Peer Nodes and select Generate pairing code.
   On the sender, open Parallel Work Lanes > Peer computers, enter the receiver's private HTTPS URL
   and paste the code. Select Link computer. The username and password remain an alternative.
   Each code works once for five minutes. Regenerating it or signing out invalidates the unused code.
   The receiver uses POST /v1/peers/pairing-code. The sender uses POST /v1/peers with action
   `link`, `url` and `pairing_code`. The MCP tool `environment_link` accepts those last two fields.
   Use a client that keeps tool inputs private. Never paste the code into chat or logs.
   Use a trusted computer only. The receiving daemon can see the original prompt and supplied task
   metadata. A peer can see IDs, providers, models, states and update times for its own workers.
   Repeat on the other computer for two-way placement. Existing Tailscale discovery remains
   separate. LAN pairing uses an explicit address and does not scan the subnet.
4. Check the peer's RAM, active jobs, provider capabilities and workers. A fresh link may
   briefly appear offline. Unknown capacity excludes a node. Model lists come from discovery
   caches and may be unavailable. An advertised model list limits placement to its entries.
5. To disconnect, choose Unlink. This removes the outgoing link and requests remote logout.
   An unreachable peer cannot confirm logout. The credential expires under the receiving
   daemon's session policy. Account reset also revokes sessions. Links survive a sender
   restart. Unlinking does not cancel accepted work.
   A peer session ends after 30 minutes without use or 12 hours in total. When both owners have
   pinned the other computer's identity, the sender signs a request and gets a new session
   without a pairing code. Without pinned identities, link the computers again after expiry.
   Renewal never brings back a session that was revoked, unlinked or signed out.

The sender exchanges the password once over verified TLS for a scoped session. It retains
the session and pinned endpoint in encrypted, owner-only files under the daemon state
directory. It refreshes capacity after restart. There is no fallback to a local API token. A peer session can
read the local report, fetch its own worker results, list shared projects, submit read-only
work and sign out. It cannot manage links, relay work, request worktrees or browse threads.
Each worker has a dedicated parent on the receiver. Signing in again starts a new session
without access to previous results. Cancel work on the receiver.

## Set up a new computer

Use this to let a linked Main send read-only project work to a new computer. Link the two computers
first and exchange keys as described in [Signed peer requests](#signed-peer-requests). Run every
command on the computer you are setting up. Main cannot change this setup.

1. See what this computer has. Nothing is changed or started.

   ```sh
   fleet-watch onboard discover --json
   ```

2. Save the setup you want as `setup.json`. Take the folder names, model IDs and sender names from
   step 1. Orbis never fills in a model for you.

   ```json
   {
     "schema_version": 1,
     "role": "receive_read_only",
     "runners": [{"provider": "codex", "instance": "codex", "models": ["model-id-from-step-1"]}],
     "projects": [{"root": "library", "repo": "github.com/example/library", "preferred_id": "library", "name": "Library"}],
     "incoming": {"allow": true, "senders": ["main.example.ts.net"], "providers": ["codex"], "roots": ["library"], "portable": false, "schedules": false}
   }
   ```

   Roles are `local_only`, `peer_only`, `send_only`, `receive_read_only` and `send_and_receive`.
   `portable` allows tasks without a project. `schedules` allows scheduled work and failover leases.

3. Review the plan. It lists every change, what needs your attention and what blocks the setup.

   ```sh
   fleet-watch onboard plan --file setup.json --json
   ```

4. Apply that exact plan. Applying it accepts the confirmations it lists. If anything relevant
   changed since, nothing is applied and you review a new plan.

   ```sh
   fleet-watch onboard apply --file setup.json --expect <plan_hash> --json
   ```

5. On Main, check that a handoff would be accepted. This starts no work and costs nothing.

   ```sh
   fleet-watch onboard verify --target new-pc.example.ts.net --repo github.com/example/library \
     --parent <thread-id> --provider codex --model <model-id> --dry-run --json
   ```

   A pass has `"eligible": true` and `"receiver_checked": true`. Otherwise `stage` and `blockers`
   say what to fix. A pass describes this moment. Orbis checks again on a real handoff.

| Exit code | Meaning |
| --- | --- |
| 0 | Done |
| 2 | Invalid input |
| 3 | Blocked, or something changed |
| 4 | Orbis is unavailable, or apply stopped partway |

If apply stops partway, linked computers get no work from this one. Run the same command again to
finish. To take permission back, set `role` to `local_only` and `incoming` to `{"allow": false}`,
then plan and apply. New work is refused at once. Work already accepted continues, and projects stay.

A saved setup only narrows access. A request also has to pass service sharing, project sharing, the
provider and model limits and the load checks. The sender must sign it with the key you pinned. If
you link that computer again, plan and apply again. While a setup is saved, linked computers cannot
send messages to threads on this one. Settings sync still works. Computers without a saved setup
keep their current behavior.

For outbound work, the sender's `may_send` check governs remote placement. A saved setup
must be active and its role must allow sending. Choose **Unlink** to stop outbound placement
to that peer. Under a saved onboarding policy, revoking a peer stops new inbound work from
that peer. Existing T3 auto-failover checkpoints keep their own opt-in settings. Use
**Cancel mirror** on the source to withdraw that opt-in.

Only GitHub repositories can be matched between computers. The repository of the folder has to match
`repo`. Forks are different repositories.

Daemons use the multiplexed `POST /v1/peers` endpoint with `scope=handoff_preflight` to
exchange an internal `HandoffPreflight` response. The UI receives `OnboardingVerifyResponse`
from `POST /v1/onboarding/verify`. Its schema appears in `docs/openapi.v1.json` and the generated clients.

The local API is `GET /v1/onboarding/discover` and `POST /v1/onboarding/plan`, `/apply` and
`/verify`. `GET /v1/peers?view=readiness` lists available runners under `agents` and earlier workers
under `runs`. The setup is in `onboarding/policy.json` in the daemon state directory. Do not copy it
to another computer. `fleet-watch doctor` reports `onboarding_not_configured`,
`onboarding_receiving`, `onboarding_not_receiving`, `onboarding_incomplete` or
`onboarding_policy_unavailable`.

## Send work

For automatic placement, use a project-free parent, a portable task such as research,
an explicit read-only permission and a stable client request ID. Set the target node to
auto to compare eligible computers. With Full Fleet, an eligible peer role and mesh
preference enabled, an auto provider can also use a healthy linked worker without an
explicit target. Unknown, stale and saturated samples cannot win.

An explicit auto target can try up to three ranked peers and an eligible local runner.
Only a failure before sending or a confirmed pre-launch refusal allows another attempt.
After an uncertain write, Orbis checks the original peer by ID.

For a portable threaded prompt, enable auto delegation and Full Fleet. Use the auto
provider with `read_only` set to true and `target_node` set to `auto`. Omit project,
history, attachments and file scope. For a schedule, use the same two fields with
`execution_mode` set to `delegate`. Keep actions off and omit compute and core settings.
Both computers must allow service sharing. Schedules also require schedule sharing on
both ends. The sender waits for the remote worker's filtered result.

For project handoff, choose **Allow incoming read-only work** on the receiver. Select
the projects to share and save. The list starts empty. All authenticated peer sessions
can see the selected active projects and submit tasks to them. On the sender, choose a
worker model on the peer card, enter a task and click **Hand off** beside the project.
The current thread supplies the parent ID. Its history stays local. The sender posts to
`/v1/delegates` with a named target node and `remote_project_id`. An unavailable target
fails the request. The daemon never retries the work on a different computer.

From MCP, call `delegate_task` with `target_node` set to a linked computer. The call needs an exact
provider, model and `remote_project_id`. It is always read-only.
Read-only Codex workers also run in folders that are not Git repositories. Codex workers that can
write still need one.

## Main and backup configuration

One computer can be Main and one can be Backup. The others are Workers, which is the default.
Main shares four groups of settings with its linked peers:

- Auto routing rules
- Safety guardrails
- Slot refill settings
- Provider pacing, including per-model rules

Other settings stay local. Passwords, tokens, cookies, TLS keys, account data and local file paths
are never included. Main leaves out rules that contain a path or something that looks like a secret.

To set it up:

1. Link the computers in both directions and keep fleet service sharing enabled.
2. On each computer, open Peer computers on the web or Fleet settings on desktop. Choose the same
   Main and Backup on all of them. A role is a local choice. A peer cannot change it or make itself Main.
3. Select **Sync Now** or wait for the next refresh. In Sync means that this computer has the
   latest revision it could verify.

Change shared settings on Main. Main replaces changes that you make to those four groups on a Backup or
Worker. Each snapshot has a schema version, revision, update time, SHA-256 hash, source node and source role.
A follower rejects a snapshot with a wrong hash, an older revision, an unknown or missing field or a
source that is not the selected computer. It then keeps its current settings.

When Main is offline, Backup serves its last verified snapshot and Workers show **Fallback Active**.
Main counts as offline if it cannot be reached or its Tailscale address answers while Orbis is stopped.
A refusal or invalid reply from Main does not start fallback.

Backup never creates a new revision, and Main never applies settings from a peer. When Main returns,
its own settings win. If its peers hold a newer revision, Main continues after that revision. After you
restore Main from an old copy, check its settings, because it then shares the restored ones.
If two computers are both set to Main, sharing stops and the status asks you to choose one.
If one peer has an unusable revision, it shows **Refused** and the other peers still update.

### What each computer trusts

The hash finds damage. It is not a signature and does not prove who made a snapshot. Trust comes from
the peer session and the roles you choose on each computer:

- **Main** trusts no peer for these settings.
- **Backup** accepts snapshots only from the peer you selected as Main.
- **Worker** accepts snapshots from Main. While Main is offline, it also accepts them from Backup, but
  only after it has synced with that Main at least once and only for the same Main node ID.
  Choosing a different Main clears this record.

A Worker cannot detect a Backup that changes the settings it passes on while Main is offline. Choose a
Backup that you trust as much as Main. When Main returns, it replaces those settings.

The state is in `config-sync.json` in the daemon state directory. Do not copy it to another
computer. `GET /v1/peers` returns the status under `config_sync`. `POST /v1/peers` accepts the
actions `set_role` and `sync_config`. Peer sessions use `/v1/peers?scope=config_sync`.

### Preview a config archive

You can download a signed copy of the current config snapshot and check it later on the same
computer. This works through the local API only. It never applies settings.

The computer needs an active signing key. Create one with `POST /v1/peers/identity/host` and
`{"action":"init","peer_id":"desk.example.ts.net"}`, using its own name.

1. Send `POST /v1/export/info` with `{"sections":["config_archive"]}` and save the `content`
   field of the reply.
2. Send that content, unchanged, to `POST /v1/import/service`. The reply holds `config`,
   `revision`, `current_revision`, `stale` and `applied: false`. `stale` is true when the archive
   is older than the stored snapshot.

The archive is limited to 16 KiB. A larger one fails with `config_archive_too_large`. Without a
key or a readable snapshot, export fails with `config_archive_unavailable`. A changed archive, or
one signed by another computer or an earlier key, fails with `invalid_config_archive`.

The preview also fails with `invalid_config_archive` when the `source_node_id` in the archive
differs from the one in the stored snapshot. A snapshot records the computer whose settings it
holds, so this happens after the computer starts following a different Main or becomes Main
itself. A stored snapshot that is `null` accepts any source. A `config-sync.json` without the
`snapshot` field is incomplete and is rejected.

## Signed peer requests

### Upgrade and rollback across signature versions

Pause shared dispatch and upgrade or roll back all linked computers together.
Until both ends use the same signature format, remote ESTOP can fail verification.
Use the local emergency stop on each computer and verify that each has paused.
Do not rely on a remote stop during the transition.

An expired session needs a signed renewal. An updated receiver rejects an invalid
signature as temporarily unavailable and leaves the sender enrolled. An older
receiver can return a permanent denial instead, causing the sender to erase its
saved session. Restoring matching binaries alone will not restore a lost session.
Keep trust and lease stores intact, pair affected links again, and verify renewal
and remote ESTOP in a controlled test before resuming shared dispatch.

Use Peer security on the web dashboard or desktop to manage keys and choose a verification mode.
For direct API calls, use the local owner bearer. Peer sessions cannot manage keys.

In v0.8.0, both `POST /v1/peers` actions `action: "estop"` and `action: "reconcile"` are **owner-API-only**.
The desktop emergency stop pauses only this computer. Neither action has a web or desktop button.

- `estop` sends a signed stop request to the linked computer selected by `node_id`.
- `reconcile` compares metadata for the selected `node_id` and shared `project`. It leaves the task queue unchanged.

The CLI also supports key management through these commands: `fleet-watch ops peer-identity`, and `peer-host`, `peer-pin`,
`peer-rotate` or `peer-revoke` with `--body` JSON. For example:
`fleet-watch ops peer-host --body '{"action":"init","peer_id":"desk.example.ts.net"}'`.

1. On each computer, create a key. `peer_id` must be the private DNS name that the other computer uses
   to reach it: `POST /v1/peers/identity/host` with `{"action":"init","peer_id":"desk.example.ts.net"}`.
2. Copy `public_key_hex` from `GET /v1/peers/identity` and pin it on the other computer:
   `POST /v1/peers/identity/pin` with `{"peer_id":"desk.example.ts.net","public_key_hex":"..."}`.
   Do this in both directions. Compare the keys over a channel you trust.
3. Watch `recent_failures` in `GET /v1/peers/identity`. When it stays empty, send
   `PATCH /v1/toggles` with `{"peer_verify_mode":"require"}` on each computer.

`observe` (default) serves a request that fails the check and records why. `require` refuses it with
HTTP 403 and an `error.code` such as `peer_signature_missing`, `peer_sender_mismatch`,
`peer_request_replayed` or `peer_key_revoked`. Private keys stay on the computer that made them.

The check covers peer sessions, non-loopback or forwarded/Tailscale requests (including
non-loopback `Host` headers) carrying an `Authorization: Bearer` header (including `/v1/pairing/*`),
and any request with `x-orbis-peer-*` headers. Direct loopback bearer clients, browser cookie
sessions, and browser sessions carrying a route's derived scoped browser bearer remain unsigned.
Whenever a peer request resolves to linked computer names at the source address, the verified
signer's `peer_id` must match that unique linked computer name across all peer scopes
(`config_sync`, `lease`, `lease_handoff`, `t3_checkpoints`, `backlog_claim`, `projects`, `result`,
`local`, `delegate`, `schedule`, `handoff`), or the request fails with `peer_sender_mismatch`.

To replace a key: `stage` it on its computer, give the new public key to the other computer with
`POST /v1/peers/identity/rotate`, then `activate`. The old key keeps working for 900 seconds unless
you set `overlap_secs`. `POST /v1/peers/identity/revoke` removes a key, or the whole computer when
`key_id` is omitted. A revoked computer cannot be pinned again through the API.

A signed config snapshot still cannot replace a newer revision.

## Schedule and backlog failover

Link each computer to every other member in both directions. Allow service sharing
and explicitly enable **Schedules** for each peer by linked name or IP. Inherited
defaults alone leave local scheduling unchanged. Enable the scheduler and automatic
refill on each member that will run them. Use the same schedule and item IDs on
each machine. The lease replicates reservations. Task definitions and checkouts
remain local.

The first election requires all members online. The lowest persistent node ID
starts as owner. Each launch requires a durable reservation on all eligible
successors. A missing acknowledgement can skip work. The daemon keeps a schedule
timestamp per ID and reserves each backlog item ID once. Give a new task a new ID.
A full or damaged store, changed membership or revoked sharing blocks launches.

Shutdown drains the owner and allows up to 1.5 seconds for handoff to the
highest-ranked healthy peer. To yield before sleep, send `{"action":"yield_lease"}`
to `POST /v1/peers` with local operator authorization. `notified` reports whether
the target acknowledged the drain. In a two-computer group without a witness,
the named successor can take over and renew while the former owner is offline,
even if it goes offline before the next poll. The former owner stays fenced
across restarts. Once both computers resynchronize, a new outage needs a new
handoff or a witness. An abrupt sleep uses the offline path.

Without renewal, the owner stops launching work 26 seconds after it starts
asking for votes. The first eligible standby by node ID waits at least 32 seconds
from receipt of the last lease (45 seconds for legacy leases) before it can take
over with the other surviving members. Each computer uses its own boot clock,
which counts time asleep and ignores wall-clock changes.

**Two-computer expiry takeover requires a witness.** Without a named handoff
or an agreed witness, neither computer can renew or take over alone. The daemon
logs a degraded, unwitnessed state. If a lease names a witness, its vote is
required whenever a member is missing. Takeover may require an additional
32 seconds of observing an unchanged witness record. Healthy linked members
make no witness requests, except that with `backlog_main = lease_leader` the
owner writes the record once if the store has none.

Configure the same store on both daemons while they are linked. Set one
complete group of environment variables.

- Cloudflare R2 uses `ORBIS_WITNESS_R2_ACCOUNT_ID`, `ORBIS_WITNESS_R2_BUCKET`,
  `ORBIS_WITNESS_R2_ACCESS_KEY_ID` and `ORBIS_WITNESS_R2_SECRET_ACCESS_KEY`.
- A private GitHub repository uses `ORBIS_WITNESS_GITHUB_REPO` (`owner/repo`)
  and `ORBIS_WITNESS_GITHUB_TOKEN`.

R2 takes precedence. To use GitHub, unset all R2 settings. The daemon never
switches stores during an outage because separate stores could elect two owners.

If the handoff was lost, the returning owner can adopt a takeover at
the same epoch as its own drain when membership matches and all reservations
are preserved. A second outage before resynchronization can pause work.

Linked peer sessions inspect `GET /v1/peers?scope=lease` and send newer lease
records to `POST /v1/peers?scope=lease_handoff`. Both require an identified
source and schedule sharing. Replayed or conflicting epochs return HTTP 409.
Keep `failover-leases.json` local to each daemon and preserve it through restarts.

## Task claims across computers

One computer, called Main, grants every backlog lease from its own ledger. Choose it once
on each linked computer. Linked computers must allow service sharing. This choice is separate from the
Main role for shared configuration, and Backup never grants leases.

```sh
fleet-watch backlog main local               # on Main
fleet-watch backlog main main.example.ts.net # on the others: the linked name of Main
```

On Main, select the projects to share under **Allow incoming read-only work**. Linked
computers can claim tasks only in those projects.

Claim a task before you start it, and renew the lease while you work.

```sh
fleet-watch backlog claim-next --worker builder-1 --project fw
fleet-watch backlog heartbeat BL-0001 --lease LEASE
fleet-watch backlog complete BL-0001 --lease LEASE --pr https://github.com/example/app/pull/1
```

The MCP tools are `backlog_claim`, `backlog_claim_next`, `backlog_heartbeat`,
`backlog_release` and `backlog_complete`. The same actions are available under
`POST /v1/backlog`. A lease lasts 900 seconds unless you set `lease_ttl_s` (30 to 86400).

- The first claim wins. Later claims return HTTP 409 with `already_claimed` and the holder.
- An expired lease returns the task to the queue. The old holder can no longer renew or complete it.
- Tasks with overlapping `file_scope` paths in one project are not leased together. A task without a
  scope is not checked for overlap.
- Main records the linked name of the computer that asks. It ignores a different `host_id`.
- Only Main can force a release. Before you do, make sure that the worker has stopped.
- If Main is offline, claims return HTTP 503 and no local lease is created. The same applies when
  computers are linked and no Main is set (`main_not_configured`).
- An emergency stop on a computer also blocks new claims that it would forward to Main.
- Main coordinates automatic refill. A computer that follows Main never starts its own refill.
  While computers are linked and no Main is set, claims are refused but refill still runs on each
  computer, from that computer's own ledger. Set Main on every computer to stop refill on the others.

Task IDs in claims are IDs in Main's ledger. Lists, new items and edits still use the local ledger
of each computer, so create shared tasks on Main. `fleet-watch backlog split-slice` on Main divides a
slice into child tasks. A child cannot be split again, and one parent can have at most 50 children in
total. If a split gets no reply, you can repeat it when it names a parent: Main returns `already_split`
while any child is unfinished. A split without a parent has no such check, so look for the tasks on
Main before you repeat it. Schedule failover does not move Main. To change Main, stop the workers and
run `backlog main` again on every computer.

### Claims that follow the failover lease

Optionally, the holder of the schedule and backlog failover lease can grant
claims, so that claims survive a replaced computer. Upgrade every member, set up
failover as above, then run this on each one.

```sh
fleet-watch backlog main lease_leader
```

Before you switch, finish or release the claims that are already live. A claim
made before the switch is not in the lease, so a new leader does not know about
it and can grant the same task again.

The leader sends each claim, renewal, release and completion to every eligible
successor before it reports success. Replies carry `leader_epoch`, which changes
only when leadership does. Send it back to have a request from before a
replacement refused with HTTP 409 `stale_fence_epoch`. A superseded
`claim_fence_epoch` is refused with 409 `stale_fencing_token`.

- Every member needs the same items under the same IDs. Items are not copied.
  An item is matched by the repository and title it was created with, or had
  when this version first opened the ledger, so a later retitle changes nothing.
  A different item under the same ID refuses claims with `leader_ledger_diverged`.
- A held claim carries its file scope. A new leader uses the holder's paths.
- Only members of the failover group can claim. Another linked computer gets
  HTTP 409 `claimant_outside_group`.
- While a completion is unconfirmed, its branch and pull request number stay
  reserved. A new item that uses either one is refused until it is settled.
- Without a lease holder, claims are refused (`lease_fenced`). Two computers need
  a witness to replace an offline leader.
- `replication_unconfirmed` means that a successor did not confirm. Retry after
  the next lease poll from the same host and worker: a claim that was made but
  not reported is returned to you. Otherwise it expires.
- A change that the group never confirmed, made before leadership moved, is
  undone when that computer leads again. A change that lost the lease before it
  was made is refused with `lease_fenced`. An item that was closed another way
  in the meantime, such as with `/close`, stays closed.
- A `release` or `complete` that answered HTTP 503 `replication_unconfirmed` has
  an unknown outcome: the change can still be confirmed or be undone. Read the
  item on the current leader. If the claim is still held there, repeat the
  request with the same lease. If it is not, the change took effect or the claim
  ended, and repeating it returns HTTP 409 (`lease_mismatch` or
  `already_terminal`).
- If the witness record is deleted or unreadable, a computer that was not the
  active owner does not take over, because claims it never received may exist.
  Reconnect every member. This also applies if the owner could not reach the
  store to write the first record.
- A new leader gives each held claim the time it had left when last replicated.
- `split-slice` and automatic refill are off in this mode. Closing an item with
  `PATCH` or a collector is not replicated by itself. If the item's claim was still
  held, the next claim request publishes it as closed. A long receipt note is
  shortened on the other computers.
- Only the leader's ledger is current. Lists on other computers can lag.
- The lease and the witness store hold a SHA-256 digest of each lease ID, not
  the ID. They do hold worker names, pull request links and receipts.
- Claims get 96 KiB of the 192 KiB lease. That is about 40 live claims at once. Long
  file scopes on held claims lower that number.
  Entries are never removed, so over the life of a log it is a few hundred
  items, fewer if most are completed. An expired or closed claim stops counting
  as live at the next claim request. A new claim that does not fit, including
  beside the schedule reservations in the same lease, is refused with
  `claim_log_full` and changes nothing. Room is kept so that live claims can
  still be renewed, released and completed.
- A completion's `pr_url` is at most 256 bytes in this mode, with no `"` or `\`.
- To opt out, run `fleet-watch backlog main clear` or choose a fixed Main. Before a
  downgrade, follow the steps below.

A lease that has a claim log keeps it, and older versions cannot read it. To
downgrade, convert the whole group. Keep `failover-leases.json`: it holds the
members, the schedule reservations that stop a launch from running twice, and
the lease epoch.

Only the leader's backlog database is current. Removing the replication state
discards completions that no other database has applied, so keep the current
leader as Main and reconcile it first.

1. Finish or release the live claims.
2. While the daemons still run and `lease_leader` is still set, make the current
   lease leader apply its log. It is the computer whose `local.node_id` in
   `failover-leases.json` equals `local.lease.owner_node`. A new leader applies
   the log only on a claim request, so its backlog can be behind until then. On
   it, run `fleet-watch backlog release ID --lease none` for any item in
   `local.lease.backlog.items`. No lease is `none`, so HTTP 409 (`lease_mismatch`,
   `lease_expired` or `already_terminal`) is expected: the log was applied before
   the request was refused. HTTP 503 means that the log was not fully applied.
   Stop and resolve it before you continue.

   Then make that computer the fixed Main: run `fleet-watch backlog main local`
   on it, and `fleet-watch backlog main COMPUTER` naming it on each other one.
   Older versions do not know `lease_leader`. Check that each entry in
   `local.lease.backlog.items` that has a `receipt` is `done` or `dropped` in its
   backlog. If one is not, do not continue.
3. While the daemons still run, end the claims that were taken over. The new Main
   holds only the digest of their lease IDs, so an older version cannot renew or
   complete them. Let them expire, or release them with `force` on the new Main.
4. Stop every member.
5. On each, back up `failover-leases.json` and `backlog.sqlite3`.
6. On each, delete only top-level `owner_epoch`, top-level `handoff_epoch`, and
   the `backlog` field of `local.lease` in `failover-leases.json` (if present).
   Leave every other field as it is.
7. If you use a witness, its record holds the same lease. Delete only its
   top-level `backlog` field and keep every other field, including `claims`.
   The record is `lease.json` on the `orbis-lease-<group>` branch of the GitHub
   repository, or the `orbis-lease-<group>.json` object in the R2 bucket. Do not
   delete the record: a computer that was not the active owner does not take over
   without it.
8. On each, remove the replication state from `backlog.sqlite3`:
   `DELETE FROM replicated_claims;`
9. Downgrade every member, then start them.

The `identity_hash` column, its `keep_identity` trigger and the empty
`replicated_claims` table stay in `backlog.sqlite3`. Older versions do not use
them.

## Check results

Choose **View result** for a worker on its peer card or use
`GET /v1/delegates/{node}:{remote_id}`. The report lists up to 128 workers for this
session. Direct lookup also works for older workers. Each summary, receipt summary and
optional delegate log is filtered and limited to 8 KiB. Logs require capture on the
receiver. Numeric exit codes are unknown when the runner only records terminal state.

## Transfer a T3 thread

Link both computers on the tailnet and enable service sharing. In **Peer computers > T3 threads**,
select a local thread and choose **Mirror to**. This shares its title, sanitized last completed
assistant message, Git origin, branch and commit with the selected computer. It does not copy
files, unsaved work or the full transcript. Ensure the destination checkout is ready.

Choose **Stop and transfer** to interrupt and archive the source. For unattended work, enable
transfer on shutdown on the source and automatic resume on the standby. Both default to off.
The standby checks every 15 seconds. For manual work, choose **Resume in T3 here** after release.
If multiple local projects match, enter the local T3 project ID before resuming.
T3 starts a new approval-required thread with the checkpoint. The original stays archived.
The transfer link opens the new thread in the destination dashboard.

A dropped connection alone cannot prove that T3 stopped. An offline source without a confirmed
release stays blocked. Reconnect it and finish the transfer. A lost launch response pins the
local project and request ID for a manual retry. Never manually restart the archived source.

Choose **Cancel mirror** on the source before stopping starts. Choose **Forget checkpoint**
on either computer after a successful resume. This removes the local checkpoint and leaves
both T3 threads intact. The source sends a cancellation to the standby when linked. An undelivered cancellation
expires after seven days. Until then, that thread cannot be mirrored again to the same standby.
The standby remembers recent cancellations and rejects older checkpoints for them.
The source also keeps the last forgotten epoch, so a new mirror ranks above it after a clock correction.
If the standby still answers a new mirror as stale, mirroring fails, the local entry is removed and
a cancellation is queued, because an older standby gives that answer for a copy it already holds.
Until the standby acknowledges a new mirror, the source resends it and will not stop the thread.
The standby keeps the receipt of a completed transfer until the source has it, including after
**Forget checkpoint**. An undelivered receipt does not expire. It counts toward the 64 checkpoints
while it is shown, and not after it is forgotten.
Finished entries that the other computer knows about expire after 30 days on the next store update. Shutdown waits up to
1.5 seconds for transfers. The next start retries pending stops.

The local GET peers response includes discovery and checkpoint state. The existing POST peers
route accepts local scopes t3_mirror, t3_auto, t3_drain, t3_resume and t3_forget with source_node,
source_thread_id and the displayed epoch (zero for a new mirror). Supply standby for a mirror,
auto_failover for a toggle or project_id to select an explicit local project when the origin
has no unique match. Only reciprocal peer sessions can push t3_checkpoints. A peer cannot
enable auto-resume or initiate a launch.

Delivery state is kept in `t3-handoff-delivery.json`, apart from `t3-handoff-checkpoints.json`,
so an older version can still read the checkpoints. An older version ignores the delivery file.
While it runs, forgotten receipts are not delivered and unacknowledged mirrors are not marked.

## Polling the peer list

`GET /v1/peers` answers from memory. It never contacts a peer, opens a database or runs a
command while the client waits. A background refresh updates the T3 section once it is five
seconds old, or later when the last scan was slow. `t3` is null until the first refresh after a
daemon start completes. Changes made through `POST /v1/peers` are visible to the next read.
Roles and sync status also come from memory. `config-sync.json` is read again only after it changes.
