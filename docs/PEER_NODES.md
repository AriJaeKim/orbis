# Peer computers

1. Enable Orbis login on each receiving daemon. Use a private HTTPS origin with a certificate
   trusted by the web PKI and a DNS name that resolves to an RFC 1918 or Tailscale IPv4 address.
   Tailscale Serve can use its MagicDNS name. For other LAN names, configure the existing
   HTTPS reverse proxy to forward to the loopback daemon with a loopback Host header.
   The daemon still rejects arbitrary Host headers. No firewall or listener changes are automatic.
2. Keep fleet service sharing enabled. In Parallel Work Lanes → Peer computers → Allow incoming read-only work, select the
   installed providers you want this machine to offer and save. Configure the same capabilities
   on the sender to let its local node compete for those jobs.
3. On the sender, enter the receiving computer's HTTPS URL and its Orbis username and password.
   Use a trusted computer only. The receiving daemon can see the original prompt and supplied task
   metadata. A peer can see IDs, providers, models, states and update times for peer workers.
   Repeat on the other computer for two-way placement. Existing Tailscale discovery remains
   separate. LAN pairing uses an explicit address and does not scan the subnet.
4. Check the peer's RAM, active jobs, provider capabilities and workers. A fresh link may
   briefly appear offline. Unknown capacity excludes a node. Model lists come from discovery
   caches and may be unavailable. An advertised model list limits placement to its entries.
5. To disconnect, choose Unlink. This removes the outgoing link and requests remote logout.
   An unreachable peer cannot confirm logout. The credential expires under the receiving
   daemon's session policy. Account reset also revokes sessions. Sign in again after a sender
   restart. Unlinking does not cancel work already accepted by another machine.

The sender exchanges the password once over verified TLS for a scoped session. It retains
only the session in memory. There is no fallback to a local API token. A peer session can
read the receiving node's own report, submit a local-only read-only delegate and sign out.
It cannot manage links, relay work, request worktrees or read transcripts. Remote work
runs under a dedicated parent on the receiver. Inspect logs or cancel there.

For linked placement, send `POST /v1/delegates` with `target_node: "auto"`,
`permission_mode: "read_only"` and a portable task kind such as `research`.
Use a parent without a project and keep a stable client request ID. When using
`provider: "auto"`, enable Full Fleet and choose an eligible peer role. Provider selection
alone never opts into linked placement. Remote status includes metadata only. Read the
result on the receiving computer.
The daemon compares eligible workers using its balance policy after admission checks.
Unknown, stale and saturated samples cannot win. Existing local safety holds still apply.
Remote rows in `GET /v1/delegates` carry `target_node` and `remote_id`. They consume slots
on the host that runs them. The peer report includes up to 128 recent delegates under `peer_*` parents.
A failed delivery is reconciled on that host only. No automatic retry runs a second copy.
