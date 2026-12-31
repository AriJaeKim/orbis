# xMemory-style retrieval benchmark for thread decisions (BL-0034)

**Verdict: do not adopt the topic/episode/decision hierarchy.** On synthetic threads, a flat index with one record per decision found the same decisions as the hierarchy, ranked them higher, answered faster and used about half the memory. The gain over today's search comes from having decision records, not from the hierarchy. A decision-record index is worth a prototype on real threads. Nothing in the daemon changes with this benchmark.

## What Orbis does today

- Thread search scores every message as its own document and adds the thread title to it. See `search_projected` in [`thread_rag.rs`](../rust/crates/fw-daemon/src/thread_rag.rs) and the BM25, title, phrase and trigram formula in [`thread_rank.rs`](../rust/crates/fw-daemon/src/thread_rank.rs).
- Dynamic RAG calls that search from `query_threads` in [`dynamic_rag/local.rs`](../rust/crates/fw-daemon/src/dynamic_rag/local.rs) and merges vector hits with reciprocal-rank fusion in [`dynamic_rag/retrieval.rs`](../rust/crates/fw-daemon/src/dynamic_rag/retrieval.rs).
- Retrieval has no decision, episode or topic type. A message such as "Agreed, go with canary." matches a question about the rollout plan only through its thread title.

## What the benchmark compares

[`tools/bench_xmemory_decisions.py`](../tools/bench_xmemory_decisions.py) uses only the Python standard library and generated text. It scores every arm with the daemon's ranking formula and constants. A unit test fails if those constants drift.

| Arm | Index |
|---|---|
| `flat_chunks` | One document per message, as today |
| `flat_records` | One document per current decision, holding the text of its episode. This is the control without a hierarchy |
| `hierarchy` | Top 3 topics, then their top 6 episodes, then the decisions inside them |
| `chunks+records`, `chunks+hierarchy` | Reciprocal-rank fusion of `flat_chunks` with one decision arm |

Each topic is one thread with five episodes of nine messages. Subsystem names and option names repeat across topics, so wrong threads look similar. Every query has one correct message.

| Query kind | Asks for |
|---|---|
| Explicit | A decision whose message names the subject |
| Terse | A decision whose message only names the choice |
| Revised | The newest decision after a subject was reopened |
| Rejected | A decision, by naming the option that lost. Only the discussion mentions that option |
| Detail | An ordinary message with an error code, not a decision |

Recall@5 and MRR@5 cover the first four kinds. Detail is reported separately.

## Results

Seed 34, Python 3.13.5 on one Linux x86_64 host. Quality and index size repeat for a seed on the same Python version. Latency does not.

| Corpus | Arm | Recall@5 | MRR@5 | Detail recall | p50 ms | p95 ms | Index KiB |
|---|---|---|---|---|---|---|---|
| 900 messages | `flat_chunks` | 0.346 | 0.294 | 1.000 | 1.217 | 1.328 | 1151 |
| | `flat_records` | 1.000 | 1.000 | 0.000 | 0.275 | 0.339 | 481 |
| | `hierarchy` | 1.000 | 0.950 | 0.000 | 0.956 | 1.208 | 1024 |
| | `chunks+records` | 1.000 | 0.933 | 1.000 | 1.522 | 1.691 | 1628 |
| | `chunks+hierarchy` | 1.000 | 0.886 | 1.000 | 2.196 | 2.559 | 2171 |
| 2,700 messages | `flat_chunks` | 0.322 | 0.286 | 1.000 | 1.539 | 1.764 | 3377 |
| | `flat_records` | 1.000 | 0.937 | 0.000 | 0.352 | 0.484 | 1342 |
| | `hierarchy` | 1.000 | 0.868 | 0.000 | 1.327 | 1.896 | 2861 |
| | `chunks+records` | 0.998 | 0.795 | 1.000 | 1.929 | 2.257 | 4712 |
| | `chunks+hierarchy` | 0.998 | 0.820 | 1.000 | 2.932 | 3.673 | 6231 |
| 7,200 messages | `flat_chunks` | 0.308 | 0.278 | 1.000 | 2.249 | 2.593 | 8920 |
| | `flat_records` | 1.000 | 0.931 | 0.000 | 0.533 | 0.949 | 3522 |
| | `hierarchy` | 1.000 | 0.722 | 0.000 | 2.075 | 4.059 | 7466 |
| | `chunks+records` | 0.980 | 0.690 | 1.000 | 2.860 | 3.561 | 12435 |
| | `chunks+hierarchy` | 0.984 | 0.628 | 1.000 | 4.460 | 6.712 | 16379 |

What this shows:

- **Message search misses most of these decisions.** At 7,200 messages `flat_chunks` found every explicit decision, 51% of revised ones, and no terse or rejected ones.
- **The hierarchy adds nothing over flat records.** Recall was equal at every size, and MRR was lower at every size.
- **A decision index cannot replace message search.** Both decision arms scored 0 on detail queries, so any adoption would have to add to message search.
- **Fusion costs ranking quality.** It restored detail recall, but at 7,200 messages it lowered MRR from 0.931 to 0.690 for records. A separate decision lane may work better than fusing lists. This benchmark did not test one.

### When decisions are missed

The runs above assume every decision was recorded. With a simulated extractor that misses about 20% of them (`--extraction-recall 0.8`, 7,200 messages):

| Arm | Recall@5 | MRR@5 |
|---|---|---|
| `flat_chunks` | 0.308 | 0.278 |
| `flat_records` | 0.785 | 0.738 |
| `hierarchy` | 0.785 | 0.585 |
| `chunks+records` | 0.837 | 0.597 |
| `chunks+hierarchy` | 0.842 | 0.547 |

Recall of the decision arms is capped by extraction, so extraction quality matters more than index shape.

## Limits

- The text is synthetic and its questions reuse words from the threads. Perfect recall here is a ceiling effect, not a forecast for real threads. Use the comparison between arms, not the absolute scores.
- Decisions, episode boundaries, topics and "this replaces that" links come from the generator. Orbis has no extractor for them, and its cost was not measured.
- The arms are lexical. No embeddings or model calls were tested, so paraphrases with no shared words are out of scope.
- "xMemory-style" means the topic/episode/decision structure named in the backlog item. The published xMemory system was not consulted or reproduced, and its results are neither confirmed nor refuted.
- Latency and size are for Python objects with prebuilt indexes. The daemon scans messages per query and is written in Rust, so the numbers compare arms only.
- The fan-out and parent weight were fixed in advance and not tuned. Tuning might improve the hierarchy's ranking.

## Next steps

1. Label a small set of real decision questions, with the thread owner's consent and outside the repository. Measure how often today's search misses them.
2. If the misses are confirmed, prototype explicit decision records, written when a user or agent marks a decision. Include the episode text and a link to the decision each one replaces.
3. Reconsider a hierarchy only if flat records lose recall on that real set.

## Reproduce

```sh
python3 -B -X utf8 -m tools.bench_xmemory_decisions
python3 -B -X utf8 -m tools.bench_xmemory_decisions --extraction-recall 0.8
python3 -B -X utf8 -m unittest tests.test_xmemory_bench
```

`--topics`, `--seed` and `--repeats` change the corpus sizes, seed and timed passes. `--json PATH` writes the full report, including every query kind.
