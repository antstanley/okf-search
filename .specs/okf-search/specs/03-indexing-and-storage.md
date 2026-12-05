# 03 — Indexing, Mutation, and Storage

**Status:** Draft · **Date:** 2026-12-05 · **Owner:** Ant Stanley · **Scope:** okf-search

This page specifies how `okf-search` builds, updates, mutates, persists, and snapshots OKF indexes. It defines the storage and source ports in `okf-search-core`, the incremental dependency-repair projector, the direct document mutation API, the native persistent generation store (`okf-search-store`), the in-memory store (`MemoryStore`), and the portable binary snapshot format (`OSNP`) shared across Rust, CLI, Node.js, and Web WASM.

---

## Responsibilities

1. Register explicit, non-overlapping OKF bundles identified by stable caller `BundleKey` namespaces.
2. Ingest documents either by walking local filesystems (`reindex` / `sync`) or through direct programmatic mutations (`upsert_document`, `remove_document`, `replace_bundle`), routing both through one projector.
3. Perform proportional incremental repair using per-document positive and negative dependencies so unchanged documents are neither reparsed nor decoded unless their resolved targets change.
4. Persist immutable, checksum-verified generations atomically on disk with reader leases and safe reclamation.
5. Export and import compressed single-file (`OSNP`) and hash-bucketed sharded (`OSNM`/`OSNS`) portable binary snapshots across Native, CLI, Node.js, and Web runtimes for fast parallel loading.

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

### Compressed portable snapshots: single-file (`OSNP`) and sharded (`OSNM`/`OSNS`)

All portable snapshots compress payloads from day one using pure-Rust codecs so large corpora (such as `inkling-research-graph` at 23,818 files / 51.5 MiB raw Markdown) shrink to roughly 12–16 MiB over the wire with zero C dependencies:

| Codec ID | Name (`SnapshotCompression`) | Implementation | Primary use |
|---|---|---|---|
| `0` | `none` | Uncompressed raw bytes | Debugging, differential golden tests |
| `1` | `deflate` *(default)* | Pure-Rust RFC 1951 raw deflate (`miniz_oxide`, level 6) | Web transfer efficiency (~3.5–4.5x ratio) and native browser `DecompressionStream('deflate-raw')` compatibility |
| `2` | `lz4` | Pure-Rust LZ4 block (`lz4_flex`) | Fastest local reload from Node.js disk or IndexedDB (~1+ GB/s decode) |

#### Single-file snapshot (`OSNP` v1)

A single deterministic byte buffer (`Vec<u8>` in Rust, `Uint8Array` in JS/WASM) for small/medium bundles, tests, and single-file exchange:

```
┌─────────────────────────────────────────────────────────────────────────┐
│ Header (16 B): magic "OKFSNP01" | ver u32 | codec u8 | flags u24        │
├─────────────────────────────────────────────────────────────────────────┤
│ Section Directory: count u32 + [id u16, offset u64, comp_len u64,       │
│                                 raw_len u64, blake3[32]]                │
├─────────────────────────────────────────────────────────────────────────┤
│ Compressed sections: 0x01 Metadata · 0x02 Documents · 0x03 Graph ·      │
│   0x04 Occurrences · 0x05 Regions · 0x06 SourceText (flags bit 0)       │
├─────────────────────────────────────────────────────────────────────────┤
│ Trailer (32 bytes): BLAKE3 digest over bytes [0 .. len - 32]            │
└─────────────────────────────────────────────────────────────────────────┘
```

#### Sharded snapshot (`OSNM` v1 manifest + `.osns` shards) for parallel Web loads

For large corpora loaded over HTTP/2/3, CDN caches, or IndexedDB, `export_sharded_snapshot` emits one tiny manifest (`manifest.osnm`) plus content-addressed, independently compressed shard files (`<role>-<bucket>-<blake3_16>.osns`, each framed with `OKFSNS01` header + codec + `raw_len` + compressed payload + 32-byte BLAKE3 trailer):

```
<export_dir>/
├── manifest.osnm                      ShardManifest JSON (~10–40 KiB):
│                                      format_ver, codec, shard_count (power of 2),
│                                      VersionVector, bundles, counts, coverage,
│                                      ShardDescriptor[] (id, role, bucket, file,
│                                      blake3, compressed_bytes, raw_bytes, docs)
├── meta-00-<hash16>.osns ...          Role `meta`: Documents, Frontmatter, Concepts,
│                                      Sections, Sources, Footnotes, Edges, Occurrences
├── regions-00-<hash16>.osns ...       Role `regions`: SourceRegion term/lexeme windows
├── deps-00-<hash16>.osns ...          Role `deps` (optional): DependencyRecords for mutation
└── source-00-<hash16>.osns ...        Role `source` (optional): raw UTF-8 document bytes
```

Sharding invariants and parallel loading stages:

- **Deterministic hash-bucket partitioning:** Each document maps to `bucket = u64_le(BLAKE3(bundle_key || 0x00 || relative_path)[0..8]) % shard_count`, where `shard_count` is a power of two (`1, 2, 4, 8, 16, 32, 64, 128, 256`) chosen to target `SHARD_TARGET_RAW_BYTES` (2 MiB raw / ~400–600 KiB compressed per shard). Adding or editing one document mutates **one bucket**; all untouched shards retain identical BLAKE3 hashes for immutable HTTP/CDN and Service Worker Cache API reuse.
- **Parallel fetch and off-main-thread decompression:** Every `.osns` shard verifies and decompresses independently, enabling concurrent HTTP fetches (`SHARD_CONCURRENCY_DEFAULT = 6`) and parallel browser decompression via `DecompressionStream('deflate-raw')` or a Web Worker pool before handing verified frames to `load_shard()`.
- **Three-stage progressive readiness (by `ShardRole`):**
  1. **Stage 1 (`meta`):** Load `manifest.osnm` + `meta-*` shards. `lookup`, `relations`, `status`, `diagnostics`, and metadata-only `search` become interactive immediately.
  2. **Stage 2 (`regions`):** Parallel-load `regions-*` shards. Full ranked body search activates.
  3. **Stage 3 (`source`):** Parallel-load `source-*` shards OR fetch individual `source-<bucket>` shards **lazily on demand** by O(1) bucket hash when assembling excerpts or answering `read`, avoiding upfront download of full raw text on Web.
- **Partial-load honesty:** Querying a sharded index before `regions` or `source` shards are loaded never masquerades as zero matches; `ResultContext.shard_state` reports loaded vs unloaded shard roles and emits a `Truncation` (or returns `source_unavailable` on `read`/`phrase`/`near`/`literal` when no on-demand loader is attached).
- **Defensive decode:** Both `OSNP` and `OSNS` verify magic bytes, format version, codec tag, trailing BLAKE3 checksum, declared `raw_len <= SHARD_DECOMPRESSED_BYTES_MAX`, and section bounds **before** decompressing or allocating. Corruption returns `corrupt_snapshot`; version mismatch returns `incompatible_index`.
- **Incremental continuity:** Loading `deps` shards (or a complete `OSNP` snapshot) hydrates `DependencyRecord` and `DocumentFacts` so subsequent `upsert_document` / `remove_document` calls incrementally update the imported index without rebuilding untouched documents.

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
├── snapshot.rs        OSNP v1 single-file compressed encoder, verifier, and decoder
└── sharded.rs         OSNM v1 manifest + hash-bucketed OSNS shard codec and progressive loader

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
- *Day-one compression with pure-Rust `miniz_oxide` deflate default and `lz4_flex` opt-in.* **Compress every portable `OSNP` snapshot and `OSNS` shard by default using pure-Rust RFC 1951 deflate.** Large real-world corpora like `inkling-research-graph` (51.5 MiB raw Markdown) require 3.5–4.5x compression for practical web delivery while keeping pure-Rust WASM portability and native browser `DecompressionStream('deflate-raw')` interop.
- *Hash-bucketed sharding (`OSNM` + `OSNS`) over sorted-range sharding.* **Partition documents by `BLAKE3(bundle_key, relative_path) % power_of_two_shards` across `meta`, `regions`, `deps`, and `source` roles.** Sorted-range sharding cascades boundary shifts across every trailing shard on a single insert, whereas hash-bucketing localizes updates to one shard for immutable CDN/Service Worker caching and enables O(1) on-demand `source` shard fetches.
- *Lazy in-memory lexical postings.* **Rebuild `MetadataIndex` and `BodyIndex` from `SourceRegion` packs lazily rather than persisting inverted postings initially.** This keeps native packs and portable snapshots smaller and decoupled from ranker changes; `inkling-research-graph` Criterion benchmarks (`08-benchmark-and-evaluation.md`) verify whether persisted postings are ever needed.

**Open questions**

- *Persisted native lexical posting packs.* If Criterion benchmarks on the 23,818-document `inkling-research-graph` corpus show cold one-shot CLI query latency dominated by building `BodyIndex` from `SourceRegion` packs, should a follow-up change spec add persisted posting packs?
