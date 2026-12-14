# Model registry

Orbis records provider and model pairs in the daemon state directory in
`model_registry.json`. Catalog reads, catalog refreshes and custom provider
ingestion register allowed IDs. The provider sampling limit applies to outbound
work. Even the unsampled IDs enter the registry. Discovery alone gives no model
permission to run a task. Auto Policy still controls routing.

## HTTP

Use the same bearer authentication as the custom provider API.

- `GET /v1/models/registry` returns a schema version and a models array. Add
  `?provider_id=lab` to select a provider, including for PUT and DELETE when
  multiple providers use the same model ID. Ambiguous writes return 409.
- `POST /v1/models/registry` creates a custom record. Supply `model_id`,
  `provider_id` and optionally `family`, `capabilities` and `efficiency_profile`.
- `PUT /v1/models/registry/{id}` updates supplied fields. Edits pin by default.
  Set `pinned_by_user` to false to resume automatic recommendations. Pins
  preserve preferences and capabilities while measurements keep accumulating.
  The API rejects writes to counters, provenance, source and probe status.
- `DELETE /v1/models/registry/{id}` removes a custom record only.
- `POST /v1/models/registry/probe` accepts `{"model_id":"example","provider_id":"lab"}`
  or `{}` to select a pending, unpinned, automatically discovered model.
- `GET /v1/live` includes totals, pending probes and a count of models first
  seen in the last 24 hours. An unavailable registry gives a null summary.

For example, create an entry with a user-defined family and working preferences.

```json
{
  "provider_id": "lab",
  "model_id": "example",
  "family": "local-experimental",
  "capabilities": {"context_window_tokens": 64000},
  "efficiency_profile": {
    "recommended_compact_threshold_tokens": 48000,
    "recommended_roles": ["research"],
    "pinned_by_user": true
  }
}
```

## Evidence and probes

The default daemon has no active registry probe runner. A manual probe then
returns 503. An embedding can supply a `ModelProbeRunner` through
`ModelRegistry::with_runner` on its custom provider store. With a runner,
catalog refresh tries one pending model. Cached catalog reads only ingest IDs
and advertised metadata. Attempts share a persisted four-per-hour budget.
The runner must enforce a ten-second timeout and 512 total tokens at transport
level. The daemon bounds its wait and requires reported input and output
counts within budget. Timed-out results are discarded.

Custom provider speed probes contribute explicit prompt and completion counts
when available. Estimated token counts and HTTP time to first byte never
become profile measurements. Other integrations can submit individual
observations with `record_live_observation`. Input includes cache hits. Ratios
use paired counters summed over the latest 32 observations. Median latency
uses nearest rank. Missing evidence stays null.

Overall provenance identifies the basis of the record. A pending family
classification can include advertised capabilities. Observed means at least
one valid observation, without implying every capability was verified.
Recommendations use three observations as a minimum, with separate latency
and first-pass sample requirements for fast and quality-sensitive roles.
An explicit provider billing identity can seed a cost preset before probing.
No recommendation changes routing, subscription settings or billing.
