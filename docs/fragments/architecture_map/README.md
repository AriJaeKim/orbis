# Architecture Map Fragments

`docs/ARCHITECTURE_MAP.md` is deterministically assembled from the numbered
section fragments in this directory by
[`tools/generate_architecture_map.py`](../../../tools/generate_architecture_map.py).

## Layout

- **Static authored fragments** (edit directly, then regenerate):
  - `01-topology.md` — System Topology Diagram
  - `08-test-suites.md` — Test Suites & CI Verification Gates
  - `09-continuous-updates.md` — How Continuous Updates Work
  - `static/03-typed-v1-payloads.md` and `static/07-rag-notes.md` supply
    authored text inside the generated HTTP and storage sections.
- **Generated domain fragments** (rebuilt from repository source):
  - `02-workspace.md` — Rust Workspace Crates & Binaries
  - `03-http-api.md` — Daemon HTTP API Surface
  - `04-cli-mcp.md` — CLI & MCP Surface
  - `05-web-ui.md` — Web UI Architecture
  - `06-desktop-mobile.md` — Desktop (Tauri) & Android/Mobile Shells
  - `07-rag-storage.md` — RAG & Storage Architecture

## Merge-Conflict Hygiene

- Each subsystem owns its own numbered fragment so parallel PRs touching
  disjoint domains do not edit a shared template block.
- Generated lists use one item per line and deterministic sorting (no packed
  multi-item rows, no volatile line numbers, and no per-crate module counts).
- Run `python -I -B -X utf8 tools/generate_architecture_map.py` to refresh all
  generated fragments and reassemble [`docs/ARCHITECTURE_MAP.md`](../../ARCHITECTURE_MAP.md).
- Run `python -I -B -X utf8 tools/generate_architecture_map.py --check` to
  verify both the generated fragments and the assembled map byte-for-byte.

## Custom output

With `--out PATH` alone the generator writes only the assembled map. Add
`--fragments-dir DIR` to write and check the six generated files there.
Custom directories require an explicit `--out PATH`. The map cannot overwrite
any of the five authored inputs in the repository or the selected directory.
If DIR contains no authored files, the repository supplies all five.
To override them, copy all five into DIR with the same relative paths.
An incomplete set or an empty authored file fails generation before any output changes.
