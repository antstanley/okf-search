# 05 — Rust Library and Local CLI

**Status:** Draft · **Date:** 2026-12-05 · **Owner:** Ant Stanley · **Scope:** okf-search

This page specifies the embeddable in-process Rust library crate (`okf-search`) and the local command-line client (`okf-search-cli`). Both surfaces expose the domain model in [01-domain-model.md](01-domain-model.md), the indexing/storage semantics in [03-indexing-and-storage.md](03-indexing-and-storage.md), and the query/evidence contract in [04-retrieval-and-evidence.md](04-retrieval-and-evidence.md).

---

## Responsibilities

1. **`okf-search` (library facade):** Wire `okf-search-parser`, `okf-search-store` (when `native-store` feature is enabled), and `okf-search-core` into an ergonomic, transport-free Rust API supporting index creation, incremental updates, direct mutations, portable snapshots, and bounded search.
2. **`okf-search-cli` (`okf-search` binary):** Parse CLI flags, construct `OpenOptions` and typed requests, invoke `okf-search`, render human-readable text or bounded compact JSON on stdout, write diagnostics to stderr, and return deterministic exit codes.

Neither crate owns parsing, link resolution, relevance scoring, or storage internals. `okf-search-cli` never depends on `okf-search-store` or `okf-search-parser` directly.

---

## Rust library API (`okf-search`)

### Cargo features

| Feature | Default | Enables |
|---|---|---|
| `native-store` | Yes | `KnowledgeIndex`, disk generation store (`okf-search-store`), filesystem bundle walking (`FsSourceProvider`) |
| *(no default features)* | Optional | `MemoryIndex`, `OkfParser`, `SearchService`, portable `OSNP` snapshots — zero filesystem or C dependencies, compiles on native and `wasm32-unknown-unknown` |

### Core handle types

```rust
// Disk-backed persistent index (requires `native-store` feature).
pub struct KnowledgeIndex { /* Send, !Sync */ }

impl KnowledgeIndex {
    pub fn open(options: OpenOptions) -> Result<Self>;
    pub fn from_snapshot(
        store_dir: impl AsRef<Path>,
        snapshot_bytes: &[u8],
        options: OpenOptions,
    ) -> Result<Self>;

    // Bundle & maintenance operations (explicit mutable access).
    pub fn register_bundle(&mut self, bundle: BundleConfig) -> Result<()>;
    pub fn unregister_bundle(&mut self, key: &BundleKey) -> Result<SyncReport>;
    pub fn reindex(&mut self) -> Result<SyncReport>;
    pub fn sync(&mut self) -> Result<SyncReport>;
    pub fn refresh(&mut self) -> Result<bool>;

    // Direct programmatic index mutations.
    pub fn upsert_document(
        &mut self,
        bundle: &BundleKey,
        path: &RelativePath,
        content: &str,
    ) -> Result<MutationReport>;
    pub fn remove_document(
        &mut self,
        bundle: &BundleKey,
        path: &RelativePath,
    ) -> Result<MutationReport>;
    pub fn upsert_artifact(
        &mut self,
        bundle: &BundleKey,
        path: &RelativePath,
    ) -> Result<MutationReport>;
    pub fn remove_artifact(
        &mut self,
        bundle: &BundleKey,
        path: &RelativePath,
    ) -> Result<MutationReport>;
    pub fn replace_bundle(
        &mut self,
        bundle: &BundleKey,
        documents: Vec<DocumentInput>,
    ) -> Result<MutationReport>;
    pub fn apply_batch(&mut self, ops: Vec<MutationOp>) -> Result<MutationReport>;

    // Compressed single-file (OSNP) and sharded (OSNM/OSNS) snapshot export & query handle.
    pub fn export_snapshot(&self, options: SnapshotOptions) -> Result<Vec<u8>>;
    pub fn export_sharded_snapshot(
        &self,
        options: ShardedSnapshotOptions,
    ) -> Result<ShardedSnapshotBundle>;
    pub fn search(&self) -> SearchService<'_>;
}

// Pure in-memory index (always available; identical mutation, snapshot, and query API).
pub struct MemoryIndex { /* Send, !Sync */ }

impl MemoryIndex {
    pub fn new() -> Self;
    pub fn from_snapshot(snapshot_bytes: &[u8]) -> Result<Self>;
    pub fn from_shard_manifest(manifest_bytes: &[u8]) -> Result<Self>;
    pub fn load_shard(&mut self, shard_bytes: &[u8]) -> Result<ShardLoadState>;
    pub fn shard_bucket_for(&self, bundle: &BundleKey, path: &RelativePath) -> Option<u32>;
    // Same register_bundle, unregister_bundle, upsert_*, remove_*, replace_bundle,
    // apply_batch, export_snapshot, export_sharded_snapshot, and search(&self) methods.
}
```

### Query service (`SearchService<'_>`)

```rust
impl<'a> SearchService<'a> {
    #[must_use]
    pub fn with_work_limits(self, limits: WorkLimits) -> Self;
    #[must_use]
    pub fn with_as_of(self, instant: Timestamp) -> Self;
    #[must_use]
    pub fn with_freshness(self, mode: FreshnessMode) -> Self;

    pub fn lookup(&self, request: &LookupRequest) -> Result<LookupResult>;
    pub fn search(&self, request: &SearchRequest) -> Result<SearchResult>;
    pub fn relations(&self, request: &RelationsRequest) -> Result<RelationsResult>;
    pub fn read(&self, request: &ReadRequest) -> Result<ReadResult>;
    pub fn status(&self, request: &StatusRequest) -> Result<StatusResult>;
    pub fn diagnostics(&self, request: &DiagnosticsRequest) -> Result<DiagnosticsResult>;
}
```

### Concurrency and handle semantics

- `KnowledgeIndex` and `MemoryIndex` are `Send` and explicitly `!Sync` (verified via a `compile_fail` doctest). Maintenance and direct mutations require `&mut self`, preventing interleaved writes within one handle.
- Multiple independent `KnowledgeIndex` reader handles may open the same `store_dir` concurrently; each pins its selected generation via a shared reader lease and sees a consistent snapshot until `refresh()` or reopen.
- `OpenOptions` accepts `bundles: Vec<BundleConfig>`, `store_dir: Option<PathBuf>`, `access: AccessMode` (`ReadWrite` or `ReadOnly`), `freshness: FreshnessMode`, `retain_source_text: bool`, `compat_root_fallback: bool`, and `lenient_dates: bool`.
- Public API types belong exclusively to `okf-search-types` and `okf-search`; no parser ASTs or disk-pack internals escape.

---

## Local CLI (`okf-search-cli`)

The binary installs as `okf-search`. It mirrors the library surface with one subcommand per operation and emits either concise human text (default) or one compact JSON document (`--json`).

### Global options

| Flag | Default | Purpose |
|---|---|---|
| `--bundle <KEY=DIR>` | — | Register a named bundle root (repeatable) |
| `--root <DIR>` | `.` | Shorthand registering one bundle with key `"default"` when `--bundle` is absent |
| `--store <DIR>` | `<root>/.okf-search/index` | Native generation store directory |
| `--snapshot <FILE>` | — | Operate directly on a portable `OSNP` snapshot file instead of a native store |
| `--config <FILE>` | `.okf-search/config.toml` | Consumer-side bundle registration and admission config |
| `--format <text\|json>` / `--json` | `text` | Output format (`--json` is shorthand for `--format json`) |
| `--freshness <metadata\|content\|unchecked>` | `metadata` (or `unchecked` with `--snapshot`) | Index freshness verification mode |
| `--as-of <RFC3339>` | current UTC | Pin evaluation instant for `stale_after` staleness |
| `--fail-if-stale` | `false` | Return exit code `3` if live freshness inspection detects drift |
| `--read-only` | `false` | Refuse any store creation, compaction, or mutation |
| `--show-host-paths` | `false` | Include absolute host roots (redacted in portable responses by default) |
| `--quiet` / `-v` | `false` | Control diagnostic verbosity on stderr |

### Subcommands

| Command | Library mapping | Notes |
|---|---|---|
| `okf-search init` | Config bootstrap | Creates `.okf-search/config.toml` and store dir; leaves bundle files untouched |
| `okf-search index` | `reindex()` | Full clean build of all registered bundles |
| `okf-search sync` | `sync()` | Incremental proportional reconcile |
| `okf-search upsert --bundle <K> --path <P> (--file <F> \| --stdin)` | `upsert_document()` | Inserts or updates one document directly in the store or snapshot |
| `okf-search remove --bundle <K> --path <P>` | `remove_document()` | Removes one document and repairs incoming dependents |
| `okf-search export --output <FILE\|DIR> [--format single\|sharded] [--compression deflate\|lz4\|none] [--include-source \| --no-source]` | `export_snapshot()` / `export_sharded_snapshot()` | Writes compressed `OSNP` single-file or `OSNM`/`OSNS` sharded directory (`deflate` + `--include-source` default) |
| `okf-search import --input <FILE\|DIR>` | `from_snapshot()` / sharded load | Hydrates a native disk store from a single `.osnp` file or sharded `manifest.osnm` directory |
| `okf-search status` | `status()` | Generation ID, versions, counts, coverage, staleness |
| `okf-search diagnostics [--severity ...] [--code ...] [--limit N]` | `diagnostics()` | Bounded conformance, metadata, and link/citation findings |
| `okf-search lookup <VALUE> [--by id\|key\|path\|title\|resource\|prefix]` | `lookup()` | Exact or prefix lookup; returns choices on ambiguity |
| `okf-search search <QUERY> [--intent ...] [--granularity ...] [--detail compact\|evidence] [--relation-context ...] [--explain] [filters]` | `search()` | Ranked/positional/literal search; CLI defaults `--detail compact` (library defaults `evidence`) |
| `okf-search relations <ENTITY_ID> [--direction out\|in\|both] [--kind ...] [--depth 1..4]` | `relations()` | Directed authored graph traversal |
| `okf-search read <ENTITY_ID \| BUNDLE:PATH> [--bundle K --path P] [--lines START..END] [--context N]` | `read()` | Hash-verified source slice; positional `<bundle>:<path>` shorthand alongside `EntityId` (explicit flags handle paths containing `:`) |

### JSON contract and exit codes

- Under `--json`, successful commands emit exactly one compact JSON document matching `CliEnvelope` in [`canonical-types.schema.json`](canonical-types.schema.json) on stdout, strictly fitted to `RESPONSE_BYTES_MAX` (65,536 bytes).
- On error under `--json`, the CLI writes one `ErrorEnvelope` JSON document to stderr and nothing to stdout. Under `text` mode, errors print a single prefixed diagnostic line to stderr.
- One-shot read commands preserve full metadata parity with library results and do not strip provenance, truncations, or attribution markers.

| Exit code | Meaning |
|---|---|
| `0` | Success (including empty search/lookup results) |
| `1` | Operational error (`io_error`, `corrupt_store`, `corrupt_snapshot`, `source_unavailable`, `source_mismatch`, `cancelled`, `deadline_exceeded`, `incomplete_maintenance`, `indeterminate_commit`) |
| `2` | Usage or input error (`invalid_request`, `invalid_config`, `ambiguous_entity`, `result_budget_exceeded`, `read_only`, CLI argument errors) |
| `3` | Stale index detected with `--fail-if-stale` |
| `4` | No committed index exists (`not_indexed`) |
| `5` | Persisted store or snapshot version incompatible (`incompatible_index`) |

---

## Implementation layout

```
crates/okf-search/src/
├── lib.rs             Public re-exports, Error, Result, KnowledgeIndex, MemoryIndex
├── config.rs          BundleConfig, OpenOptions, .okf-search/config.toml parser
├── native.rs          KnowledgeIndex wiring NativeStore + FsSourceProvider + OkfParser
├── memory.rs          MemoryIndex wiring MemoryStore + OkfParser
└── service.rs         SearchService facade enforcing request validation and freshness

crates/cli/src/
├── main.rs            Clap CLI definitions, dispatch, exit codes
├── render.rs          Text formatter and compact JSON envelope serializer
└── snapshot_io.rs     Atomic temp-file read/write for --snapshot, export, and import
```

---

## Assumptions and open questions

**Assumptions**

- `.okf-search/config.toml` lives in the consumer's workspace or an explicit `--config` path; conformant OKF bundles never require any `okf-search` file inside the bundle tree.
- Native CLI binaries target macOS, Linux, and Windows using standard UTF-8 terminal I/O.

**Decisions**

- *CLI `compact` vs library `evidence` detail default.* **CLI `search` defaults to `--detail compact` while the Rust library defaults to `DetailLevel::Evidence`.** Terminal users and shell-driving agents benefit from tighter compact payloads by default, while embedded Rust hosts receive full multi-region evidence unless opting into compact mode.
- *Optional `native-store` feature on `okf-search`.* **Gate `okf-search-store` behind a default Cargo feature.** Pure-Rust or cross-compiled hosts embedding `MemoryIndex` and snapshots can link `okf-search` with `default-features = false` and avoid native filesystem and `zstd` dependencies.
- *Direct `--snapshot` and sharded export in CLI.* **Allow the CLI to create, mutate, query, and export both single-file `OSNP` and sharded `OSNM`/`OSNS` artifacts directly.** Developers can prebuild and inspect the exact compressed sharded directory shipped to a Web browser or Node.js app from one terminal tool.
- *Positional `<bundle_key>:<relative_path>` shorthand in `okf-search read`.* **Accept positional `<bundle_key>:<relative_path>` alongside opaque `EntityId`, while keeping `--bundle` and `--path` flags for paths containing `:`.** Positional shorthand keeps common terminal reads terse without sacrificing unambiguous addressing for edge-case filenames.
- *No shell completions command.* **Omit `okf-search completions` from the CLI surface.** Keeping the command set strictly scoped to indexing, snapshotting, and querying avoids unnecessary surface area.

**Open questions**

(None at this stage.)
