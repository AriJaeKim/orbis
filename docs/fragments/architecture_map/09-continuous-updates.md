## How Continuous Updates Work

Run from the repository root after changing a mapped surface or static fragment under
`docs/fragments/architecture_map/`.

```sh
python -I -B -X utf8 tools/generate_architecture_map.py
python -I -B -X utf8 tools/generate_architecture_map.py --check
```

The generator writes deterministic per-domain fragments under `docs/fragments/architecture_map/`
and assembles `docs/ARCHITECTURE_MAP.md` in sorted fragment order. Commit the refreshed
fragments and assembled document with the source change. The Python test suite checks drift.
Both check modes compare exact bytes because the map has no timestamp or commit ID.
For a daily scheduler, run the generator with `--out <registered-root>/docs/ARCHITECTURE_MAP.md`
and check that path with `--check --out`. The next enabled RAG sync picks up changed Markdown.
