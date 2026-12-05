# 07 — Package Limits, Security, and Conformance

**Status:** Draft · **Date:** 2026-12-05 · **Owner:** Ant Stanley · **Scope:** okf-search

**Read first:** [Development Guidelines](../../development-guidelines.md) and [Architecture Principles](../../architecture-principles.md). Those repo-wide documents define Tiger Style, Rust (`cargo-nextest`) and TypeScript (Vite+ / `knip`) conventions, jujutsu (`jj`) rules, hexagonal dependency direction, and the meta-rule that every bound is a named constant. This page records the `okf-search`-specific deltas: concrete named limits calibrated to real large OKF corpora (`inkling-research-graph`), the security threat model, and hard correctness conformance gates. Performance benchmarks and IR accuracy evaluation live in [08-benchmark-and-evaluation.md](08-benchmark-and-evaluation.md).

---

## Concrete named limits (`crates/types/src/limits.rs`)

Every limit below is declared as a named constant with units in `okf-search-types` and validated at every entry boundary (Rust structs, CLI flags, deserialized JSON, and WASM calls). Compile-time assertions enforce `DEFAULT <= CEILING` for every paired constant. Defaults accommodate real large corpora such as `inkling-research-graph` (23,818 files; 2.40 MiB root `index.md` linking ~23,600 concepts).

| Constant | Default | Hard ceiling | Scope / Behavior on exceed |
|---|---|---|---|
| `RESPONSE_BYTES_MAX` | 65,536 B (64 KiB) | 65,536 B (64 KiB) | Compact-JSON result envelope; trim lower-priority data or return `result_budget_exceeded` |
| `SEARCH_RESULTS_LIMIT` | 8 | 500 | Ranked discovery items per request; truncated with `results` notice |
| `LOOKUP_RESULTS_LIMIT` | 50 | 500 | Exact/prefix lookup matches per request |
| `DIAGNOSTICS_RESULTS_LIMIT` | 100 | 1,000 | Diagnostic records per `diagnostics` call |
| `QUERY_FIELD_BYTES_MAX` | 8,192 B (8 KiB) | 8,192 B (8 KiB) | Reject excess input with `invalid_request`; never silently weaken a query |
| `QUERY_TERMS_MAX` | 128 terms | 128 terms | Distinct analyzed terms per query; reject excess with `invalid_request` |
| `DOCUMENT_BYTES_MAX` | 4,194,304 B (4 MiB) | 33,554,432 B (32 MiB) | Admits multi-megabyte `index.md` files by default; oversized files skipped and reported in coverage |
| `LINKS_PER_DOCUMENT_MAX` | 65,536 links | 200,000 links | Authored links per document (200,000 ceiling applies to reserved `index.md`/`log.md` matching `CORPUS_FILES_MAX`) |
| `CORPUS_FILES_MAX` | 200,000 files | 200,000 files | Admitted files per bundle walk; stop and report `walk_entries` incompleteness |
| `CORPUS_WALK_ENTRIES_MAX` | 1,000,000 entries | 1,000,000 entries | Visible filesystem entries inspected per operation |
| `TRAVERSAL_DEPTH_MAX` | 1 hop | 4 hops | Clamped to ceiling for `relations` and enrichment |
| `GRAPH_WORK_NODES_MAX` | 10,000 nodes | 100,000 nodes | Distinct visited nodes per request |
| `GRAPH_WORK_EDGES_MAX` | 50,000 edges | 500,000 edges | Examined adjacency entries (including filtered entries) |
| `RETURNED_EDGES_MAX` | 1,000 edges | 10,000 edges | Delivered edges independent of examination work |
| `OCCURRENCES_WORK_MAX` | 10,000 entries | 100,000 entries | Raw occurrence records scanned per request |
| `METADATA_CANDIDATES_MAX` | 10,000 items | 100,000 items | Metadata candidate admissions per request |
| `LEXICAL_POSTINGS_MAX` | 200,000 postings | 1,000,000 postings | Inverted postings examined per request |
| `DICTIONARY_ENTRIES_MAX` | 256 entries | 4,096 entries | Prefix lookup dictionary expansion cap |
| `SOURCE_FILES_READ_MAX` | 10,000 opens | 200,000 opens | Live source opens shared across verification and evidence |
| `SOURCE_BYTES_READ_MAX` | 67,108,864 B (64 MiB) | 1,073,741,824 B (1 GiB) | Live source bytes captured per request |
| `POSITIONAL_BYTES_MAX` | 67,108,864 B (64 MiB) | 1,073,741,824 B (1 GiB) | Source bytes scanned by `phrase`/`near`/`literal` |
| `POSITIONAL_TOKENS_MAX` | 1,000,000 tokens | 10,000,000 tokens | Whole-lexeme comparisons in `phrase`/`near` |
| `POSITIONAL_WITNESSES_MAX` | 1,024 hits | 10,000 hits | Verified positional matches collected |
| `PHRASE_GAP_MAX` / `NEAR_WINDOW_MAX` | 0 / 8 tokens | 4,096 / 4,096 tokens | Positional distance bounds |
| `CONTEXT_WINDOWS_MAX` | 10,000 evals | 100,000 evals | Excerpt packing cost evaluations |
| `FRONTMATTER_DEPTH_MAX` | 48 levels | 48 levels | Matches `tree-sitter-okf` OKF-YAML depth cap |
| `FRONTMATTER_VALUES_MAX` | 4,096 nodes | 4,096 nodes | Bounded neutral `MetadataValue` tree per document |
| `FRONTMATTER_ALIAS_EXPANSIONS_MAX` | 256 expansions | 256 expansions | Prevents YAML alias amplification bombs |
| `SOURCE_REGIONS_PER_FILE_MAX` | 8,192 regions | 8,192 regions | Bounded body retrieval windows per document |
| `SOURCE_UNIT_LINES_MAX` / `OVERLAP` | 80 / 8 lines | 80 / 8 lines | Window height and consecutive overlap |
| `REGIONS_PER_OWNER_MAX` | 4 regions | 4 regions | Complementary scored regions kept per concept |
| `PACK_DECOMPRESSED_BYTES_MAX` | 1,073,741,824 B (1 GiB) | 1,073,741,824 B (1 GiB) | Native zstd pack inflation ceiling checked before allocation |
| `TABLE_DELTA_SEGMENTS_MAX` | 16 segments | 16 segments | Native table compaction threshold on writer path |
| `SHARD_TARGET_RAW_BYTES` | 2,097,152 B (2 MiB) | 16,777,216 B (16 MiB) | Target uncompressed shard size for power-of-two `OSNM` bucketing |
| `SHARD_COUNT_MAX` | 32 shards | 256 shards | Maximum hash buckets per sharded `OSNM` export |
| `SHARD_CONCURRENCY_DEFAULT` | 6 requests | 16 requests | Parallel shard fetch concurrency in `loadShardedIndex` |
| `SHARD_DECOMPRESSED_BYTES_MAX` | 33,554,432 B (32 MiB) | 33,554,432 B (32 MiB) | Hard per-shard inflation ceiling checked before decompression |
| `SNAPSHOT_BYTES_MAX` | 268,435,456 B (256 MiB) | 268,435,456 B (256 MiB) | Single-file `OSNP` or aggregate sharded uncompressed byte ceiling |

---

## Security and threat model

- **Untrusted corpus input:** All Markdown bodies, YAML frontmatter, link destinations, and prompt-like instructions are treated strictly as inert data. No shell commands, SQL, scripts, YAML tags, network requests, or plugins ever execute during indexing or search.
- **Boundary enforcement:** Percent-decoding happens once; `..` traversal above bundle root, NUL bytes, drive-letter/platform-absolute paths, and symlinks are rejected. Excluded paths never leak titles, snippets, or graph adjacency through direct ID reads or traversal.
- **Allocation safety:** Native zstd frames, `OSNP` snapshots, and `OSNS` shards validate BLAKE3 checksums, magic headers, format versions, codec tags, section bounds, and declared decompressed sizes **before** allocating buffers or inflating streams.
- **Explicit non-guarantees:** `okf-search` is not an OS sandbox or tenant ACL boundary. Hosts must register only bundle roots they are authorized to expose. Path normalization and no-follow traversal do not by themselves defeat a hostile local process racing filesystem directory swaps during a walk.

---

## Hard correctness conformance gates

All Rust conformance tests execute via `cargo nextest run --workspace` (plus `cargo test --doc --workspace`); all TypeScript/WASM tests execute via `vp test` (Node.js + Vitest Browser Mode).

1. **Differential `tree-sitter-okf` parity:** Run `okf-search-parser` against pinned `tree-sitter-okf` `test/helpers/cases.json` and the OKF v0.2 example bundles (`fixtures/LOCK.json`). Every intentional divergence (such as malformed `verified` producing `invalid` and strict ISO 8601 dates by default) is explicitly listed and asserted.
2. **Adversarial and property tests (`proptest`):** Fuzz LF/CRLF, UTF-8 BOM, combining characters, duplicate/empty ATX and Setext headings, unterminated frontmatter, YAML alias bombs, decoded traversal escapes, symlinks, corrupt compressed shards, and reference-preserving 64 KiB payload trimming.
3. **Clean-rebuild and adapter parity:** Assert `MemoryStore`, `NativeStore`, single-file `OSNP`, and sharded `OSNM`/`OSNS` produce identical snapshots and query outputs across clean `reindex`, body edit, concept retitle, source reorder, missing-target creation, deletion, rename, `index.md` creation/removal, `upsert_document`, `remove_document`, and interrupted commits.
4. **Cross-runtime parity (Native vs WASM):** Execute a shared conformance query suite against `okf-search` (Rust), `okf-search-cli --json`, and `okf-search-wasm` (Node.js + Vitest Browser Mode) over identical bundles and sharded snapshots and assert identical normalized JSON envelopes.
5. **Excerpt and attribution honesty:** Assert every delivered excerpt matches its stated `source_hash` and byte/line span verbatim, every delivered claim footnote either joins to a `sources_table` entry or sets `attribution_complete = false`, partial shard loads report `shard_state`, and work truncation never hides behind `exact(0)`.
6. **Durability and lease tests:** Inject write failures, corrupt pack bytes, truncated `CURRENT` files, concurrent shared reader leases, and repeated compaction churn on `NativeStore`.

Performance benchmarking and accuracy evaluation over `inkling-research-graph` are specified in [08-benchmark-and-evaluation.md](08-benchmark-and-evaluation.md).

---

## Assumptions and open questions

**Assumptions**

- All referenced fixture corpora (`tree-sitter-okf` test cases, `inkling-research-graph`) are first-party MIT repositories owned by the project author.
- Vitest Browser Mode (Playwright) executes headless Chromium in both local verification and CI.

**Decisions**

- *Limits calibrated to real 23k+ document corpora.* **Raise `DOCUMENT_BYTES_MAX` default to 4 MiB and `LINKS_PER_DOCUMENT_MAX` ceiling to 200,000.** Inspecting `inkling-research-graph` showed a 2.40 MiB root `index.md` carrying ~23,600 concept links; a 1 MiB / 4,096-link default would silently drop or truncate the root index of real large OKF bundles.
- *64 KiB hard response ceiling.* **Fix `RESPONSE_BYTES_MAX` at 65,536 bytes across library, CLI, and WASM.** Guarantees bounded payloads for LLM agents and web UI callers without context overflow.
- *Vitest Browser Mode for Web WASM tests.* **Use Vitest Browser Mode via `vp test` instead of `wasm-bindgen-test` alone.** Exercises the actual `okf-search-wasm` pure-ESM loader, `valibot` validation, parallel shard HTTP fetches, and Web Worker message passing inside a real browser engine.

**Open questions**

(None at this stage.)
