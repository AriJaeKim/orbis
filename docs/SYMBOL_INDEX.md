# Symbol index

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/SYMBOL_INDEX.md)

A local index of function, class and constant skeletons, so an agent can find code by name or topic and read only the slice it needs instead of grepping or opening whole files. This is Layer A of the efficiency spec: Python `ast`, a lightweight regex extractor for TypeScript and JavaScript, and SQLite FTS5. It uses the standard library only; paraphrase search through local embeddings is optional and off by default (see "Optional local embeddings").

Run from the Fleet Watch checkout.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/SYMBOL_INDEX.md#L7)

- `build` indexes the configured checkouts (`--repo PATH` indexes the given ones, `--force` re-reads everything). It is incremental: a file is read again only when its size or mtime changed and its sha256 differs, and deleted files leave the index. A run with nothing changed reads no files.
- `find QUERY` prints a ranked outline grouped by relative path, one `line signature  # first doc sentence` row per symbol, and stops at the token budget with a `+N more` line. `--json` returns the same hits as data. `--include-private` and `--include-tests` widen the results, and `--repo NAME` narrows them.
- `body FILE:LINE` prints the exact source lines of the innermost symbol that covers that line. It refuses when the file changed since it was indexed, so a slice never mixes versions. Run `build` and ask again.
- `callers SYMBOL` follows re-export aliases and lists matching sites up to `callers_limit`. Test files are marked. Use `--exclude-tests` to hide them or `--repo NAME` to search one checkout.

Exit codes: `0` done, `1` refused (switched off, not built, not found, stale file), `2` a bad argument or config.

## What is stored

The index includes private names, dunders and tests. `find` hides private and test symbols by default. Each symbol stores its signature, decorators, kind, line range and first doc sentence.

A re-export (`from .core import x`, `export { x } from "./core"`, an entry in `__all__`) becomes an edge, never a second symbol. `export { x as y }` and `import x as y` also record an alias edge, so searching or asking for callers of `y` reaches the definition of `x`.

Edges record calls, imports, re-exports, inheritance, references to known names, and dynamic loader sites (`import_module`, `require(variable)`, `import(variable)` and the like). A dynamic site with a literal target names it. Otherwise it records `<dynamic>`, which is how a caller scan can tell that a name might be loaded some way the index cannot see.

Caller matching uses names. `Class.run` narrows the definitions, but calls to unrelated methods named `run` can still appear. Check `truncated` for omitted matches and `unknown` for unreadable files in the JSON result.

## Ranking

BM25 over the name (plus its camelCase and snake_case words and any alias), the signature, the doc summary and the path, multiplied by `1 + log1p(in_degree)`. `in_degree` counts the distinct callers, importers and referrers of the name in the same checkout, with the callers of its aliases added. A high-leverage abstraction ranks above a one-off helper with the same words. The column weights are `bm25_weights`.

## Python API

Other tools import the module and never shell out to it.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/SYMBOL_INDEX.md#L40)

`load_settings(skill_dir=None)` returns the validated `Settings` without opening the store, so a caller can branch on `settings.enabled` before it decides how to behave. `SymbolIndexError` carries the CLI exit code in `.code`. Results have `to_dict()` for JSON.

## Configuration

`workflow_rules.symbol_index` in [config.example.json](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/SYMBOL_INDEX.md#L55) holds every default. The skill directory's `config.json` overrides it, like the other tools. Nothing here is hard-coded in the tool.

- `enabled` is the on/off switch. Off, every command except `--set-enabled` exits `1` with a one-line reason and leaves the store untouched, and the API raises `SymbolIndexDisabled`. `--set-enabled on|off` writes the switch to the skill directory's `config.json`.
- `store_path` (default `~/.fleet-watch/index/symbols.sqlite3`) and `repo_roots` (a list of `{name, path}`; empty means the Git checkout you run from).
- `max_tokens` and `chars_per_token` set the outline budget. Token counts are an estimate, characters divided by `chars_per_token`.
- `doc_summary_chars`, `signature_chars`, `find_candidates`, `prefix_min_chars`, `callers_limit`, `max_file_bytes` and `busy_timeout_ms` bound the work and the output.
- `python_extensions`, `script_extensions`, `exclude_dirs`, `test_dir_names`, `test_file_globs`, `reexport_basenames` and `dynamic_loader_calls` decide what is indexed and how.

A change to the extractor version or to a setting that alters what extraction stores (limits, extensions, test or re-export rules) rebuilds each repo the next time it is included in a `build`. A subset build preserves the other repos' last indexed results. A schema change still recreates the entire store.

## Limits

- The TypeScript and JavaScript extractor is regex based. It blanks comments, strings, templates and regex literals and tracks braces, but it has no types and can miss exotic syntax (decorators split over several lines, computed method names, JSX in `.js` files). A file it cannot parse as Python records the error and keeps going.
- `find` is lexical unless the optional local embeddings are enabled (below).
- The index is a cache. Delete the store and `build` recreates it.

## Optional local embeddings

Layer B adds paraphrase retrieval to `find` and to `coach_lessons.py match`. It is **off by default**
(`workflow_rules.local_embeddings.enabled: false` in [config.example.json](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/SYMBOL_INDEX.md#L74)) and every tunable lives in
that one section: provider, model id and pinned revision, dimensions, model and cache directories, RRF `k`, lexical
and vector candidate limits, `min_cosine`, timeout, text clip and scan caps.

- **Provisioning.** Nothing is ever downloaded on import, lookup, startup or fallback. Install `fastembed`
  yourself, place the model files under `model_dir`, and write `model_dir/model_manifest.json` with the
  `model_id`, `revision` and `dimensions` that match the config, plus `files`: a map of each model file (relative to
  `model_dir`) to its sha256. `files` must include every path that `required_files_by_model` lists for the model id (exact relative paths,
  never suffixes; an unlisted model fails closed), and `model_dir` itself is handed to FastEmbed as
  `specific_model_path`, so it cannot pick another cached snapshot. Every listed file is hashed before inference, so a label alone never proves the
  revision; a missing, escaping or mismatching file fails closed. A floating revision such as `main` is rejected.
- **Build outside lookup.** `symbol_index.py embed` and `coach_lessons.py embed` write the vector caches
  (`symbols.vectors.sqlite3`, `lessons.vectors.sqlite3`, one per consumer). Entries are keyed by scope
  (repo or lesson store), model id, revision, dimensions, the verified model artifact digest and the sha256 of a bounded skeleton or lesson summary.
  Only those clipped texts are embedded; prompts and source bodies are never stored or sent.
- **Fusion.** Filters (repo, private, test, live lesson state, category) run first. Candidates from the existing
  FTS5 ranking and from cosine similarity are merged by reciprocal rank fusion with stable id tie-breaks. Exact
  name matches stay first; the result shape, limits and injection caps are unchanged.
- **One deadline.** `timeout_seconds` bounds the whole hybrid step (model load, query embedding, cache read and
  scoring), not only the embedding call; `max_scan_vectors` (default 50000) caps the vectors scanned per scope.
- **Fail closed.** A missing dependency or model, corrupt or stale manifest or cache, invalid vectors or a timeout
  returns the existing FTS5 (or lexical fallback) result byte for byte. Re-run `embed` after changing the model.
- Tests: `tests/test_local_embeddings.py` uses a stub provider and runs offline.


## Project vector collections in the native daemon

Open **Fleet ? RAG & Stores ? Vector collections** to see shared and project
collections. A blank custom ID selects a project's built-in collection.
Custom IDs create additional collections within a domain. Editing the display
name or disabling retrieval leaves the file and its rows intact.

**Sync Files** and **Auto-sync** prune missing and excluded files from the
symbol and document inventories, including FTS5 rows. Removing a folder in
Editable Source Manager immediately hides its files from search. A more
specific selection or independent child registration remains active.
Explicit exclusions still win. The personal scanner's built-in filename
and directory filters do not purge externally registered documents.
Adding a folder back lets the next scan index its symbols again. Document text
and embeddings still come from their respective producers. Sync resolves
relative document paths using the document root registry or a matching
repository. It leaves unmapped labels alone when no registry exists.

Sync removes a digest from a managed built-in shard after its last reference
in that project or shared index disappears. Custom collections and legacy
producer caches keep their own write ownership. Each index commits pending
cleanup with its source changes. Sync checks references again before pruning
project shards and then shared vectors. If a database or shard fails, sync
reports the error and retries pending work on the next run. Successful
source changes remain committed.

Coach uses its event log for lesson retrieval. Default `lesson_search` omits
rejected, retired and rolled-back lessons. Use an explicit `status` to review
history. Matching and prompt injection only use active or approved lessons.

The Rag Server card's **Rebuild Index** action sends an authenticated
`POST /v1/rag/rebuild` with `{}`. Concurrent requests share one job.
`GET /v1/rag/rebuild` reports its state, symbol count or failure reason.
The daemon recreates full-text search from the active SQLite symbol inventory
in a transaction with a 60-second query budget. Source scans and embedding
generation remain separate producer tasks. **Refresh** only reads status.

Authenticated clients can list collections at `GET /v1/rag/collections` (also
`/api/rag/collections`). Missing files have null counts, bytes and timestamps.
An unreadable or over-budget count is also null. A measured empty table reports
zero. `enabled` is the catalog switch. Personal access additionally requires the
Personal RAG policy and `include_personal: true` on each read or write of vectors.

Send one JSON object per POST to the same endpoint. For example, create a
custom docs collection, index a vector, then retrieve the nearest matching
digests in project docs and threads.

```json
{"action":"configure","collection":{"key":{"project_id":"demo","domain":"docs","id":"adr"},"name":"Decisions","enabled":true}}
```

```json
{"action":"upsert","key":{"project_id":"demo","domain":"docs","id":"adr"},"scope":"model-v1","model":"demo/model","digest":"doc-1","vector":[1,0]}
```

```json
{"action":"search","project_id":"demo","domains":["docs","threads"],"scope":"model-v1","vector":[1,0],"top_k":5}
```

- Domains are `symbols`, `docs`, `threads`, `lessons` and `personal`. Select a
  nonempty set. Search ranks all enabled collections within that set and
  project together. Omitting the project selects only shared files. A missing
  project never falls back to shared files. Set `all_projects: true` without
  a project ID to merge shared and project results for the same scope.
- New managed files use signed int8 codes with one float scale per row.
  Existing float files keep their format. Each 50,000-row partition has its
  own listing with `quantization` and a logical shard name such as
  `symbols-orbis`. On overflow the original file becomes logical
  `symbols-orbis-p0` and the next file is `symbols.vectors-p1.sqlite3`.
  Use the structured project, domain and custom ID for routing.
- Use lowercase ASCII project and custom IDs up to 64 bytes, starting with a
  letter or digit. Dots, underscores and hyphens are allowed. Consecutive dots,
  trailing dots and Windows device names are rejected.
- Indexers supply finite embeddings and choose an exact scope identifying a
  compatible model and revision. Supply the embedding model ID in `model` when creating a shard. Existing model IDs cannot be changed by upserts. Use the same dimensions throughout a file.
  A producer can write a built-in work collection directly. Configure custom
  or personal collections before writing. Search accepts 1?32 results.
- Files live under `index/vectors/projects/<project_id>/<domain>.vectors.sqlite3`.
  Custom files use `<domain>.<id>.vectors.sqlite3`. Shared files stay directly
  under `index/vectors`. The catalog stores only settings in `collections.json`.
  Legacy symbol and lesson files remain readable with their original scope
  keys. Their producer retains write ownership. Project membership cannot be
  inferred from legacy hashed scopes, so populate new shards from trusted
  project sources.
- These operations exchange embeddings and digests. They do not generate
  embeddings, copy text from the keyword index, or alter prompt injection.
