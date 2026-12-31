# External connectors

Fleet Watch core defines two adapter contracts. The `adapter` field selects a
registered implementation, and `kind` describes the operation it supports.

| Kind | Contract | Example adapter IDs |
| --- | --- | --- |
| `messaging` | `NotificationSink::send` receives a prepared notification | `slack`, `discord`, `telegram`, `teams`, `generic_webhook` |
| `work_tracker` | `WorkTrackerSource::list_work_items` returns redacted, normalized work items | `jira`, `linear`, `github_issues`, `generic_rest`, `local_markdown` |

These are example IDs for adapters that can be implemented outside `fw-core`.
To add one, register its ID in the host, map provider data to the shared types
and let the adapter handle authentication, transport, and response parsing.
The host validates configuration and checks that a tracker is enabled before
reading it. Core performs no network I/O and never reads the environment.

## Signed daemon webhooks

Set `ORBIS_CATALOG_WEBHOOK_SECRET` in the daemon environment for outbound
catalog drift notifications. The daemon skips delivery without a valid key.
Use a Standard Webhooks secret consisting of `whsec_` followed by standard
padded Base64 of 24 to 64 random bytes. Keep secrets out of URLs and JSON.

To require signatures on `POST /v1/schedules/{id}/run`, set
`ORBIS_WEBHOOK_RUN_<hex>` where `<hex>` is the lowercase hex encoding of
the UTF-8 schedule ID. Use a different secret for every schedule and for
outbound notifications. Restart the daemon after changing its environment.
Existing authorization and the empty or `{}` body requirement still apply.
Configured schedules require signatures on every manual run as well.
Unconfigured schedules accept ordinary authenticated runs without webhook
headers and reject signed deliveries.

Send `webhook-id`, `webhook-timestamp` (Unix seconds) and
`webhook-signature` (`v1,` followed by the Base64 HMAC-SHA256 of
`id.timestamp.raw_body`). The daemon accepts up to five minutes of clock
skew in either direction and remembers verified IDs in a bounded in-memory
cache. A restart clears this cache. Use a fresh ID for a new attempt after
an admission failure.

## Configuration

```json
{
  "id": "ops-alerts",
  "kind": "messaging",
  "adapter": "generic_webhook",
  "enabled": false,
  "require_human_approval": true,
  "endpoint_url": "https://example.com/notifications",
  "secret_env_var": "OPS_CONNECTOR_TOKEN",
  "events": ["gate.failed"],
  "redact_payloads": true
}
```

- Connectors default to disabled. Outbound messaging requires human approval
  by default. The host verifies approval for the exact message and destination
  before it calls `prepare_outbound_notification`. The sink checks the
  prepared notification's connector ID against its configured destination.
- Events are matched exactly and an empty allowlist blocks all outbound
  events. The approval setting can be turned off explicitly. Payload redaction
  is required and a config with `redact_payloads: false` is rejected.
- Use an uppercase environment variable name in `secret_env_var`. Resolve
  it inside the adapter. Keep credential-bearing webhook URLs in the secret
  environment variable and keep credentials out of config, logs, and payloads.
- Remote endpoints require HTTPS. Plain HTTP accepts only `localhost` or a
  loopback IP literal. Configured URLs can contain a port and a simple path.
  Userinfo, query strings, fragments, and encoded paths are rejected. An
  omitted endpoint supports local adapters and adapter defaults. Adapters
  must enforce the transport policy for resolved addresses and redirects.

Work item and notification fields are scrubbed before export. The shared
scrubber removes recognizable credentials and private identifiers. Core also
suppresses lines with filesystem separators or URLs, which can contain secret
paths or embedded credentials. Supply only text intended for export. An
unmarked secret can be indistinguishable from ordinary text.
