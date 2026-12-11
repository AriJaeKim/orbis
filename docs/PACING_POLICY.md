# Provider pacing

Run `fleet-watch pace --json` to compare used quota with the fraction of a provider window that has elapsed. Inspect each relevant reset window before routing new work. A missing reading stays unknown. Use provider caps and task requirements to decide whether to wait or route the work to another configured provider.

See [usage meters](METERS.md) and [provider configuration](PROVIDERS_SCHEMA.md).
