# 07 — Package Limits, Security, and Verification

**Status:** Draft · **Date:** 2026-12-05 · **Owner:** Ant Stanley · **Scope:** okf-search

**Read first:** [Development Guidelines](../../development-guidelines.md) and [Architecture Principles](../../architecture-principles.md). Those repo-wide documents define Tiger Style, Rust and TypeScript conventions, jujutsu (`jj`) rules, hexagonal dependency direction, and the meta-rule that every bound is a named constant. This page records only the `okf-search`-specific deltas: concrete limit constants, the filesystem/untrusted-input threat model, conformance fixtures, quality evaluation, and Criterion benchmarking gates.

---

## Concrete named limits (`crates/types/src/limits.rs`)

Every limit below is declared as a named constant with units in `okf-search-types` and validated at every entry boundary (Rust direct structs, CLI flags, deserialized JSON, and WASM calls). Compile-time assertions enforce `DEFAULT <= CEILING` for every paired constant.

| Constant | Default | Hard ceiling | Scope / Behavior on exceed |
|---|---|---|---|
| `RESPONSE_BYTES_MAX` | 65,536 B (64 KiB) | 65,536 B (64 KiB) | Compact-JSON result envelope; trim lower-priority data or return `result_budget_exceeded` |
| `SEARCH_RESULTS_LIMIT` | 8 | 500 | Ranked discovery items per request; clamped or truncated with `results` notice |
| `LOOKUP_RESULTS_LIMIT` | 50 | 500 | Exact/prefix lookup matches per request |
| `DIAGNOSTICS_RESULTS_LIMIT` | 100 | 1,000 | Diagnostic records per `diagnostics` call |
| `QUERY_FIELD_BYTES_MAX` | 8,192 B (8 KiB) | 8,192 B (8 KiB) | Reject excess input with `invalid_request`; never silently weaken a query |
| `QUERY_TERMS_MAX` | 128 terms | 128 terms | Distinct analyzed terms per query; reject excess with `invalid_request` |
| `DOCUMENT_BYTES_MAX` | 1,048,576 B (1 MiB) | 16,777,216 B (16 MiB) | Configurable per policy up to ceiling; oversized files skipped and reported in coverage |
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
| `FRONTMATTER_ALIAS_EXPANSIONS_MAX` | 256 expansions | 256 expansions | Prevents YAML billion-laughs alias amplification |
| `SOURCE_REGIONS_PER_FILE_MAX` | 8,192 regions | 8,192 regions | Bounded body retrieval windows per document |
| `SOURCE_UNIT_LINES_MAX` / `OVERLAP` | 80 / 8 lines | 80 / 8 lines | Window height and consecutive overlap |
| `REGIONS_PER_OWNER_MAX` | 4 regions | 4 regions | Complementary scored regions kept per concept |
| `PACK_DECOMPRESSED_BYTES_MAX` | 1,073,741,824 B (1 GiB) | 1,073,741,824 B (1 GiB) | Native zstd pack inflation ceiling checked before allocation |
| `TABLE_DELTA_SEGMENTS_MAX` | 16 segments | 16 segments | Compaction threshold on writer path |
| `SNAPSHOT_BYTES_MAX` | 268,435,456 B (256 MiB) native / 67,108,864 B (64 MiB) WASM | 268,435,456 B | Portable `OSNP` snapshot import/export ceiling |

---

## Security and threat model

- **Untrusted corpus input:** All Markdown bodies, YAML frontmatter, link destinations, and prompt-like instructions are treated strictly as inert data. No shell commands, SQL, scripts, YAML tags, network requests, or plugins ever execute during indexing or search.
- **Boundary enforcement:** Percent-decoding happens once; `..` traversal above bundle root, NUL bytes, drive-letter/platform-absolute paths, and symlinks are rejected. Excluded paths never leak titles, snippets, or graph adjacency through direct ID reads or traversal.
- **Allocation safety:** Native zstd frames and portable `OSNP` snapshots validate BLAKE3 checksums, magic headers, format versions, section bounds, and decompressed/decoded sizes before allocating buffers.
- **Explicit non-guarantees:** `okf-search` is not an OS sandbox or tenant ACL boundary. Hosts must register only bundle roots they are authorized to expose. Path normalization and no-follow traversal do not by themselves defeat a hostile local process racing filesystem directory swaps during a walk.

---

## Verification and acceptance gates

### Hard correctness gates

1. **Differential `tree-sitter-okf` parity:** Run `okf-search-parser` against pinned `tree-sitter-okf` `test/helpers/cases.json` and the four official OKF v0.2 example bundles (`fixtures/LOCK.json` records upstream commit and SHA-256). Every intentional divergence (such as malformed `verified` producing `invalid` instead of `unverified`/`machine_confirmed`) is explicitly listed and asserted in the fixture runner.
2. **Adversarial and property tests (`proptest`):** Fuzz LF/CRLF, UTF-8 BOM, combining characters, duplicate/empty ATX and Setext headings, unterminated frontmatter, YAML alias bombs, decoded traversal escapes, symlinks, and reference-preserving 64 KiB payload trimming.
3. **Clean-rebuild and adapter parity:** Assert `MemoryStore`, `NativeStore`, and `OSNP` snapshot import produce identical snapshots and query outputs across clean `reindex`, body edit, concept retitle, source reorder, missing-target creation, deletion, rename, `index.md` creation/removal, `upsert_document`, `remove_document`, and interrupted commits.
4. **Cross-runtime parity (Native vs WASM):** Execute a shared conformance query suite against `okf-search` (Rust), `okf-search-cli --json`, and `packages/okf-search` (Node.js + Web loader) over identical bundles and `OSNP` snapshots and assert identical normalized JSON envelopes.
5. **Excerpt and attribution honesty:** Assert every delivered excerpt matches its stated `source_hash` and byte/line span verbatim, every delivered claim footnote either joins to a `sources_table` entry or sets `attribution_complete = false`, and work truncation never hides behind an `exact(0)` total.
6. **Durability and lease tests:** Inject write failures, corrupt pack bytes, truncated `CURRENT` files, concurrent shared reader leases, and repeated compaction churn on `NativeStore`.

### Quality evaluation gates (distinct from correctness)

- Maintain a frozen multi-bundle evaluation corpus spanning curated business concepts, external-source-heavy research, repeated headings/schemas, computation contracts, and a synthetic scale bundle, with pinned commits, admission policies, and licenses.
- Query sets include hand-authored paraphrases and adversarial near-matches, split into development and held-out bundles before tuning OKF field weights.
- Measure Hit@1/3/8, MRR, required-document and complete-region coverage, claim-attribution accuracy, exact/prefix/resource/tag navigation, unresolved-target honesty, duplicate excerpt bytes, and bytes needed for sufficient evidence.
- Compare equal-budget runs against `graph-search`'s OKF mode, a literal baseline, and metadata-only / body-only / relation-context ablations. Freeze numeric acceptance thresholds after M0 baselines and report per-bundle regressions without hiding them in pooled averages.

### Criterion performance gates

- All latency and throughput measurements use **Criterion** (`cargo bench -p okf-search --bench <suite>`) with isolated `CARGO_TARGET_DIR` directories per revision and shared `CRITERION_HOME`, matching the global benchmarking rule.
- Five benchmark suites: `parse`, `index_sync` (reindex, no-op sync, body edit, retitle, high-fan-in target edit, deletion, compaction), `search` (cold first-ranked vs resident; lookup, terms, phrase, near, literal, relations), `snapshot` (export/import with and without source text), and `storage` (native open/status/reopen).
- Evaluate at 100, 1,000, and 10,000 concepts, recording disk bytes, peak transient space, decoded fact counts (zero unchanged raw facts decoded on a one-file body edit), and CLI one-shot startup. Numeric latency and RSS targets remain uncommitted until M0 baselines are measured.

---

## Assumptions and open questions

**Assumptions**

- The pinned OKF example bundles (Apache-2.0) and `tree-sitter-okf` helper test cases (MIT) can be mirrored into `fixtures/` with SHA-256 lock files and attribution notices.
- `wasm-bindgen-test` or Playwright headless browser tests can execute `packages/okf-search` in a real WebAssembly browser environment during verification.

**Decisions**

- *64 KiB hard response ceiling.* **Fix `RESPONSE_BYTES_MAX` at 65,536 bytes across library, CLI, and WASM.** Carried forward from `graph-search` so LLM agents and UI callers receive deterministic bounded payloads without context overflow.
- *Differential oracle over `tree-sitter-okf` fixtures.* **Pin `tree-sitter-okf`'s shared fixture suite as an automated gate for `okf-search-parser`.** Testing the pure-Rust parser against the reference grammar's own test cases catches subtle YAML folding, escape, and conformance edge cases without coupling runtime builds to C.
- *Uncommitted numeric SLAs before measurement.* **Freeze quality and latency thresholds only after running M0 Criterion and evaluation baselines.** Copying code-corpus timings from `graph-search` onto OKF prose corpora would produce arbitrary targets.

**Open questions**

- *Browser test harness.* Should Web WASM integration tests run via `vitest` browser mode (Playwright) or `wasm-bindgen-test --headless --chrome` in CI?
- *Evaluation corpus storage.* Should the 10,000-concept synthetic scale fixture be generated deterministically by a seeded Rust generator in `benches/` rather than committed as raw Markdown files?
