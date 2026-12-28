1. `rag_indexer/sweep.rs` scans each available repository in its own transaction and registers project collections. `rag_indexer/purge.rs` removes withdrawn data.
   `POST /v1/rag/rebuild` scans sources when symbols are missing or `reindex` is true. Check `GET /v1/rag/sync` for sync progress.
2. `rag_sqlite.rs` reads the SQLite indexes. Keep WAL and shared-memory sidecars with a live database.
3. `rag_vector_provider.rs` handles vector retrieval. A local loopback embedder supplies query vectors for compact int8 shard search.
4. `dynamic_rag.rs` combines ranked candidates with reciprocal rank fusion (RRF) in hybrid mode. `fw-core/src/rag_compact.rs` defines the compact format.
5. The shared packet builder in context_packet.rs reserves mandatory rules first. The daemon reads excluded_paths from rag-policy.json before source access.
6. project_memory/routine.rs saves explicit browser preferences at dispatch. Task completion archives them. The project memory API returns audit rows and accepts restore requests.
7. http/peer_export.rs checks the original task before tailnet serialization. Only sanitized learning deltas up to 4 KiB may accompany a peer receipt.
8. http/peers.rs binds workers to a peer session and rechecks the receiver's project allowlist on handoff.
   workload_balancer/linked.rs filters results and limits each summary and log excerpt to 8 KiB.

Tool receipts use the admitted thread's JSONL log. `harness_api/context/receipts.rs` builds a
request-local FTS5 index from one redacted result. It stays out of the shared RAG indexes.
Native prompts and recorded web prompts both use `assemble_thread_messages`.
