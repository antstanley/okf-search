# 08 — Performance and Accuracy Benchmark Harness

**Status:** Draft · **Date:** 2026-12-05 · **Owner:** Ant Stanley · **Scope:** okf-search

This companion specification defines the reproducible **Criterion performance benchmark harness** (`crates/bench`) and the deterministic **IR and attribution accuracy evaluation harness** targeting the real large OKF v0.2 corpus at `inkling-research-graph`. Hard functional correctness gates stay in [07-development.md](07-development.md); report shapes live in [`canonical-types.schema.json`](canonical-types.schema.json).

---

## Responsibilities

1. Measure parse, indexing, proportional sync, query, storage, and compressed single-file/sharded snapshot performance exclusively with **Criterion** (`criterion` 0.8+), reporting statistical estimates, confidence intervals, resource accounting, and explicit change verdicts.
2. Benchmark universal WASM loading and parallel sharded HTTP/2 hydration (`okf-search-wasm`) in Node.js and headless Chromium via Vite+ (`vp test` / Vitest Browser Mode).
3. Evaluate retrieval quality, multi-region evidence coverage, per-claim footnote attribution accuracy, duplicate-title disambiguation, and byte efficiency deterministically over `inkling-research-graph` with strict `dev` vs `held_out` query splits.
4. Compare revisions reproducibly without mutating the reference corpus or conflating Cargo build-cache artifacts with performance changes.

This harness does **not** own: ad-hoc `Instant::now()` timing probes, tuning OKF field weights on held-out queries, modifying files inside `inkling-research-graph`, or running LLM generation trials.

---

## Reference corpus: `inkling-research-graph`

All scale performance and accuracy runs target the real OKF v0.2 knowledge graph at `https://github.com/antstanley/inkling-research-graph` (local default `../inkling-research-graph`, overridable via `OKF_BENCH_CORPUS`).

### Observed baseline profile (pinned `main` revision `c8541d9d3765`)

| Dimension | Observed value | Why it stresses `okf-search` |
|---|---|---|
| Total `.md` files | 23,818 | Tests O(files) discovery, native table scaling, and hash-bucket sharding |
| Total raw Markdown bytes | 54,030,503 B (51.53 MiB) | Exercises compression ratio (`deflate` vs `lz4`), memory RSS, and Web transfer size |
| Largest single document | `index.md` — 2,513,475 B (2.40 MiB, 23,647 lines) | Validates 4 MiB default doc limit and 200,000 reserved-index link ceiling |
| Directory breakdown | `notes/web` (19,169), `notes/expanded` (4,608), `notes/papers` (20), `notes/quantization` (7), `notes/github` (6), `notes/article` (1), root + crawl/worker guides (7) | Real mix of dense curated essays, academic reviews with `#page=` footnotes, and large multi-chunk web notes |
| Structural edge cases | Duplicate titles (e.g., `W2792643794.md` vs `W2792643794-e609152ecb09.md`), external PDF `#page=` citations (`W2626778328.md`), 854-line / 169-chunk notes (`source-bbc76866b234f6fa.md`), custom frontmatter keys (`review_scope`, `source_sha256`, `reviewed_chunks`) | Exercises disambiguation, per-claim attribution, multi-region packing, and preserved extension metadata |

### Stratified scale subsets and corpus isolation

A deterministic selector builds read-only manifest lists over `inkling-research-graph` (always keeping root `index.md`, `notes/article/`, `notes/papers/`, `notes/quantization/`, `notes/github/`, plus seeded proportional draws from `notes/expanded/` and `notes/web/`):

- **`scale_100`** (100 docs), **`scale_1k`** (1,000 docs), **`scale_5k`** (5,000 docs), and **`full`** (all 23,818 docs).
- Read benchmarks open `OKF_BENCH_CORPUS` strictly read-only. Mutation/sync benchmarks stage the subset into a private `tempfile::tempdir()` directory (using reflink/CoW copies where supported) so the reference checkout is never modified.

---

## Criterion performance suites (`crates/bench/benches/`)

Every Rust benchmark target registers in `crates/bench/Cargo.toml` with `harness = false` and uses `criterion::Throughput` (`Bytes` or `Elements`), `std::hint::black_box`, and `BatchSize::PerIteration` where state resets are required.

| Suite (`--bench <name>`) | Groups and measured workloads | Resource counters recorded alongside Criterion |
|---|---|---|
| `parse` | Single curated paper (`pagedattention.md`), dense citation paper (`W2626778328.md`), 854-line web note (`source-bbc76866b234f6fa.md`), 2.40 MiB `index.md`, full 23,818-file corpus (`Throughput::Bytes`) | Parsed docs/s, MiB/s, peak parser allocations |
| `index_sync` | Clean `reindex` at `scale_100`/`1k`/`5k`/`full`; no-op `sync`; single-doc body edit (`notes/quantization/kivi.md`); high-fan-in target retitle (`notes/article/inkling-ikv.md`); add/delete doc; `MemoryIndex` + `KnowledgeIndex` `upsert_document`/`remove_document`; compaction after 16 commits | Decoded raw fact count (**must equal 0** for unrelated files on body edit), objects written, disk delta bytes |
| `search` | Cold first-ranked query (fresh open of `NativeStore`) vs warm resident query on `full` (23,818 docs): `lookup` (`entity_id`, `concept_key`, exact title, duplicate title, `resource`, prefix), `search` (`auto`, `terms`, `bm25f`, `identifiers`, `phrase`, `near`, `literal`, filtered `type`/`tags`), `relations` (1-hop, 2-hop), `read`, `status`, `diagnostics` | Postings examined, source opens/bytes, serialized payload bytes, peak RSS |
| `snapshot_sharded` | Single-file `OSNP` vs sharded `OSNM`/`OSNS` (`deflate` vs `lz4` vs `none`, with and without `source` text) at `scale_1k`/`5k`/`full`: export latency, full decode, Stage-1 `meta`-only load, parallel `regions` load, single-bucket on-demand `source` load, 1-doc edit shard-hash diff | Compressed bytes, compression ratio, shard count, changed buckets on 1-doc edit (**must equal 1**) |
| `storage_cli` | `NativeStore` open/reopen/status latency on `full` (23,818 docs), compaction peak transient disk vs steady-state disk, one-shot `okf-search --json` CLI invocation latency | Steady-state & peak disk bytes, CLI cold-start overhead |

### Paired WASM performance suite (`packages/okf-search-wasm/benches/`)

Executed via Vite+ (`vp bench` / Vitest Browser Mode against headless Chromium serving sharded `inkling-research-graph` exports over a local HTTP/2 fixture server):

- WASM binary cold instantiation (`initOkfSearch()`).
- Sharded parallel hydration on `scale_1k`, `scale_5k`, and `full` (23,818 docs): concurrency `1` vs `4` vs `6`; time to Stage-1 interactive (`meta`), time to Stage-2 full search (`regions`), and lazy single-bucket `source` fetch + excerpt verification latency.
- Warm in-Worker query latency (p50 / p95) and peak WASM linear memory bytes (`wasm.memory.buffer.byteLength`).

### Revision comparison protocol

To prevent Cargo incremental build-cache skew, every before/after Criterion comparison runs with **separate `CARGO_TARGET_DIR` paths** and a **shared `CRITERION_HOME`**:

```sh
export OKF_BENCH_CORPUS=../inkling-research-graph
export CRITERION_HOME=/tmp/okf-search-criterion

# Baseline revision (isolated workspace/worktree)
CARGO_TARGET_DIR=/tmp/okf-bench-base \
  cargo bench -p okf-search-bench --bench search -- --save-baseline before

# Candidate revision
CARGO_TARGET_DIR=/tmp/okf-bench-head \
  cargo bench -p okf-search-bench --bench search -- --baseline before
```

Multi-second full-corpus groups configure `sample_size(10)` and explicit `measurement_time(Duration::from_secs(30))`; sub-millisecond query groups use Criterion's default `sample_size(100)`. Reports always cite Criterion's confidence interval and change verdict (including "No change in performance detected" and regressions) and verify a known observable invariant moved before trusting a neutral verdict.

---

## Accuracy evaluation harness (`okf-eval`)

Accuracy is evaluated independently of timing by `crates/bench/src/bin/okf-eval.rs`, emitting a canonical `AccuracyRunReport` JSON document (`FamilyMetrics` overall and per `EvalFamily`, defined in [`canonical-types.schema.json`](canonical-types.schema.json)).

### Query suite and dev / held-out split (`fixtures/eval/inkling-queries.json`)

Every query case (`AccuracyQuery`) pins `corpus_revision`, `query_id`, `family` (`EvalFamily`), `split` (`EvalSplit`: `dev` 60% or `held_out` 40%, frozen before weight tuning), request payload, expected entity IDs / paths, required source spans, and expected joined `sources[].id` labels.

| Family | What it tests on `inkling-research-graph` | Ground-truth verification |
|---|---|---|
| `exact_nav` | Exact `concept_key`, exact title, `resource` URL lookup, and duplicate titles (`Deep Learning using Rectified Linear Units (ReLU)`) | Rank-1 exact hit; `ambiguous = true` returning both duplicate docs |
| `paraphrase_discovery` | Hand-authored natural-language questions on KV cache quantization, sparse paging, cartridge reuse, and attention serving (no copied descriptions) | Concept Hit@1/3/8, MRR@10, nDCG@10 |
| `section_and_evidence` | Specific claim lookup inside multi-chunk notes (`W2626778328.md`, `source-bbc76866b234f6fa.md`) | Required line-span recall + `attribution_complete == true` + exact `sources_table` join |
| `positional_literal` | `phrase`, `near`, and `literal` queries (`"10.49 million tokens"`, `"28.4 BLEU"`, `"-EROFS"`, `source_sha256` frontmatter strings) | Exact verified witness spans matching independent byte scan |
| `graph_and_attribution` | Outgoing/incoming `links_to` and `cites`, footnote joins across all 23,818 files, unresolved/external target states | Precision & recall against an independent parser-free corpus oracle |
| `negative_and_filtered` | Absent topics, restrictive `concept_types`/`tags_all` filters, and modified-on-disk excerpt withholding | Zero false positives; zero unverified excerpts delivered |

### Equal-budget ablation matrix

Every accuracy run evaluates a fixed set of arms at the identical 64 KiB `RESPONSE_BYTES_MAX` ceiling:

1. `auto` (default OKF metadata + body + `navigation_credit = true`, `relation_context = none`).
2. `metadata_only` (`ranking = metadata`), `body_only` (`ranking = body`), `bm25f` (`normalization = bm25f`), and `identifiers` (`analysis = identifiers`).
3. `no_nav_credit` (`navigation_credit = false`) — isolates the contribution of the 23,599-entry `index.md`.
4. `relation_links` / `relation_citations` / `relation_both` — tests whether graph enrichment earns its bytes inside the 64 KiB budget.
5. `literal_baseline` (`intent = literal`) — lower-bound reference baseline.

`okf-eval diff <baseline.json> <candidate.json>` compares every metric overall and per family, flagging any per-family regression rather than masking losses inside pooled averages. Numeric acceptance thresholds are frozen from the M0 baseline run on the `dev` split and evaluated once against the untouched `held_out` split before release.

---

## Implementation layout

```
crates/bench/
├── Cargo.toml                 criterion (dev-dep), okf-search, tempfile, serde_json
├── src/
│   ├── lib.rs                 Corpus loader (OKF_BENCH_CORPUS), stratified subset selector
│   ├── oracle.rs              Independent link/citation/literal oracle for accuracy checks
│   ├── metrics.rs             Hit@k, MRR@10, nDCG@10, attribution P/R, baseline diff
│   └── bin/okf-eval.rs        Deterministic accuracy CLI outputting AccuracyRunReport JSON
└── benches/
    ├── parse.rs               Criterion parse throughput over inkling-research-graph
    ├── index_sync.rs          Criterion reindex, incremental sync, upsert, compaction
    ├── search.rs              Criterion cold vs warm lookup/search/relations/read/status
    ├── snapshot_sharded.rs    Criterion OSNP vs sharded OSNM/OSNS deflate/lz4 benchmarks
    └── storage_cli.rs         Criterion native open/reopen and CLI one-shot benchmarks

fixtures/eval/
└── inkling-queries.json       Versioned dev/held-out ground-truth query suite (pinned c8541d9d3765)
```

---

## Assumptions and open questions

**Assumptions**

- `inkling-research-graph` is available locally at `../inkling-research-graph` (or via `OKF_BENCH_CORPUS`) for local developer runs and optional self-hosted/scheduled benchmark CI jobs.
- Criterion runs on a quiet host machine without concurrent heavy compilation to keep variance low.

**Decisions**

- *Real 23,818-document corpus over synthetic-only benchmarks.* **Anchor both Criterion performance and accuracy suites on `inkling-research-graph` (pinned at `c8541d9d3765`) with stratified `100`/`1k`/`5k`/`full` subsets.** Real OKF prose, 2.40 MiB indexes, duplicate titles, and multi-chunk `#page=` citations surface bottlenecks and relevance traps that synthetic generators miss.
- *Separate `crates/bench` workspace member.* **Host Criterion benches and the `okf-eval` accuracy runner in an unpublished `crates/bench` crate.** Keeps benchmark/oracle dependencies out of `okf-search`'s published crate while testing strictly through `okf-search`'s public library and CLI APIs.
- *Frozen dev/held-out query split.* **Partition `inkling-queries.json` into 60% `dev` and 40% `held_out` before tuning M0 seed weights.** Prevents overfitting field weights to the evaluation queries and preserves honest regression detection.

**Open questions**

- *CI benchmark execution cadence.* Should `inkling-research-graph` benchmarks run locally on demand plus a manual/scheduled GitHub Actions workflow (shallow-cloning `antstanley/inkling-research-graph` at the pinned commit) rather than on every PR to keep PR CI fast?
- *Numeric latency and accuracy floor freeze.* What exact p95 latency and Hit@1/MRR release floors should be locked in after M0 baseline measurements on `inkling-research-graph` complete?
