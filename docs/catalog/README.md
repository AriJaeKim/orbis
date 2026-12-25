# Sharded Feature Catalog

`docs/FEATURE_CATALOG.md` is a compiled view built from the 16 domain shards in
`docs/catalog/domains/*.json` plus live static source scanners in
`tools/generate_feature_catalog.py`.

## Layout

- `domains/<domain>.json`: 16 domain shards owning capability route prefixes,
  source module links, and capability evidence entries with declarative wiring
  checks. Every JSON object uses sorted keys and `schema_version: 1`.
- `overrides/`: Optional JSON override shards applied after domain loading. See
  [overrides/README.md](overrides/README.md).
- `changelog.d/`: Optional per-PR catalog change fragments to avoid merge
  conflicts on monolithic docs. See [changelog.d/README.md](changelog.d/README.md).

## Compiling and Checking

```sh
python -I -B -X utf8 tools/generate_feature_catalog.py
python -I -B -X utf8 tools/generate_feature_catalog.py --check
```

Do not hand-edit `docs/FEATURE_CATALOG.md` directly; edit the owning domain
shard under `docs/catalog/domains/` and recompile.
