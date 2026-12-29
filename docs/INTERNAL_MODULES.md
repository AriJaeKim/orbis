# Internal Rust modules without a production caller

These `fw-daemon` and `fw-core` modules compile and have tests, but nothing in a shipped binary calls them. Their behavior is not a product feature. `python -m tools.internal_module_callers --check` compares the list with [the wiring debt file](internal_module_wiring_debt.json), which may only shrink.

When you wire a module, remove it from that file and from this page.

## fw-daemon

| Module | What it holds | What wiring needs |
| --- | --- | --- |
| `idle_compaction` | Decides when an idle Claude thread should compact before its prompt cache expires | A policy decision to compact threads automatically, plus a source for each thread's last request time |
| `pairing_auth` | In-memory pairing and authorization primitives | A decision to replace or extend `pairing`, which already serves browser pairing |
| `webhook_triggers` | Signature checks, delivery deduplication, filters and templates for webhook schedules | An inbound HTTP route, secret storage and a threat review |

## fw-core

| Module | What it holds | What wiring needs |
| --- | --- | --- |
| `connectors` | Connector configuration rules and outbound notification boundaries | A sink or work tracker implementation and consent to send data out |
| `curated_memory` | Per-session memory snapshots and staged updates | A decision on how it relates to the daemon's project memory store |
| `diagnostics` | Redacted support bundle export | Nothing new. `fleet-watch diagnostics` ships its own exporter, so one of the two should be retired |
| `diff_helpers` | Diff excerpts and Git patch path parsing | A review surface that renders excerpts |
| `jira_adf` | Jira rich text to and from Markdown | A Jira client |
| `pulse_spectrum` | A telemetry snapshot for visual display | A route and a view |
| `rag_directory` | A display-safe tree of indexed folders | A route and a view |
| `rag_mrl_funnel` | Two-stage vector retrieval | Recall measurements on real embeddings. Only a benchmark calls it now |
| `remote_refill` | Refill planning across hosts | Capacity reports from remote hosts |
| `scheduler` | Basic schedule due checks | Nothing new. The daemon runs `schedules`, so this is a candidate for removal |
| `thread_connectors` | Contracts for reading conversations from other tools | A per-source opt-in and a reader for each source |

## Unused helpers

`reviews::receipt_supports_full_review_claim` in `fw-daemon` is called only by tests. It checks that a review receipt covers an exact repository, base and head. No current route makes that claim.

The scanner in `repo_integrity` in `fw-core` looks for poisoned agent hooks and editor tasks. Only its hidden-character check has a production caller, the T3 request reader. Wiring the scanner needs a decision on which repositories to scan and whether a finding blocks work.
