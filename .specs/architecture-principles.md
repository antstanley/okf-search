# Architecture Principles

**Status:** Draft · **Date:** 2026-12-05 · **Owner:** Ant Stanley · **Scope:** Repo-wide

This page defines how the `okf-search` repository is organised. It is the canonical reference for domain boundaries, hexagonal ports and adapters, workspace layout, dependency direction, cross-cutting conventions, and the sanctioned technology stack across Rust and TypeScript.

---

## Hexagonal architecture

The codebase uses **hexagonal architecture** (ports and adapters). All dependency edges point inward toward the pure domain core. Neither the domain types nor the core engine names a parser implementation, a storage backend, a filesystem API, a CLI library, or a WASM runtime.

### What goes where

| Concern | Layer | Rules |
|---|---|---|
| Canonical value types, IDs, query/result DTOs, error enums, limit constants | Leaf (`types`) | Zero workspace dependencies; `serde`-serializable; `wasm32-unknown-unknown` compatible |
| Domain model, port traits, link/citation resolution, reconciliation, lexical/body retrieval, evidence assembly, payload fitting, snapshot codec | Core (`core`) | Depends only on `types` and pure-Rust algorithmic crates; zero direct filesystem, network, clock, or vendor-adapter calls |
| OKF document syntax parsing (OKF-YAML frontmatter + Markdown body) | Driven adapter (`parser`) | Implements core's `DocumentParser` port; pure Rust for native and WASM parity; no parser-library AST escapes |
| Persistent disk store, in-memory store, filesystem source walker | Driven adapters (`store-native`, `store-memory`, `fs-source`) | Implement core's `IndexStore` and `SourceProvider` ports; platform-specific I/O stays isolated in native adapters |
| Native Rust library facade (`okf-search`) | Composition root (library) | Wires native adapters behind core ports; exposes the embeddable in-process Rust API |
| Local CLI binary (`okf-search-cli`) | Driving adapter (CLI) | Thin client over the Rust library facade; parses arguments, dispatches calls, renders text or JSON |
| WASM bindings (`okf-search-wasm`) | Driving adapter (WASM) | Wires pure-Rust parser + in-memory/snapshot store behind core ports; exposes `wasm-bindgen` entry points |
| Universal JS/TS package (`packages/okf-search-wasm`) | Driving adapter (Node.js + Web) | Thin typed TypeScript wrapper (`okf-search-wasm` on npm) over the WASM binary; validates inputs with `valibot`; pure ESM for Node.js and browsers |
| Benchmark & accuracy harness (`crates/bench`) | Verification harness (dev-only) | Criterion performance suites and deterministic IR/attribution accuracy evaluator targeting real OKF corpora |

Core logic never performs ambient I/O. Reading files, inspecting directory trees, persisting generations, compressing packs on disk, reading wall-clock time, and locking files happen exclusively inside driven adapters injected through core port traits.

---

## Workspace layout

The repository contains one Cargo workspace for all Rust crates and one TypeScript package for the universal Node.js and Web WASM surface.

```
okf-search/
├── .specs/                        Canonical specifications and JSON Schemas
├── Cargo.toml                     Cargo workspace root (edition 2024, workspace lints)
├── rust-toolchain.toml            Pinned stable Rust toolchain + wasm32 target
├── clippy.toml                    Shared pedantic and Tiger-style Clippy rules
├── rustfmt.toml                   Formatting config (edition 2024, 100 columns)
├── crates/
│   ├── types/                     okf-search-types: leaf canonical value types and limits
│   ├── core/                      okf-search-core: domain, ports, projector, retrieval, evidence
│   ├── parser/                    okf-search-parser: pure-Rust OKF parser adapter
│   ├── store/                     okf-search-store: native persistent generation store + fs walker
│   ├── okf-search/                okf-search: embeddable Rust library facade (the primary crate)
│   ├── cli/                       okf-search-cli: thin local CLI binary (`okf-search`)
│   ├── wasm/                      okf-search-wasm: wasm-bindgen adapter crate
│   └── bench/                     okf-search-bench: Criterion performance + accuracy eval harness
├── packages/
│   └── okf-search-wasm/           Universal ESM TypeScript package (`okf-search-wasm` on npm)
├── scripts/                       Local pre-push and release verification scripts
└── fixtures/                      Pinned OKF conformance fixtures and query suites
```

### Package roles

- **`crates/types` (`okf-search-types`)** — Leaf value crate. Defines opaque IDs, document/concept/section/source/occurrence records, query requests, filter predicates, result envelopes, version descriptors, error types, and named limit constants. Compiles on native targets and `wasm32-unknown-unknown`.
- **`crates/core` (`okf-search-core`)** — Pure domain engine. Defines the driven ports (`DocumentParser`, `IndexStore`, `IndexSnapshot`, `SourceProvider`, `Clock`), implements the OKF semantic projector, dependency graph, incremental reconciliation, link/citation resolver, Unicode identifier/prose analyzer, metadata and body inverted indexes, query planner, evidence packer, serialized-byte payload fitter, and compressed single-file (`OSNP`) and sharded (`OSNM`/`OSNS`) portable snapshot codecs. Includes an in-memory `MemoryStore` adapter used as both the conformance oracle and the WASM runtime store.
- **`crates/parser` (`okf-search-parser`)** — Driven parser adapter. Pure-Rust OKF parser implementing `DocumentParser` using `pulldown-cmark` for CommonMark/GFM bodies (headings, sections, tables, code fences, links, footnotes) and a custom OKF-YAML frontmatter scanner. Compiles identically on native targets and `wasm32-unknown-unknown` with zero C dependencies.
- **`crates/store` (`okf-search-store`)** — Native driven adapters. Implements `IndexStore` as an immutable generation store on disk (content-addressed compressed packs, keyed base/delta tables, atomic `CURRENT` pointer, shared reader leases, compaction) and implements `SourceProvider` for local filesystem bundle walking with no-symlink traversal. Native-only; never linked into `wasm`.
- **`crates/okf-search` (`okf-search`)** — Primary Rust library crate (published as `okf-search` on crates.io). Composition root for embedded Rust hosts. Wires `parser` and `store` (or `MemoryStore`) behind `core` ports and exports `KnowledgeIndex`, `MemoryIndex`, `SearchService`, `OpenOptions`, and single-file/sharded snapshot export/import helpers.
- **`crates/cli` (`okf-search-cli`)** — Thin driving adapter producing the `okf-search` executable. Parses CLI flags via `clap`, invokes `okf-search`, and renders human-readable text or bounded compact JSON. Wires no adapters directly.
- **`crates/wasm` (`okf-search-wasm`)** — Thin driving adapter compiled to `wasm32-unknown-unknown` via `wasm-bindgen`. Wires `okf-search-core`, `okf-search-parser`, and `MemoryStore` with zero filesystem or C dependencies.
- **`crates/bench` (`okf-search-bench`)** — Unreleased verification crate hosting Criterion latency/throughput benchmarks and the accuracy evaluation harness over real OKF corpora.
- **`packages/okf-search-wasm`** — Thin TypeScript pure-ESM wrapper published as `okf-search-wasm` on npm for Node.js and Web browsers. Built, checked, and tested with the Vite+ (`vp`) toolchain plus `knip`; validates inputs with `valibot` against `canonical-types.schema.json`; supports parallel sharded snapshot loading.

---

## Dependency graph

All workspace dependencies flow strictly inward. Adapters depend on `core` and `types`; composition roots wire adapters; `core` never depends on any adapter.

```
   Driving adapters & hosts                   Web / Node.js host
   ┌──────────────┐  ┌───────────────┐        ┌──────────────────────────┐
   │ Rust host    │  │ okf-search-cli│        │ packages/okf-search-wasm │ (TypeScript)
   └──────┬───────┘  └───────┬───────┘        └────────────┬─────────────┘
          └─────────┬────────┘                           │
                    ▼                                    ▼
       ┌────────────────────────┐            ┌──────────────────────┐
       │  okf-search (facade)   │            │   okf-search-wasm    │
       └────┬──────────────┬────┘            └────┬────────────┬────┘
            │              │                      │            │
            ▼              ▼                      │            │
   ┌─────────────────┐  ┌─────────────────────────▼──┐         │
   │ okf-search-store│  │     okf-search-parser      │         │
   │ (native fs/disk)│  │   (pure Rust, native+wasm) │         │
   └────────┬────────┘  └─────────────┬──────────────┘         │
            │                         │                        │
            └────────────┬────────────┴────────────────────────┘
                         ▼
               ┌───────────────────┐
               │  okf-search-core  │  domain · ports · memory store ·
               │                   │  reconcile · retrieval · snapshot
               └─────────┬─────────┘
                         ▼
               ┌───────────────────┐
               │ okf-search-types  │  leaf value types · limits · wire DTOs
               └───────────────────┘
```

Rules:

- `okf-search-types` has zero internal workspace dependencies and zero target-specific OS dependencies.
- `okf-search-core` depends only on `okf-search-types` and WASM-compatible pure-Rust crates (`serde`, `blake3`, `globset`, `miniz_oxide`, `lz4_flex`, `thiserror`, `tracing`). It never depends on `okf-search-parser`, `okf-search-store`, `std::fs`, `zstd`, `clap`, or `wasm-bindgen`.
- `okf-search-parser` depends only on `okf-search-core`, `okf-search-types`, and WASM-compatible pure-Rust crates (`pulldown-cmark`). No C compiler or native FFI is allowed in `parser`.
- `okf-search-store` is the only crate permitted to touch `std::fs`, file locking, `rustix`, or native compression (`zstd`).
- `okf-search-cli` depends only on `okf-search` and `okf-search-types` (plus `clap` and rendering dependencies). It never imports `okf-search-store` or `okf-search-parser` directly.
- `okf-search-wasm` depends only on `okf-search-core`, `okf-search-parser`, `okf-search-types`, and `wasm-bindgen` / `serde-wasm-bindgen`. It never pulls `okf-search-store`.
- Feature flags or crate boundaries ensure `cargo check --target wasm32-unknown-unknown -p okf-search-wasm` compiles cleanly without C toolchains or WASI shims.

---

## Language configuration

### Rust workspace settings

- **Edition and MSRV:** Rust edition 2024, pinned stable toolchain in `rust-toolchain.toml` with `rustfmt`, `clippy`, and the `wasm32-unknown-unknown` target component.
- **Safety lint:** `unsafe_code = "forbid"` at the workspace level across every first-party crate.
- **Documentation and visibility:** `missing_docs = "warn"`, `unreachable_pub = "warn"`, `rust_2018_idioms = "warn"`.
- **Tiger-style Clippy lints:** `all` and `pedantic` enabled; `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `dbg_macro`, `exit`, `arithmetic_side_effects`, `integer_division`, `print_stdout`, and `print_stderr` denied in production code. `clippy.toml` permits `panic`/`unwrap`/`expect` in `#[cfg(test)]` modules only, and sets `too-many-arguments-threshold = 6`.
- **Formatting:** `rustfmt.toml` fixes `edition = "2024"` and `max_width = 100`.

### TypeScript package settings

- **Module format:** Pure ESM only (`"type": "module"`, no CJS build), targeting ES2022 with dual-environment exports (`browser` and `node` / `default` conditions in `package.json`).
- **Compiler strictness:** `strict: true`, `noUncheckedIndexedAccess: true`, `exactOptionalPropertyTypes: true`, `noImplicitOverride: true`, `isolatedModules: true`, `verbatimModuleSyntax: true`.
- **Toolchain:** Unified Vite+ (`vp`) configuration (`vite.config.ts`) covering formatting (`Oxfmt`), linting (`Oxlint`), typechecking, Vitest + Vitest Browser Mode (`vp test`), and library packaging (`vp pack`), paired with `knip --strict` for unused-code/dependency checks.
- **Runtime portability:** Zero Node-only imports in the universal entry point (`okf-search-wasm`); optional Node filesystem helpers live in a dedicated subpath export (`okf-search-wasm/node`).

---

## Cross-cutting conventions

### Errors

- Every Rust crate exposes one `Error` enum derived with `thiserror`, translating inner errors via `From`. Core never surfaces vendor or OS error types raw.
- Every boundary (CLI JSON and WASM/TypeScript) maps internal errors into the canonical `ErrorEnvelope` (`code`, `message`, optional `details`) defined in [`canonical-types.schema.json`](canonical-types.schema.json).
- Cancellation and deadline expiration always return typed errors (`cancelled`, `deadline_exceeded`), never unmarked partial results. Resource caps during search return successful results with explicit `Truncation` entries unless minimum required metadata exceeds the payload ceiling (`result_budget_exceeded`).

### Sync vs async execution

- Core indexing, mutation, snapshot encoding/decoding, and querying are **synchronous** and deterministic. Synchronous execution avoids async runtime lock-in for embedded Rust hosts and eliminates promise overhead per query in WASM.
- In `packages/okf-search-wasm`, WASM binary loading (`initOkfSearch()`) and parallel HTTP/Node shard fetching (`loadShardedSnapshot()`) are asynchronous; all index mutation and query methods on an initialized `OkfIndex` instance are synchronous.

### IDs and hashing

- Public entity IDs are opaque, collision-free, deterministically encoded strings derived from `(bundle_key, relative_path)` and structural ancestry—never raw delimiter concatenation of arbitrary titles.
- Content hashes are algorithm-qualified strings (`blake3:<64-lowercase-hex>`), computed with pure-Rust BLAKE3 across native and WASM targets so identical document bytes produce identical hashes everywhere.

### Time and determinism

- Core never calls `SystemTime::now()` or `Instant::now()` directly. Wall-clock evaluation (`as_of` for `stale_after` content staleness) is injected via the `Clock` port or pinned explicitly on each request.
- Every query result, candidate tie-break, edge list, and snapshot byte stream uses deterministic ordering (primary score or rank, then bundle key, relative path, byte offset, and entity ID).

### Logging and telemetry

- Native crates emit structured diagnostics via `tracing` (`tracing-subscriber` wired only in the CLI).
- Corpus document contents, excerpts, and raw query text are excluded from telemetry by default.
- Portable responses redact absolute host filesystem paths unless explicitly requested by a local caller.

---

## Sanctioned stack

The baseline stack is adopted as greenfield policy prior to repository bootstrap; concrete crate versions are pinned in `Cargo.toml` and `package.json` at initialization.

| Area | Choice | Scope | Rationale |
|---|---|---|---|
| Core language | Rust (edition 2024) | All crates | Memory safety, zero-cost abstractions, single core for native and WASM |
| Serialization | `serde`, `serde_json` | `types`, `core`, `cli`, `wasm` | Canonical JSON envelopes and deterministic DTO representation |
| Hashing | `blake3` (pure-Rust compatible) | `core`, `store` | SIMD-accelerated on native, portable on `wasm32-unknown-unknown` |
| Glob matching | `globset` | `core` | Deterministic path filtering without regex backtracking |
| Error derivation | `thiserror` | All Rust crates | Typed errors-as-data without boilerplate |
| Markdown parsing substrate | `pulldown-cmark` + custom OKF-YAML scanner | `parser` | Mature pure-Rust CommonMark/GFM + footnotes + exact byte spans with zero C/FFI |
| Native disk compression | `zstd` (native store only) | `store` | Fast decompression for local disk packs |
| Portable snapshot & shard compression | `miniz_oxide` (default deflate) + `lz4_flex` (opt-in) | `core` | Pure-Rust encode/decode on native and WASM; high compression ratio for web transfer + `DecompressionStream('deflate-raw')` compatibility |
| Native CLI | `clap` (derive) | `cli` | Typed flag parsing, generated help, strict value validation |
| WASM bridge | `wasm-bindgen` | `wasm` | Direct JS/WASM interop with compact JSON + `Uint8Array` transfer |
| TypeScript stack | Vite+ (`vp`: Oxlint, Oxfmt, Vitest, Rolldown, `vp pack`), `valibot`, `knip` | `packages/okf-search-wasm` | Unified fast TS toolchain, browser-mode WASM tests, tiny boundary validation, strict dead-code checks |
| Rust testing & benchmarking | `cargo-nextest`, `proptest`, `criterion` | Dev / `crates/bench` | Fast isolated test execution, property testing, statistical regression benchmarks |
| License | MIT | Repo-wide | Single permissive license across all crates, packages, and first-party reference fixtures |

---

## Per-package specs

Per-package specifications live under `.specs/<package>/specs/` as numbered markdown pages accompanied by a package `canonical-types.schema.json` that `$ref`s [`canonical-types.schema.json`](canonical-types.schema.json) for shared types. Per-package pages that refine a global concern open with a **Read first** pointer to the relevant global page and state only package-specific deltas.

---

## Assumptions and open questions

**Assumptions**

- Every target platform (native macOS/Linux/Windows, Node.js LTS, and modern Web browsers supporting WebAssembly) supports 32-bit or 64-bit little-endian execution and standard UTF-8 handling.
- The `blake3` crate's default/pure-Rust build compiles cleanly to `wasm32-unknown-unknown` without SIMD feature flags when targeting browsers.

**Decisions**

- *Hexagonal crate split.* **Eight focused Rust crates (seven runtime + `bench`) plus one TypeScript wrapper package (`okf-search-wasm`).** Separating `types`, `core`, `parser`, `store`, `okf-search`, `cli`, `wasm`, and `bench` makes dependency-direction violations impossible to compile and keeps `store`'s OS/C dependencies completely out of the `wasm32-unknown-unknown` build graph.
- *Parser portability.* **Pure-Rust OKF parser (`pulldown-cmark` + OKF-YAML scanner) everywhere, differentially tested against `tree-sitter-okf` fixtures.** Using `tree-sitter-okf` directly pulls C code that breaks clean `wasm-bindgen` builds on `wasm32-unknown-unknown`; one pure-Rust parser behind `DocumentParser` eliminates native-versus-WASM drift while keeping `#![forbid(unsafe_code)]`.
- *Day-one compression and sharded portable snapshots.* **Pure-Rust `miniz_oxide` deflate (default) + `lz4_flex` (opt-in) across both single-file `OSNP` and hash-bucketed `OSNM`/`OSNS` shards.** Large corpora like `inkling-research-graph` (23,818 docs / 51.5 MiB raw) require compression and parallel shard fetching/decompression to load quickly on Web.
- *TypeScript stack.* **Vite+ (`vp`), `valibot`, and `knip` with pure ESM and canonical `snake_case`.** Vite+ consolidates linting, formatting, Vitest Browser Mode, and packaging into one config; `valibot` keeps browser validation bundles small; `knip` eliminates dead exports and unused dependencies.
- *Repository licensing.* **MIT license repo-wide with no additional third-party attribution `NOTICE` for reference projects.** All referenced baseline repositories (`graph-search`, `tree-sitter-okf`, `inkling-research-graph`) are first-party projects owned by the same author.

**Open questions**

(None at this stage.)
