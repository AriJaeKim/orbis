# PR preflight

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/PR_PREFLIGHT.md)

[pr_preflight.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/PR_PREFLIGHT.md#L3) checks a pull request before it is opened or readied. It is read-only (git diff and cat-file only).

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/PR_PREFLIGHT.md#L5)

| Check | What it verifies |
| --- | --- |
| `body` | Human then AI section, a `Regression:` line (a PASS must name the exact head when `--head-sha` is given), a `Callers checked:` line. Skipped when no body is given. |
| `secrets` | Added lines and touched paths: secret-looking patterns, forbidden file names and repo folders, absolute or `..` paths. |
| `coverage` | Each added or modified non-test Python function is mentioned by a test in the diff or in the suite at head (a name-match heuristic, not execution). |
| `callers` | `check_callers()` seam. Reports `skipped` (stub) until a provider with `callers(path, name)` is registered with `register_caller_provider()`. |
| `diagnostics` | Opt-in (`--diagnostics`). Runs scoped compiler/type-checker checks on changed Python (in-memory `compile()`), Rust (`cargo check --tests --message-format=short`), and TypeScript (`tsc --noEmit`) files, capped to `diagnostics.max_lines` (default 25). |

Exit 0: pass, skipped or disabled. 1: a finding. 2: bad argument, config or git failure.

All settings, including the on/off switch, are in `workflow_rules.pr_preflight` (defaults in [config.example.json](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/PR_PREFLIGHT.md#L19)).
`--set-enabled on|off` writes the switch, `--rules` prints the effective settings.
Coverage skips reading test files when there are no changed functions to match and still reports unreadable or unparseable sources.
`--set-skip-empty-test-scan off` restores the full scan through `coverage.skip_empty_test_scan`.
