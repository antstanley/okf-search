# 06 — WebAssembly Build and Universal JS/TS SDK

**Status:** Draft · **Date:** 2026-12-05 · **Owner:** Ant Stanley · **Scope:** okf-search

This page specifies the WebAssembly adapter crate (`okf-search-wasm`) and the universal pure-ESM TypeScript package (`packages/okf-search-wasm`, published as `okf-search-wasm` on npm) usable in both **Node.js** and **Web browsers**. It reuses the pure-Rust core, `pulldown-cmark` + OKF-YAML parser, in-memory store, and compressed single-file (`OSNP`) and sharded (`OSNM`/`OSNS`) snapshot codecs defined in [02-okf-parsing-and-resolution.md](02-okf-parsing-and-resolution.md) through [04-retrieval-and-evidence.md](04-retrieval-and-evidence.md).

---

## Responsibilities

1. **`okf-search-wasm` (Rust `wasm-bindgen` crate):** Compile `okf-search-core`, `okf-search-parser`, and `okf-search-types` to `wasm32-unknown-unknown` with zero C dependencies, exposing `WasmOkfIndex` for index creation, mutation, compressed single-file/sharded snapshots, and bounded search.
2. **`packages/okf-search-wasm` (pure-ESM TypeScript package):** Provide universal module initialization across Node.js and Web browsers, orchestrate parallel sharded snapshot fetching, validate inputs with `valibot` against `canonical-types.schema.json` using canonical `snake_case` fields, enforce deterministic memory disposal, and expose optional Node.js filesystem helpers under `okf-search-wasm/node`.

This subsystem does **not** own: reimplementing OKF parsing or scoring in TypeScript, shipping a built-in Worker runtime wrapper (guidance is provided below for host apps), or CommonJS (`require`) builds.

---

## Architecture and runtime loading

```
  Browser / Web Worker / Service Worker        Node.js App (Pure ESM / TS)
  ┌────────────────────────────────────┐       ┌──────────────────────────────────┐
  │ import { initOkfSearch, OkfIndex,  │       │ import { initOkfSearch, OkfIndex,│
  │   loadShardedIndex }               │       │   loadShardedIndex }             │
  │   from 'okf-search-wasm'           │       │   from 'okf-search-wasm'         │
  │   (browser export, zero node:*)    │       │ import { indexDirectory, ... }   │
  └─────────────────┬──────────────────┘       │   from 'okf-search-wasm/node'    │
                    │                          └────────────────┬─────────────────┘
                    │ instantiateStreaming +                    │ node:fs/promises
                    │ parallel HTTP/2 shard fetch               │ readFile -> wasm
                    └─────────────────────┬─────────────────────┘
                                          ▼
                            ┌───────────────────────────┐
                            │  okf_search_wasm_bg.wasm  │  (wasm32-unknown-unknown)
                            │  MemoryStore · OkfParser  │  zero C, zero WASI,
                            │  miniz_oxide · lz4_flex   │  zero ambient Date/FS
                            └───────────────────────────┘
```

### Package `exports` map (`packages/okf-search-wasm/package.json`)

```json
{
  "name": "okf-search-wasm",
  "type": "module",
  "exports": {
    ".": {
      "types": "./dist/index.d.ts",
      "browser": "./dist/web.js",
      "node": "./dist/node-entry.js",
      "default": "./dist/web.js"
    },
    "./node": {
      "types": "./dist/node.d.ts",
      "node": "./dist/node.js"
    },
    "./wasm": "./wasm/okf_search_wasm_bg.wasm"
  }
}
```

Loading rules:

- Pure ESM only; zero `node:*` imports in the `"."` (`web.js`) entry so Vite+, esbuild, Rolldown, and native browser `<script type="module">` load it without polyfills.
- `initOkfSearch(source?)` is idempotent and concurrency-safe (concurrent calls share one promise). In Web, omitting `source` resolves `new URL('../wasm/okf_search_wasm_bg.wasm', import.meta.url)` via `WebAssembly.instantiateStreaming` (with `ArrayBuffer` fallback). In Node.js, omitting `source` reads the colocated `.wasm` via `node:fs/promises`.
- Calling `OkfIndex` constructors before `initOkfSearch()` completes throws `OkfSearchError` (`code: "invalid_config"`).

---

## TypeScript API contract

All structured request and response types preserve canonical `snake_case` field names matching [`canonical-types.schema.json`](canonical-types.schema.json) and are validated at runtime with `valibot`.

```ts
export type WasmSource = URL | RequestInfo | Response | BufferSource | WebAssembly.Module;

export function initOkfSearch(source?: WasmSource): Promise<void>;

export function loadShardedIndex(
  manifestUrl: string | URL,
  options?: ShardedLoadOptions,
): Promise<OkfIndex>;

export class OkfIndex implements Disposable {
  static create(options?: CreateIndexOptions): OkfIndex;
  static fromSnapshot(bytes: Uint8Array, options?: OpenSnapshotOptions): OkfIndex;
  static fromShardManifest(manifestBytes: Uint8Array): OkfIndex;

  // Incremental sharded loading and O(1) bucket resolution.
  loadShard(shardBytes: Uint8Array): ShardLoadState;
  shardBucketFor(bundle_key: string, relative_path: string): number | null;
  shardState(): ShardLoadState;

  // Bundle registration and atomic mutations (synchronous).
  registerBundle(bundle: BundleRegistration): void;
  unregisterBundle(bundle_key: string): SyncReport;
  upsertDocument(bundle_key: string, relative_path: string, content: string): MutationReport;
  removeDocument(bundle_key: string, relative_path: string): MutationReport;
  upsertArtifact(bundle_key: string, relative_path: string): MutationReport;
  removeArtifact(bundle_key: string, relative_path: string): MutationReport;
  replaceBundle(bundle_key: string, documents: readonly DocumentInput[]): MutationReport;
  applyBatch(ops: readonly MutationOp[]): MutationReport;

  // Compressed snapshot export (default compression: "deflate", include_source_text: true).
  toSnapshot(options?: SnapshotOptions): Uint8Array;
  toShardedSnapshot(options?: ShardedSnapshotOptions): ShardedSnapshotBundle;

  // Search and inspection (synchronous, bounded to 64 KiB JSON contract).
  lookup(request: LookupRequest): LookupResult;
  search(request: SearchRequest): SearchResult;
  relations(request: RelationsRequest): RelationsResult;
  read(request: ReadRequest): ReadResult;
  status(request?: StatusRequest): StatusResult;
  diagnostics(request?: DiagnosticsRequest): DiagnosticsResult;

  dispose(): void;
  [Symbol.dispose](): void;
}
```

### Parallel sharded loading (`loadShardedIndex`)

`ShardedLoadOptions` accepts `concurrency` (default `6`), `source_mode` (`"eager" | "lazy" | "none"`, default `"eager"`), `load_deps` (`boolean`, default `false` for read-only web clients), `fetch` (custom fetcher for tests/Service Workers), `signal` (`AbortSignal`), and `on_stage_ready(stage: "meta" | "regions" | "source", index: OkfIndex)`.

1. Fetches `manifest.osnm`, instantiates `OkfIndex.fromShardManifest()`, and verifies `VersionVector`.
2. Fetches all `meta-*` shards concurrently (up to `concurrency`), loads them, and fires `on_stage_ready("meta", index)` so `lookup`, `relations`, `status`, and metadata search become interactive before body regions arrive.
3. Fetches all `regions-*` shards concurrently, loads them, and fires `on_stage_ready("regions", index)` for full ranked body search.
4. When `source_mode === "eager"`, fetches all `source-*` shards concurrently; when `"lazy"`, callers resolve `index.shardBucketFor(bundle_key, relative_path)` and fetch/call `index.loadShard()` only for the specific bucket(s) needed by top-k excerpts or `read`.

### Optional Node.js helpers (`okf-search-wasm/node`)

`indexDirectory(index, bundle_key, root_dir, policy?)`, `saveSnapshot(index, file_path, options?)`, `loadSnapshot(file_path)`, `saveShardedSnapshot(index, dir_path, options?)`, and `loadShardedSnapshotFromDir(dir_path, options?)` operate over `node:fs/promises` without following symlinks and use atomic `.tmp` + rename writes.

---

## Web Worker and Service Worker integration guidance

`okf-search-wasm` stays worker-agnostic so applications retain control over thread scheduling and caching. Recommended host patterns for large corpora (such as `inkling-research-graph` at 23,818 documents):

### Dedicated Web Worker pattern (off-main-thread search & shard hydration)

- Instantiate `initOkfSearch()` and `OkfIndex` inside a dedicated ES module worker (`new Worker(new URL('./okf.worker.ts', import.meta.url), { type: 'module' })`) so parsing, shard decompression, and BM25 ranking never block UI frames.
- Send typed request-ID messages (`{ id, op: 'loadSharded' | 'search' | 'lookup' | 'read' | 'upsert', payload }`) over `postMessage`. When transferring raw `.osnp` or `.osns` bytes between main thread and worker, pass `[bytes.buffer]` in the `Transferable` list for zero-copy handoff.
- For ultra-large bundles, parallel worker pools may pre-decompress `deflate` `.osns` shard bodies via browser `DecompressionStream('deflate-raw')` (preserving the `OKFSNS01` verification header or verifying the BLAKE3 digest) before posting buffers into the index-owning worker.

### Service Worker + Cache API pattern (immutable shard caching & offline search)

- Serve content-addressed `*-<blake3_16>.osns` shard files with `Cache-Control: public, max-age=31536000, immutable` and `manifest.osnm` with `Cache-Control: no-cache` (or short `max-age`).
- In the Service Worker `fetch` handler:
  1. Match `manifest.osnm` with **network-first (fallback to cache)** so clients discover newly published generations promptly while staying offline-capable.
  2. Match `*.osns` shards with **cache-first** inside a named Cache Storage bucket (`okf-shards-v1`); because filenames include their BLAKE3 prefix, hits never serve stale bytes and incremental corpus updates download only changed buckets.
  3. After a new `manifest.osnm` activates, sweep cached `*.osns` URLs not listed in the active manifest's `shards[]` to bound browser storage quota.

---

## WASM boundary, memory, and build settings

- Structured requests and responses cross `wasm-bindgen` as compact UTF-8 JSON strings (`valibot`-validated in TS and revalidated in Rust core) so WASM obeys the exact 64 KiB `RESPONSE_BYTES_MAX` ceiling and canonical `snake_case` schema. Raw documents pass as UTF-8 strings; snapshots and shards pass as raw `Uint8Array` views.
- When `as_of` is omitted on a JS query, `packages/okf-search-wasm` injects `new Date().toISOString()` before calling WASM so `crates/wasm` never reads ambient JS `Date`.
- `OkfIndex.dispose()` / `[Symbol.dispose]()` frees WASM linear memory deterministically; subsequent calls throw `OkfSearchError` (`code: "invalid_request"`).
- `crates/wasm` compiles with `opt-level = "z"`, `lto = "thin"`, `codegen-units = 1`, `panic = "abort"`. `packages/okf-search-wasm` builds with Vite+ (`vp pack`), checks with `vp check` and `knip --strict`, and tests in Node.js + **Vitest Browser Mode** (`vp test`).

---

## Implementation layout

```
crates/wasm/
├── Cargo.toml                 crate-type = ["cdylib", "rlib"]; zero native store deps
└── src/
    ├── lib.rs                 WasmOkfIndex #[wasm_bindgen] exports & JSON/Uint8Array boundary
    └── error.rs               CoreError -> ErrorEnvelope JSON conversion

packages/okf-search-wasm/
├── package.json               Pure-ESM exports (browser, node, ./node, ./wasm)
├── vite.config.ts             Vite+ config (Oxfmt, Oxlint, Vitest + Browser Mode, vp pack)
├── knip.json                  Strict unused file/export/dependency config
├── tsconfig.json              Strict TS config (ES2022, verbatimModuleSyntax)
├── src/
│   ├── index.ts               OkfIndex, loadShardedIndex, OkfSearchError, snake_case types
│   ├── web.ts                 Browser initOkfSearch + re-exports (zero node:*)
│   ├── node-entry.ts          Node.js default initOkfSearch + re-exports
│   ├── node.ts                Node fs helpers (indexDirectory, save/load single & sharded)
│   ├── schema.ts              valibot validators matching canonical-types.schema.json
│   └── assert.ts              Tiger-style invariant() and assertNever()
└── tests/
    ├── index.test.ts          Mutation, OSNP + OSNM/OSNS round-trip, search, disposal
    ├── web-loader.test.ts     Vitest Browser Mode: parallel HTTP shard load + Worker test
    └── node-helpers.test.ts   Node directory indexing and atomic snapshot file tests
```

---

## Assumptions and open questions

**Assumptions**

- Target browsers and Node.js 22+ LTS runtimes support WebAssembly 1.0 (core), `TextEncoder`/`TextDecoder`, `Uint8Array`, ES2022 modules, and `fetch`.
- Host applications manage browser persistence (Cache API, IndexedDB, OPFS) and Worker lifecycle around `OkfIndex`.

**Decisions**

- *npm package name and pure ESM.* **Publish `okf-search-wasm` as pure ESM only.** Modern browsers and Node 20+/22+ LTS support ESM natively, avoiding dual CJS/ESM bundle bloat and `.wasm` URL resolution hacks.
- *Boundary validation and casing.* **Use `valibot` with canonical `snake_case` wire types.** `valibot` minimizes browser bundle overhead and `snake_case` preserves one-to-one fidelity with `canonical-types.schema.json` and CLI JSON.
- *Worker-agnostic SDK with documented patterns.* **Keep `OkfIndex` worker-agnostic and document Web Worker and Service Worker patterns.** Applications differ in bundler worker transforms and cache eviction rules, while `loadShardedIndex` + `Transferable` `Uint8Array` + immutable `.osns` shard URLs make host wrapping straightforward.
- *Vite+ (`vp`) and `knip` toolchain with Vitest Browser Mode.* **Standardize TS linting, formatting, packaging, dead-code checks, and real-browser WASM tests on Vite+ and `knip`.** Consolidates configuration into `vite.config.ts` and validates the real browser loader rather than Node-only mocks.

**Open questions**

- *WASM binary size ceiling.* What target gzipped `.wasm` size ceiling should CI enforce once initial implementation and planned performance optimization passes settle?
