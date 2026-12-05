# 01 — Domain Model

**Status:** Draft · **Date:** 2026-12-05 · **Owner:** Ant Stanley · **Scope:** okf-search

This page defines the entities `okf-search` indexes and queries, their opaque identifier scheme, their relationships, their orthogonal lifecycles, and the access patterns the storage layer must serve. Authoritative JSON representations live in [`canonical-types.schema.json`](canonical-types.schema.json), which references repo-wide primitives in [`.specs/canonical-types.schema.json`](../../canonical-types.schema.json).

---

## ID scheme

Public entity identifiers are opaque, collision-free, deterministic strings:

```
<prefix>_<32 lowercase hex chars>
```

The 32 hex characters are the first 128 bits of `BLAKE3(domain_tag || length_prefixed_fields)`, where every string field is encoded as `u32_le(byte_len) || utf8_bytes` and every integer field as `u64_le`. Length-prefixed hashing prevents delimiter collisions with arbitrary titles, path bytes, colons, or Unicode characters.

Case and Unicode normalization used during search never alters canonical IDs or conflates distinct paths.

| Prefix | Typed ID / Entity | Canonical hash inputs (`domain_tag`, fields) | Stability invariant |
|---|---|---|---|
| `doc_` | `DocumentId` (`DocumentRecord`) | `("okf:doc:v1", bundle_key, relative_path, document_kind)` | Stable while path and document kind stay unchanged; relocating the bundle root preserves `bundle_key` |
| `con_` | `ConceptId` (`Concept`) | `("okf:concept:v1", bundle_key, concept_key)` | Independent of `title`; retitling keeps the ID, moving or renaming the file changes it |
| `sec_` | `SectionId` (`Section`) | `("okf:section:v1", bundle_key, relative_path, heading_ancestry[], duplicate_ordinal)` | Stable while enclosing heading ancestry and duplicate count stay unchanged; inserting an earlier identical heading shifts ordinals |
| `src_` | `SourceDeclarationId` (`SourceDeclaration`) | `("okf:source:v1", bundle_key, relative_path, unique_id_or_ordinal)` | Uses `sources[].id` when unique in the document; falls back to declaration ordinal with a diagnostic on duplicates |
| `fn_` | `FootnoteDefinitionId` (`FootnoteDefinition`) | `("okf:fn:v1", bundle_key, relative_path, label, duplicate_ordinal)` | Identifies one Markdown footnote definition record independent of where it sits in the body |
| `occ_` | `OccurrenceId` (`ReferenceOccurrence`) | `("okf:occ:v1", bundle_key, relative_path, source_hash, byte_start, byte_end, kind)` | Unchanged document bytes retain occurrence IDs across target rebinding |
| `edg_` | `EdgeId` (`RelationEdge`) | `("okf:edge:v1", from_id, kind, field_role, target_key)` | Deduplicated directed relationship key aggregating one or more `ReferenceOccurrence` records |

Bundles themselves are identified by caller-assigned `BundleKey` strings (`^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$`). Concepts additionally expose their OKF §2 logical `concept_key` (bundle-relative path without the `.md` suffix, such as `metrics/gross-margin`) for direct navigation.

---

## Entities

### BundleRegistration

Caller-declared namespace owning one disjoint OKF document tree (either a filesystem directory or a virtual in-memory collection).

Carries:

- `bundle_key` — `BundleKey`; stable across filesystem moves and portable snapshots.
- `root_display` — optional redacted or caller-provided label (absolute host paths are omitted from portable responses unless explicitly requested).
- `okf_version` — optional string read from the bundle root's `index.md` frontmatter.
- `policy` — `AdmissionPolicy` governing hidden files, ignore files, optional `.markdown` extension, and per-bundle exclusions.

### DocumentRecord (`doc_`)

One admitted file within a registered bundle, anchored to the exact bytes captured during indexing.

Carries:

- `id` — `doc_` entity ID.
- `bundle_key` — owning `BundleKey`.
- `relative_path` — normalized `RelativePath` (POSIX separators, no leading `/`, no `..`).
- `kind` — `DocumentKind`: `concept`, `index`, `log`, `non_conformant`, or `artifact` (non-Markdown local file referenced as a target).
- `source_hash` — `ContentHash` (`blake3:<64hex>`) of the exact indexed bytes.
- `byte_len` — `Bytes` count of the indexed file.
- `line_count` — total display lines (one-based).
- `concept_id` — optional `con_` ID when `kind == concept`.
- `frontmatter` — optional `Frontmatter` record.
- `diagnostics` — bounded list of `Diagnostic` findings for this document.

### Concept (`con_`)

Primary OKF knowledge unit represented by any non-reserved Markdown document (`kind == concept`). Reserved `index.md` and `log.md` files never produce a `Concept`.

Carries:

- `id` — `con_` entity ID.
- `bundle_key` — owning `BundleKey`.
- `document_id` — owning `doc_` ID.
- `relative_path` — normalized `RelativePath`.
- `concept_key` — OKF §2 path-derived concept identifier (relative path without `.md`).
- `title` — authored frontmatter `title` when present and non-empty, else filename stem.
- `concept_type` — optional open-vocabulary `type` string from frontmatter.
- `description` — optional frontmatter `description`.
- `resource` — optional frontmatter `resource` string.
- `tags` — ordered deduplicated list of tag strings (never comma-joined).
- `trust` — `TrustSummary` (`declared_trust_tier`: `DeclaredTrustTier`, `verification_metadata_valid`, `verified_entries`: `VerifiedEntry[]`, `edited_after_verification`).
- `lifecycle` — `LifecycleSummary` (`status`, `generated_at`, `stale_after`, `stale_after_raw`, `staleness`: `ContentStaleness`).
- `computation` — optional `ComputationMetadata` (`runtime`, `parameters`, `computation`, `executor`, `attester`).
- `span` — `SourceSpan` covering the document.

### Section (`sec_`)

One Markdown heading and its owned body slice, nested hierarchically according to ATX or Setext heading depth.

Carries:

- `id` — `sec_` entity ID.
- `bundle_key`, `document_id`, `relative_path` — owning document coordinates.
- `parent_id` — enclosing `con_`, `doc_`, or parent `sec_` ID.
- `heading_level` — integer `1..=6`.
- `heading_text` — rendered inline heading text (formatting markers stripped, entities decoded).
- `heading_ancestry` — ordered list of ancestor heading strings from outermost to `heading_text`.
- `duplicate_ordinal` — zero-based ordinal distinguishing identical `heading_ancestry` within one document.
- `span` — `SourceSpan` of the section block from its heading through its last owned child.
- `heading_span` — `SourceSpan` of the heading line(s) alone.

### Frontmatter & MetadataValue

Structured frontmatter captured from the OKF-YAML subset without discarding unknown keys or forcing implicit YAML scalar typing.

- `Frontmatter` carries `present`, `closed`, `has_unsupported`, `partial_coverage`, `span`, `raw_fields` (bounded map of key → `MetadataValue`), and `duplicate_keys` (`DuplicateKeyRecord[]` with paths and spans).
- `MetadataValue` is a tagged union: `null`, `string(String)`, `list(Vec<MetadataValue>)`, or `map(Vec<(String, MetadataValue)>)`, accompanied by its `SourceSpan`.

### SourceDeclaration (`src_`)

One entry from a document's `sources[]` frontmatter list, retained regardless of whether its `resource` names a local path, an external URI, or a population/scope descriptor.

Carries:

- `id` — `src_` entity ID.
- `document_id` — owning `doc_` ID.
- `source_id` — optional authored `sources[].id` string.
- `declaration_ordinal` — zero-based position in `sources[]`.
- `duplicate_id` — boolean flagging when multiple entries share `source_id`.
- `resource` — raw authored `resource` string (preserved verbatim).
- `resource_kind` — `ResourceKind` (`local_path`, `external_uri`, `scope_descriptor`, or `unclassified`).
- `title`, `author` — optional metadata strings.
- `usage_count` — optional parsed non-negative integer alongside raw string when unparseable.
- `modified_at`, `usage_window` — optional temporal attribution fields.
- `resolved_target` — optional `TargetResolution` when `resource_kind == local_path`.
- `span` — `SourceSpan` of the source entry.

### FootnoteDefinition (`fn_`)

A Markdown footnote definition (`[^label]: ...`) stored as an independent record connected to every citing occurrence rather than grafted onto only the first section.

Carries: `id`, `document_id`, `label`, `span`, `matched_source_id` (optional `src_` ID when uniquely joined), and `outbound_occurrence_ids` (links authored inside the footnote body).

### ReferenceOccurrence (`occ_`) & RelationEdge (`edg_`)

Occurrences and aggregated edges stay strictly separate so repeated links or citations preserve every source coordinate while graph traversal operates on deduplicated adjacency.

- `ReferenceOccurrence` carries `id` (`OccurrenceId`), `document_id`, `owner_id` (innermost `sec_`, `con_`, `doc_`, or `fn_`), `source_hash`, `span`, `kind` (`OccurrenceKind`: `links_to`, `cites`, `field_ref`), optional `field_role` (`FieldRole`: `computation`, `executor`, `attester`, `source_resource`), `raw_destination`, `decoded_path`, optional `query`, optional `fragment`, optional `footnote_label`, and `resolution` (`TargetResolution` with `state`: `TargetState`, `method`: `ResolutionMethod`, optional `target_id`, optional `target_path`).
- `RelationEdge` carries `id` (`EdgeId`), `from_id`, `kind` (`RelationKind`: `contains`, `links_to`, `cites`, `field_ref`), optional `field_role`, `target_state`, optional `to_id`, `to_display` (resolved entity title/path when resolved, or raw authored destination string when unresolved), and `occurrence_count`.

### SourceRegion

One bounded, hash-anchored retrieval window partitioned along section, table, and code-fence boundaries. Carries `document_id`, `owner_id`, `source_hash`, `span`, `heading_ancestry`, optional `table_header_span`, optional `fence_info`, and analyzed term/lexeme line maps.

### Diagnostic & IndexGeneration

- `Diagnostic` carries `code`, `severity` (`DiagnosticSeverity`: `error`, `warning`, `info`), `document_id` (optional), `span` (optional), and `message`.
- `IndexGeneration` carries `generation_id`, `created_at`, `versions` (`VersionVector`), `bundles`, `counts` (`StoreCounts`), and `coverage` (`Coverage`).

---

## Relationships

```
BundleRegistration (1) ──────────< (*) DocumentRecord (doc_)
                                           │
                   ┌───────────────────────┼───────────────────────┬──────────────────────┐
                   │ (0..1)                │ (0..*)                │ (0..*)               │ (0..*)
                   ▼                       ▼                       ▼                      ▼
              Concept (con_)        Section (sec_)       SourceDeclaration (src_)  FootnoteDefinition (fn_)
                   │                 │         ▲                   ▲                      │
                   │ contains        │ contains│ (nested)          │ cites (by id)        │ cited_by
                   └────────►────────┘         └───────────────────┼──────────────────────┘
                                                                   │
                                        ReferenceOccurrence (occ_) ┘ (N:1 -> RelationEdge)
                                           │
                                           ▼ (resolved | missing | excluded | outside_bundle | ambiguous | external | directory)
                                      Target Entity (con_ | doc_ | src_ | Directory | Unresolved)
```

- Containment (`contains`) forms a strict tree rooted at `DocumentRecord` → `Concept` (for concept files) → `Section` → nested `Section`.
- `links_to`, `cites`, and `field_ref` edges are directed and may be cyclic, self-referential, or unresolved.

---

## Lifecycles and state machines

### Orthogonal knowledge metadata vs index freshness

Trust tier, content lifecycle, content staleness, and index freshness are four independent dimensions and never collapse into one flag.

```
Declared Trust Tier          Lifecycle Status          Content Staleness (at as_of)
───────────────────          ────────────────          ────────────────────────────
no `verified`   -> unverified   absent      -> stable     no `stale_after`  -> none
`human:*` actor -> human_reviewed  authored -> verbatim   as_of < date      -> fresh
valid nonhuman  -> machine_confirmed                      as_of >= date     -> stale
malformed/empty -> invalid                                unparseable date  -> unknown
```

### Index generation lifecycle

```
  [Empty] ──(reindex / commit)──► [Staging] ──(validate & checksum)──► [Committed (CURRENT)]
                                      │                                       │
                                  (failure)                             (reader open)
                                      ▼                                       ▼
                                 [Abandoned]                         [Pinned (leased)]
                                                                              │
                                                                 (superseded + lease released)
                                                                              ▼
                                                                         [Reclaimed]
```

- **Empty:** Newly opened store with no committed generation; queries return `not_indexed`.
- **Staging:** Writer constructs new records, postings, and tables without altering `CURRENT`. Failure abandons staging with zero effect on active readers.
- **Committed:** Atomic swap of `CURRENT` (native store) or root pointer (memory store).
- **Pinned:** Active readers hold a shared lease so concurrent writer compactions never delete referenced objects.
- **Reclaimed:** Superseded generations with no remaining leases are deleted along with unreferenced objects.

---

## Required query patterns

| Query | Access pattern |
|---|---|
| Exact entity lookup (`con_`, `doc_`, `sec_`, `src_`, `fn_`) | Keyed point lookup by opaque `EntityId` |
| Concept lookup by `(bundle_key, concept_key)`, relative path, exact title, or `resource` | Keyed secondary lookup tables (bundle-scoped + exact folded index) |
| Prefix title/concept navigation | Ordered B-tree dictionary range scan, bounded by `dictionary_entries` |
| Filtered ranked search (`terms`, `auto`) | Metadata postings + body-region postings intersected with compiled filter predicates |
| Positional and literal search (`phrase`, `near`, `literal`) | Candidate posting prefilter + verification against hash-verified captured source bytes |
| Outgoing / incoming relationships (`links_to`, `cites`, `field_ref`, `contains`) | Keyed adjacency tables bounded by hop, node, examined-edge, and returned-edge caps |
| Occurrence & citation inspection | File-keyed occurrence records and source-ID join tables |
| Proportional incremental sync | Reverse dependency tables mapping target paths and candidate prefixes to dependent source files |
| Cheap `status` and `diagnostics` | Precomputed generation summary and bounded diagnostics list without hydrating postings |

---

## Assumptions and open questions

**Assumptions**

- All OKF document paths are valid UTF-8 strings representable with POSIX `/` separators after normalization.
- 128-bit BLAKE3-truncated domain-separated hashes have negligible collision probability at the bounded corpus ceiling (200,000 files).

**Decisions**

- *Opaque entity IDs.* **Typed prefix plus 128-bit domain-separated BLAKE3 hex (`con_<32hex>`).** Delimiter concatenation (like `concept:Title>section:Heading`) breaks when titles or paths contain separators and couples concept identity to mutable titles; length-prefixed hashing guarantees uniqueness and keeps concept IDs invariant across title edits.
- *Separate occurrences and edges.* **Store `ReferenceOccurrence` per syntax site and aggregate `RelationEdge` for traversal.** Deduping at extraction time loses repeated citation spans and footnote join provenance; keeping both lets graph traversal stay compact while evidence assembly proves exact claim locations.
- *Preserved non-local sources.* **Model external URIs and scope descriptors as first-class `SourceDeclaration` entities.** Dropping non-path sources breaks per-claim footnote joins for web standards, academic PDF page links, and dataset scopes.
- *Section ID stability.* **Derive `SectionId` from `(bundle_key, relative_path, heading_ancestry, duplicate_ordinal)` without custom slug overrides.** Deterministic ancestry hashing avoids authoring extra anchor syntax in OKF documents while disambiguating repeated headings.
- *Unresolved edge display.* **Echo the raw authored destination in `RelationEdge.to_display` for unresolved targets while keeping the normalized path on `ReferenceOccurrence.decoded_path`.** Preserving the authored string lets callers inspect exact broken link spellings while still exposing normalized resolution attempts on individual occurrences.

**Open questions**

(None at this stage.)
