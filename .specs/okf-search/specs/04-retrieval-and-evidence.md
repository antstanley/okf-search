# 04 — Retrieval, Evidence Assembly, and Freshness

**Status:** Draft · **Date:** 2026-12-05 · **Owner:** Ant Stanley · **Scope:** okf-search

This page specifies the query surface, structured filtering, lexical and positional retrieval, evidence assembly, per-claim attribution joining, freshness posture, and serialized payload budgeting implemented in `okf-search-core`. All query requests and result envelopes are formally defined in [`canonical-types.schema.json`](canonical-types.schema.json).

---

## Responsibilities

1. Answer six typed operations (`lookup`, `search`, `relations`, `read`, `status`, `diagnostics`) over one pinned `IndexSnapshot`.
2. Enforce structured OKF filters consistently across candidate eligibility, navigation credit, relation expansion, and delivery.
3. Rank concepts and sections using Unicode-aware prose/identifier analysis, OKF-fielded metadata scoring, and source-region body scoring with explainable routing.
4. Assemble bounded, deduplicated, hash-verified source excerpts with heading/table/fence context and joined per-claim source citations inside a hard 64 KiB serialized payload budget.
5. Report index freshness, source verification, admission coverage, exact vs lower-bound counts, and every active truncation honestly.

This subsystem does **not** own: mutating the index during a query, inferring unauthored relationships, synthesizing prose summaries, or hiding stale or excluded sources.

---

## Typed query surface

| Operation | Purpose | Key inputs |
|---|---|---|
| `lookup` | Exact or prefix navigation without conceptual fallback | `by` (`LookupBy`: `entity_id`, `concept_key`, `path`, `title`, `resource`, `title_prefix`), `value`, `filters`, `limit` |
| `search` | Ranked concept/section discovery and positional/literal search | `query`, `intent` (`SearchIntent`: `auto`, `terms`, `phrase`, `near`, `literal`), `granularity` (`SearchGranularity`: `concept`, `section`), `filters`, `options` (`SearchOptions`), `detail` (`DetailLevel`), `limits` (`QueryLimits`) |
| `relations` | Bounded traversal over authored links, citations, containment, or field roles | `seed_id` (exact `EntityId`), `direction` (`TraversalDirection`: `out`, `in`, `both`), `kinds`, `field_roles`, `target_states`, `depth` (1..=4), `filters`, `limits` |
| `read` | Hash-verified original source slices for an exact entity or coordinate range | `target` (`ReadTarget`: `entity_id` or `(bundle_key, relative_path, line_span)`), `context_lines`, `max_bytes` |
| `status` | Generation identity, registered bundles, versions, counts, coverage, freshness | `freshness_mode`, `as_of` |
| `diagnostics` | Bounded conformance, metadata, and link/citation findings | `bundle_keys`, `severities`, `codes`, `limit` |

Navigation discipline:

- `lookup` misses return an empty result set, never a broadened conceptual search. Ambiguous `title` or `resource` lookups return every matching candidate (up to `limit`) with `ambiguous = true` so callers select an exact `EntityId`.
- `relations` requires an exact `EntityId` (never silently picks one entity on an ambiguous title).
- Punctuation in queries never activates regex mode.

---

## Structured filters

`QueryFilters` applies uniformly to `lookup`, `search`, and `relations`:

| Filter | Semantics |
|---|---|
| `bundle_keys` | Restrict to one or more registered `BundleKey` values |
| `path_glob` | Anchored POSIX glob over `relative_path` (`*` does not cross `/`, `**/` matches any depth) |
| `entity_kinds` | Subset of `concept`, `section`, `index`, `log`, `non_conformant`, `artifact` |
| `concept_types` | Case-sensitive exact match against open-vocabulary frontmatter `type` |
| `resource` | Exact match against frontmatter `resource` |
| `tags_any` / `tags_all` | Match concepts carrying at least one / all specified tag strings |
| `lifecycle_statuses` | Exact match against `lifecycle.status` (`stable` when absent) |
| `trust_tiers` | Subset of `unverified`, `human_reviewed`, `machine_confirmed`, `invalid` |
| `verification_valid` | Optional boolean matching `trust.verification_metadata_valid` |
| `staleness` | Subset of `fresh`, `stale`, `none`, `unknown` evaluated at request-pinned `as_of` |

Filter invariants:

- Sections inherit their owning concept's `concept_type`, `resource`, `tags`, `trust`, and `lifecycle` metadata for filtering; returned section items record `metadata_inherited = true`.
- Filters execute during candidate eligibility, navigation credit, and relation expansion — never as a post-top-k trim that shrinks results unexpectedly.
- `unknown` and `invalid` states are selectable explicitly and never satisfy `fresh`, `human_reviewed`, or `machine_confirmed` predicates.
- Default searches include `unverified`, `draft`, `deprecated`, and `stale` knowledge and label each item explicitly; exclusion requires caller filters.

---

## Query planning, analysis, and ranking

### Text analysis

Two complementary token streams derive from `graph-search`'s proven Unicode analyzer (`ANALYZER_VERSION = 1`):

- **Split terms:** Splits `camelCase`, `HTTPServer`, `snake_case`, and non-alphanumeric separators into Unicode-lowercased alphanumeric tokens. Removes a small English stopword list only from multiword `auto`/`terms` queries (single-word queries retain every token).
- **Whole lexemes (`identifiers`):** Splits on Unicode whitespace and ASCII punctuation other than `_`, preserving original Unicode spelling and combining sequences without confusable folding. Used by opt-in `analysis` (`AnalysisMode::Identifiers`) and by positional `phrase`/`near` matching.

### Search intents

| Intent | Execution route |
|---|---|
| `auto` | Checks exact `concept_key` / `title` / `EntityId` priority lane; runs multiword discovery over body + metadata channels (or single-token exact-priority fusion). |
| `terms` | Executes metadata and/or body inverted postings according to `ranking` (`RankingStrategy`: `auto`, `fusion`, `metadata`, `body`), `normalization` (`FieldNormalization`: `combined`, `bm25f`), and `term_match` (`TermMatch`: `any`, `all`, `at_least(n)`). |
| `phrase` | Prefilters candidates by whole-lexeme postings, then verifies ordered whole lexemes with at most `phrase_gap` intervening tokens (default 0, ceiling 4,096) against hash-verified source bytes across region windows. Preserves stopwords and repeated positions. |
| `near` | Prefilters by whole-lexeme postings, then verifies unordered whole lexemes within an inclusive window of `near_window` tokens (default 8, ceiling 4,096) against hash-verified source bytes. |
| `literal` | Exact authored substring scan (optional `ignore_case`) over complete raw document bytes including YAML frontmatter; never uses analyzed terms or regex. |

### OKF fielded scoring and grouping

- Metadata postings index seven distinct OKF fields with explicit initial M0 seed weights: `title` (`8.0`), `concept_key` (`6.0`), `resource` (`5.0`), `tags` (`4.0`), `description` (`3.0`), `heading_ancestry` (`3.0`), and `concept_type` (`2.0`). Scoring uses bounded BM25/BM25F with clipped IDF (`k1 = 1.2`, `b = 0.75`) and deterministic tie-breaking (`score desc`, `bundle_key asc`, `relative_path asc`, `byte_start asc`, `entity_id asc`). Weights are tuned only on the development split and frozen before held-out evaluation ([08-benchmark-and-evaluation.md](08-benchmark-and-evaluation.md)).
- **Granularity:** `concept` mode groups matches by owning concept (counting each concept once while retaining up to `MAX_REGIONS_PER_OWNER` = 4 complementary matching regions). `section` mode returns individual sections carrying their owning `concept_id`, `concept_title`, and `heading_ancestry`.
- **Navigation credit (explicit and ablatable):** When enabled (`navigation_credit = true`), a match on an `index.md` or `log.md` line containing exactly one resolved link to an eligible concept may credit that target concept. The matched `index.md`/`log.md` line is delivered as explicitly labeled `navigation_entry` evidence and never relabeled as text inside the target concept. Multi-link lines, broken/excluded targets, and historical `log.md` entries do not receive blind promotion.
- **Relation enrichment:** Configured independently via `relation_context` (`RelationContext`: `none` default, `links`, `citations`, `both`) under its own edge/byte allowance. Enrichment never alters lexical candidate scores; enriched neighbors (`SearchItem` with `connected = true`) are distinct from query matches, and returned edges preserve authored direction regardless of traversal direction.
- **Explainability:** Setting `explain = true` attaches a `RetrievalPlan` reporting effective intent, analyzed terms, executed `RetrievalRoute` steps, per-channel ranks (`metadata_rank`, `body_rank`, `exact`), navigation credit applied, and active truncations.

---

## Evidence assembly and 64 KiB payload fitting

```
  Candidate Pool (ranked, filtered)
          │
          ▼
  ┌──────────────────────────────────────────────────────┐
  │ 1. Reserve mandatory envelope, identities, provenance│
  │    trust/lifecycle/staleness, coverage, truncations  │
  └──────────────────────────┬───────────────────────────┘
                             ▼
  ┌──────────────────────────────────────────────────────┐
  │ 2. Capture & hash-verify source bytes (request-local)│
  │    Mismatch -> withhold excerpts (never substitute)  │
  └──────────────────────────┬───────────────────────────┘
                             ▼
  ┌──────────────────────────────────────────────────────┐
  │ 3. Pack excerpts by marginal utility / serialized B  │
  │    · Primary match + heading/table/fence context     │
  │    · Join [^id] markers -> shared sources table      │
  │    · Complementary distant regions (dedup overlap)   │
  │    · Optional relation enrichment (own allowance)    │
  └──────────────────────────┬───────────────────────────┘
                             ▼
  ┌──────────────────────────────────────────────────────┐
  │ 4. Exact compact-JSON fit <= RESPONSE_BYTES_MAX      │
  │    Prune unused shared table refs without renumbering│
  └──────────────────────────────────────────────────────┘
```

- **Detail levels and excerpts:** `DetailLevel::Compact` returns identity, metadata/trust/lifecycle summary, one bounded primary `Excerpt` (`ExcerptRole::Primary`), and joined sources; `DetailLevel::Evidence` (library default) adds labeled complementary excerpts (`ExcerptRole::Complementary`, `ExcerptRole::NavigationEntry`), heading/table/fence context, and optional relation context. Every result carries a `ResultContext` holding `StalenessReport`, `source_identities`, `sources_table`, and optional `shard_state` (`ShardLoadState` when operating on a progressively loaded sharded index).
- **Overlap deduplication:** Excerpts are deduplicated by `(bundle_key, relative_path, source_hash, line_span)` across primary and complementary snippets.
- **Per-claim attribution preservation:** Every `[^label]` footnote reference appearing inside a delivered excerpt triggers inclusion of its joined `SourceDeclaration` in the response-local `context.sources_table` map (keyed by local key `s1`, `s2`, …). If the declaration cannot fit inside the remaining byte budget, the excerpt sets `attribution_complete = false` and records a `bytes` truncation rather than delivering an apparently complete unsupported claim.
- **Reference-preserving trimming:** When compact-JSON serialization exceeds `RESPONSE_BYTES_MAX` (65,536 bytes), the fitter drops in strict reverse priority: optional relation enrichment, complementary excerpts, primary snippets (never detaching required source IDs of retained claims), tail items. After dropping items, unreferenced entries in `context.source_identities` and `context.sources_table` are pruned without renumbering surviving local keys. If mandatory envelope metadata alone exceeds the ceiling, the query returns `ErrorCode::ResultBudgetExceeded`.
- **Honest totals:** Every count uses `CountPrecision` (`exact(n)`, `at_least(n)`, `unknown`) so a work-truncated zero-hit search never masquerades as proof of absence.

---

## Freshness and source verification

- **Explicit maintenance default:** Search operations never implicitly run `sync` or mutate the store. Querying an unindexed store returns `ErrorCode::NotIndexed`.
- **Freshness modes (`FreshnessMode`):**
  - `metadata` (default for filesystem-backed native indexes): inspects bundle membership, file sizes, mtimes, and version headers under shared work limits; marks `freshness = metadata` (explicitly heuristic).
  - `content`: additionally hashes live bytes via BLAKE3 to detect same-size / restored-mtime edits; marks `freshness = content`.
  - `unchecked`: skips live filesystem walking (default for in-memory, WASM, and immutable-snapshot indexes); marks `freshness = unchecked`.
- **Excerpt hash verification:** Regardless of freshness mode, every excerpt read from an external `SourceProvider` is hashed once into a request-local `SourceCapture` cache and verified against `DocumentRecord.source_hash`. On mismatch, `SourceIdentity.verification` is set to `mismatch`, indexed excerpts for that document are withheld, and the path appears in `staleness.changed_paths`. If file metadata changes mid-request across two reads of the same path, the request fails closed with `ErrorCode::SourceMismatch`.

---

## Implementation layout

```
crates/core/src/
├── analyzer.rs        Unicode split + whole-lexeme tokenizer and query masks
├── metadata_index.rs  Keyed exact/prefix maps and OKF-fielded BM25/BM25F postings
├── body_index.rs      SourceRegion postings and per-owner complementary region selection
├── positional.rs      Ordered phrase, unordered near, and literal byte verifiers
├── filters.rs         Compiled QueryFilters + section metadata inheritance
├── planner.rs         Intent routing, navigation credit, relation enrichment, RetrievalPlan
├── evidence.rs        SourceCapture reuse, table/fence context, attribution join, dedup
├── payload.rs         Exact compact-JSON fitting and reference-preserving pruning
└── service.rs         QueryEngine implementing lookup, search, relations, read, status, diagnostics
```

---

## Assumptions and open questions

**Assumptions**

- All retrieval algorithms execute synchronously in-process over generation-pinned data structures without requiring an external search engine or SQL database.
- Compact UTF-8 JSON byte length (`serde_json::to_vec`) is the canonical response budget measure shared across Rust, CLI, and WASM surfaces.

**Decisions**

- *Relation enrichment off by default.* **Default `relation_context = none`.** Graph enrichment consumes bytes from the 64 KiB budget that often deliver higher value as matched source passages; callers opt into `links`, `citations`, or `both` explicitly and benchmark its benefit under equal budgets.
- *No live replacement overlays.* **Report dirty files and withhold mismatched excerpts rather than splicing live disk edits into indexed results.** Partial overlays risk joining live body text against stale frontmatter or stale citation edges; callers run `sync` or `upsert_document` and retry.
- *Response-local shared attribution tables.* **Deduplicate repeated `SourceDeclaration` records per response with stable local keys.** Concepts with many matching sections frequently cite the same standard or dataset; sharing declarations prevents redundant JSON bloat while trimming preserves every surviving reference.
- *Explicit M0 OKF field weights.* **Seed BM25/BM25F metadata weights at `title: 8`, `concept_key: 6`, `resource: 5`, `tags: 4`, `description: 3`, `heading_ancestry: 3`, `concept_type: 2`.** Concrete starting weights make M0 evaluation reproducible against `inkling-research-graph` before freezing tuned weights on held-out queries.
- *Full-document literal scan.* **Scan complete raw document bytes including YAML frontmatter in `intent = literal` by default.** Literal search promises exact authored-file substring matching without hiding frontmatter fields like `resource` URLs or `source_sha256` digests.

**Open questions**

- *Post-baseline weight tuning and body-only literal switch.* After measuring the M0 baseline on `inkling-research-graph` ([08-benchmark-and-evaluation.md](08-benchmark-and-evaluation.md)), do accuracy results require re-weighting metadata fields or adding an opt-in body-only flag to `intent = literal`?
