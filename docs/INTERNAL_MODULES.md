# Internal Rust modules without a production caller

No top-level module in `fw-daemon`, `fw-core` or `fw-meters` is currently listed as lacking a production caller. `python -m tools.internal_module_callers --check` compares the source with [the wiring debt file](internal_module_wiring_debt.json), which may only shrink. It is a static reference check, so it does not show that a feature works end to end.

Wire a new module to a shipped binary in the change that adds it.

## Unused helpers

`reviews::receipt_supports_full_review_claim` in `fw-daemon` is called only by tests. It checks that a review receipt covers an exact repository, base and head. No current route makes that claim.

The scanner in `repo_integrity` in `fw-core` looks for poisoned agent hooks and editor tasks. Only its hidden-character check has a production caller, the T3 request reader. Wiring the scanner needs a decision on which repositories to scan and whether a finding blocks work.
