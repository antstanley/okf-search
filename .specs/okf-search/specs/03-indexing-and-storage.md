# 03 — Indexing, Mutation, and Storage

**Status:** Draft · **Date:** 2026-12-05 · **Owner:** Ant Stanley · **Scope:** okf-search

This page specifies how `okf-search` builds, updates, mutates, persists, and snapshots OKF indexes. It defines the storage and source ports in `okf-search-core`, the incremental dependency-repair projector, the direct document mutation API, the native persistent generation store (`okf-search-store`), the in-memory store (`MemoryStore`), and the portable binary snapshot format (`OSNP`) shared across Rust, CLI, Node.js, and Web WASM.

---

## Responsibilities

1. Register explicit, non-overlapping OKF bundles identified by stable caller `BundleKey` namespaces.
2. Ingest documents either by walking local filesystems (`reindex` / `sync`) or through direct programmatic mutations (`upsert_document`, `remove_document`, `replace_bundle`), routing both through one projector.
3. Perform proportional incremental repair using per-document positive and negative dependencies so unchanged documents are neither reparsed nor decoded unless their resolved targets change.
4. Persist immutable, checksum-verified generations atomically on disk with reader leases and safe reclamation.
5. Export and import self-contained portable binary snapshots (`Uint8Array` / `&[u8]`) across Native, CLI, Node.js, and Web runtimes.

This subsystem does **not** own: modifying source files inside registered bundles, running background file watchers, silent schema migrations across incompatible store versions, or network replication.

---

## Ports

All storage and input traits live in `okf-search-core` with zero OS or vendor types in their signatures.

```rust
pub trait SourceProvider: Send + Sync {
    fn enumerate_bundle(
        &self,
        bundle: &BundleKey,
        policy: &AdmissionPolicy,
        budget: &mut WorkBudget,
    ) -> Result<EnumeratedBundle, CoreError>;

    fn read_bytes_bounded(
        &self,
        bundle: &BundleKey,
        path: &RelativePath,
        max_bytes: u64,
        budget: &mut WorkBudget,
    ) -> Result<SourceRead, CoreError>;

    fn stat_file(
        &self,
        bundle: &BundleKey,
        path: &RelativePath,
    ) -> Result<Option<FileStat>, CoreError>;
}

pub trait IndexStore: Send {
    fn generation(&self) -> Result<Option<GenerationId>, CoreError>;
    fn manifest_header(&self) -> Result<Option<IndexManifestHeader>, CoreError>;
    fn snapshot(&self) -> Result<Box<dyn IndexSnapshot + '_>, CoreError>;
    fn dependency_index(&self) -> Result<Option<&dyn DependencyLookup>, CoreError>;
    fn extraction_facts(
        &self,
        keys: &BTreeSet<DocumentKey>,
    ) -> Result<BTreeMap<DocumentKey, Arc<DocumentFacts>>, CoreError>;
    fn publish(&mut self, batch: WriteBatch) -> Result<PublishOutcome, CoreError>;
    fn publish_retaining(
        &mut self,
        batch: WriteBatch,
        retention: &FactRetention,
    ) -> Result<PublishOutcome, CoreError>;
}
```

- `IndexSnapshot` exposes O(1) generation metadata (`counts`, `coverage`, `versions`, `diagnostics_summary`), keyed lookups (`entity_by_id`, `concept_by_key`, `entities_by_title`, `entities_by_resource`, `documents_in_bundle`, `edges_bounded`, `occurrences_for_document`, `stored_source_text`), and lazy generation-cached `MetadataIndex` and `BodyIndex` handles.
- A snapshot taken before a `publish` never observes that batch's mutations.
- `Clock` provides `now_utc(&self) -> Timestamp` so staleness checks and generation timestamps stay deterministic in tests and WASM.

---

## Indexing and mutation pipeline

```
  Filesystem (reindex / sync)           Direct Mutation (upsert / remove / replace)
             │                                           │
             ▼                                           ▼
     Enumerate & Admit                           Validate BundleKey &
     (policy, no-symlink,                        RelativePath & UTF-8
      store-dir exclusion)                               │
             │                                           │
             └─────────────────────┬─────────────────────┘
                                   ▼
                     Capture Bytes & BLAKE3 Hash
                                   │
                    ┌──────────────┴──────────────┐
               (unchanged)                     (changed)
                    │                             │
                    ▼                             ▼
           Check DependencyLookup        DocumentParser::parse
          ┌─────────┴─────────┐          (pure-Rust OKF parser)
     (unaffected)         (affected)              │
          │                   │                   │
    Retain record      Load raw facts             │
     by reference       (no reparse)              │
          │                   └─────────┬─────────┘
          │                             ▼
          │                    LinkResolver::resolve
          │                   & DependencyRecord build
          │                             │
          └──────────────┬──────────────┘
                         ▼
         Build/Update Keyed Tables, Counts & Postings
                         │
                         ▼
         Validate Invariants & Atomic Generation Publish
```

### Explicit bundle registration and admission

- Duplicate `bundle_key` values and overlapping canonical filesystem roots are rejected at open/register time (`invalid_config`).
- Bundles need not contain `index.md`, frontmatter markers, or `.git`/`.jj` directories. Root `index.md` `okf_version` is recorded; unknown versions emit a diagnostic and continue best-effort.
- Admitted files: regular UTF-8 `.md` files (plus `.markdown` only when explicitly enabled in `AdmissionPolicy`), bounded by `DOCUMENT_BYTES_MAX` and `CORPUS_FILES_MAX`. The store's own directory (including custom in-tree paths and canonical aliases) is unconditionally excluded.
- Non-Markdown local files inside a bundle are cataloged as lightweight `DocumentKind::Artifact` entries (path + metadata) so local links and citations can resolve to them without parsing or full-text indexing their contents.
- Incomplete filesystem enumeration (permission error or `CORPUS_WALK_ENTRIES_MAX`) records coverage incompleteness and never treats unread subtrees as deleted files.

### Direct index mutation API

Every index surface (Rust crate, CLI import, WASM) supports creating and modifying an index without a filesystem directory:

- `register_bundle(registration)` / `unregister_bundle(bundle_key)` — adds or removes a bundle namespace and all its derived facts.
- `upsert_document(bundle_key, relative_path, utf8_bytes)` — parses, resolves, updates affected dependents via the dependency graph, and stages/commits a new generation.
- `remove_document(bundle_key, relative_path)` — deletes the document's entities, marks incoming dependents' edges unresolved, and commits.
- `upsert_artifact(bundle_key, relative_path)` / `remove_artifact(bundle_key, relative_path)` — registers or removes non-Markdown link targets in virtual/WASM bundles.
- `batch` / `write_transaction` — applies multiple `upsert`/`remove` operations in one atomic generation commit so multi-file edits pay resolution and publication once.
- `replace_bundle(bundle_key, documents)` — replaces one bundle's complete document set atomically.

### Proportional incremental repair

Each indexed document produces a compact `DependencyRecord`:

- **Positive targets:** normalized bundle paths to which its `links_to`, `cites`, and `field_ref` occurrences resolved.
- **Negative candidate paths:** every higher-precedence candidate path checked while resolving missing or extensionless targets (for example, `foo`, `foo.md`, `foo/index.md`, plus bundle-root fallback candidates), so creating a new file or shadowing target triggers exact dependent rebinding.
- **Directory index dependencies:** `<dir>/index.md` paths whose creation or deletion changes directory-target resolution or navigation credit.

Invariants:

- A body-only edit that preserves a concept's `concept_key`, `title`, and existence decodes zero unrelated raw extraction facts.
- Retitling a concept updates display names on direct incoming references without changing `con_` ID or transitively reparsing documents two hops away.
- Every incremental `sync`, `upsert`, or `remove` produces results identical to a clean `reindex` of the same bundle state.

---

## Storage adapters

### Native persistent generation store (`okf-search-store`)

Focused extraction of `graph-search`'s format-15 architecture tailored strictly to OKF records:

```
<store_dir>/
├── CURRENT                          Atomic JSON pointer (format, generation_id, artifact hashes)
├── lock                             Exclusive writer lock file
├── objects/                         Store-wide content-addressed zstd-compressed OSR1 packs
│   ├── shards/<blake3>              Per-document entities, sections, occurrences, edges
│   ├── sources/<blake3>             Per-document SourceRegion windows & optional retained text
│   ├── facts/<blake3>               Cached DocumentFacts for rebinding without reparsing
│   ├── deps/<blake3>                Per-document DependencyRecord packs
│   └── segments/<blake3>            Immutable keyed base/delta posting segments
└── generations/
    └── g-<epoch>-<pid>-<seq>/
        ├── lease                    Shared flock held by active readers; exclusive by reclaimer
        ├── summary.json             Exact StoreCounts, Coverage, VersionVector, DiagnosticSummary
        ├── manifest.json            Compact manifest header (file stats, hashes, bundle registrations)
        ├── tables.json              Segment list per keyed table (ID, key, title, resource, tags, deps)
        └── objects.json             Complete list of live objects referenced by this generation
```

- **Lazy verification:** Opening a generation verifies `CURRENT`, acquires the shared `lease` flock, and verifies `summary.json` and `manifest.json` against their committed BLAKE3 hashes. Packs and segments verify their BLAKE3 content hashes lazily on first read before decompression or decoding.
- **Atomic commit & crash safety:** All new objects, tables, and generation metadata are written and flushed (`fsync`) with a directory barrier before renaming `CURRENT.tmp` → `CURRENT`, followed by flushing the store root directory. Preparation failure leaves `CURRENT` untouched. If the rename succeeded but durability confirmation failed, the writer returns `indeterminate_commit` and disables the handle until reopened.
- **Compaction and reclamation:** Performed only under the exclusive writer lock when delta segment counts exceed `TABLE_DELTA_SEGMENTS_MAX` (16). Reclamation deletes retired generation directories only after acquiring an exclusive lock on their `lease` file (preserving `current`, `previous`, and all active readers), then sweeps unreferenced files from `objects/`. Read-only opens never compact, reclaim, or create files.

### In-memory store (`MemoryStore` in `okf-search-core`)

Pure-Rust store holding immutable `Arc`-shared generation snapshots in memory. Always retains source text for hash-verified reads/excerpts when no filesystem `SourceProvider` is attached. Serves two roles:

1. **Conformance oracle:** Every storage and incremental-repair test runs against both `MemoryStore` and `NativeStore` and asserts identical query answers.
2. **WASM runtime store:** Powers `okf-search-wasm` in Node.js and Web browsers with zero OS dependencies.

### Portable binary snapshot (`OSNP` v1 in `okf-search-core`)

A single deterministic byte buffer (`Vec<u8>` in Rust, `Uint8Array` in JS/WASM) enabling index persistence in browsers (IndexedDB/OPFS/HTTP fetch), Node.js, and prebuilt CLI handoff:

```
┌──────────────────────────────────────────────────────────────────────┐
│ Header (16 bytes): magic "OKFSNP01" | format_ver u32 | flags u32     │
├──────────────────────────────────────────────────────────────────────┤
│ Section Directory: count u32 + [section_id u16, offset u64, len u64] │
├──────────────────────────────────────────────────────────────────────┤
│ 0x01 Metadata     VersionVector, BundleRegistration[], Summary       │
│ 0x02 Documents    DocumentRecord[], Frontmatter[], Diagnostic[]      │
│ 0x03 Graph        Concept[], Section[], Source[], Footnote[], Edges  │
│ 0x04 Occurrences  ReferenceOccurrence[], DependencyRecord[]          │
│ 0x05 Regions      SourceRegion[] (term/lexeme line maps, spans)      │
│ 0x06 SourceText   Optional raw UTF-8 document bytes (flags bit 0)    │
├──────────────────────────────────────────────────────────────────────┤
│ Trailer (32 bytes): BLAKE3 digest over bytes [0 .. len - 32]         │
└──────────────────────────────────────────────────────────────────────┘
```

- **Self-contained mode (`flags & 1`):** Embeds raw UTF-8 source text for every indexed document (default for WASM and `export --include-source`) so a browser loading only the snapshot can answer `phrase`, `near`, `literal`, `read`, and hash-verified excerpts without fetching individual `.md` files.
- **Compact mode (`flags & 1 == 0`):** Omits raw source bytes; the host supplies a `SourceProvider` for `read`/excerpts, while `lookup`, `terms`, `relations`, `status`, and `diagnostics` run directly from the snapshot.
- **Defensive decode:** Verifies minimum length, magic bytes, `format_version`, trailing BLAKE3 checksum, section bounds, non-overlapping offsets, and `SNAPSHOT_BYTES_MAX` / record count ceilings before allocating collections. Invalid bytes return `corrupt_snapshot`; unsupported versions return `incompatible_index`.
- **Incremental continuity:** Importing a snapshot hydrates `DependencyRecord` and `DocumentFacts` tables so subsequent `upsert_document` / `remove_document` calls incrementally update the imported index without rebuilding untouched documents.

---

## Independent versioning

Persisted generations and snapshots record a `VersionVector`:

| Field | Invalidates persisted store/snapshot? | Meaning |
|---|---|---|
| `okf_profile` | Yes | OKF specification profile version (`"0.2"`) |
| `parser_extraction` | Yes | `okf-search-parser` syntax/extraction version |
| `metadata_policy` | Yes | Trust, lifecycle, and OKF-YAML interpretation rules |
| `analyzer_chunker` | Yes | Tokenization, Unicode table version tuple, region chunking |
| `store_format` | Yes (native) | On-disk generation layout & `OSR1` binary codec version |
| `snapshot_format` | Yes (snapshot) | `OSNP` portable binary format version |
| `ranker_policy` | No (runtime-only) | Query-time scoring/routing/packing revision |
| `wire_schema` | No (runtime-only) | Serialized JSON result contract version |

Incompatible persisted indexes return `incompatible_index` and require explicit `reindex` or re-export.

---

## Implementation layout

```
crates/core/src/
├── ports.rs           SourceProvider, IndexStore, IndexSnapshot, Clock traits
├── projector.rs       Shared pipeline for reindex, sync, and direct mutations
├── dependencies.rs    DependencyRecord, positive/negative invalidation graph
├── memory_store.rs    Pure-Rust MemoryStore oracle and WASM runtime store
└── snapshot.rs        OSNP v1 deterministic encoder, verifier, and decoder

crates/store/src/
├── lib.rs             NativeStore + FsSourceProvider exports
├── generation.rs      CURRENT pointer, leases, atomic commit, reclamation
├── packs.rs           Content-addressed zstd OSR1 packs and checksum reads
├── tables.rs          Keyed base/delta posting segments and compaction
├── durable.rs         Platform flush / directory barriers (rustix on Apple/Unix)
└── walk.rs            No-symlink bundle walker with admission policy enforcement
```

---

## Assumptions and open questions

**Assumptions**

- Native platforms support advisory file locking (`flock` / `LockFileEx`) for writer exclusion and reader generation leases.
- `MemoryStore` holds generation data within host RAM (or WASM 32-bit linear memory, constrained by `WASM_SNAPSHOT_BYTES_MAX`).

**Decisions**

- *Unified projector for filesystem and direct mutations.* **Route `sync`, `upsert_document`, and `remove_document` through the same `Projector` and `DependencyRecord` repair engine.** Sharing one mutation path guarantees that WASM in-memory edits maintain identical resolution, diagnostics, and incremental semantics to native CLI syncs.
- *Optional embedded source text in `OSNP` snapshots.* **Support both self-contained (`include_source = true`, WASM default) and metadata-only snapshots via a header flag.** Browsers need hash-verified excerpts and phrase/literal search from a single downloaded snapshot blob, while disk-backed hosts with large corpora can avoid duplicating source bytes.
- *No persisted inverted postings in `OSNP` v1.* **Store `SourceRegion` term maps and rebuild in-memory `MetadataIndex` / `BodyIndex` lazily on first ranked query.** This keeps the snapshot compact, deterministic, and independent of query-time ranker changes while keeping exact lookups instant.

**Open questions**

- *Snapshot compression flag.* Should `OSNP` v1 allocate a bit in `flags` for pure-Rust compression (`lz4_flex` or `miniz_oxide`) now, or ship uncompressed only and measure browser transfer size on realistic OKF corpora first?
- *Native lexical-index persistence.* If Criterion benchmarks on 10,000-concept corpora show cold first-ranked CLI query latency dominated by building `BodyIndex` from `SourceRegion` packs, should a later change spec add persisted posting packs?
