# 06 — WebAssembly Build and Universal JS/TS SDK

**Status:** Draft · **Date:** 2026-12-05 · **Owner:** Ant Stanley · **Scope:** okf-search

This page specifies the WebAssembly adapter crate (`okf-search-wasm`) and the universal TypeScript wrapper (`packages/okf-search`) usable in both **Node.js** and **Web browsers**. It reuses the exact pure-Rust core, OKF parser, in-memory store, and portable `OSNP` snapshot format defined in [02-okf-parsing-and-resolution.md](02-okf-parsing-and-resolution.md) through [04-retrieval-and-evidence.md](04-retrieval-and-evidence.md).

---

## Responsibilities

1. **`okf-search-wasm` (Rust `wasm-bindgen` crate):** Compile `okf-search-core`, `okf-search-parser`, and `okf-search-types` to `wasm32-unknown-unknown` with zero C toolchains, exposing `WasmOkfIndex` for creating, mutating, snapshotting, and querying OKF indexes.
2. **`packages/okf-search` (TypeScript ESM package):** Provide universal module initialization across Node.js and Web browsers, validate inbound options at the JS boundary, expose a strictly typed `OkfIndex` API with deterministic memory disposal, and offer optional Node.js filesystem helpers under a dedicated subpath export.

This subsystem does **not** own: parsing or search semantics in TypeScript, browser storage orchestration (IndexedDB/OPFS/Cache API belong to the host app), or native filesystem watching.

---

## Architecture and runtime loading

```
  Browser / Web Worker / Edge              Node.js App (ESM / TS)
  ┌──────────────────────────┐             ┌─────────────────────────────────┐
  │ import { initOkfSearch,  │             │ import { initOkfSearch,         │
  │   OkfIndex } from        │             │   OkfIndex } from 'okf-search'  │
  │   'okf-search'           │             │ import { indexDirectory,        │
  │   (browser export)       │             │   saveSnapshot } from           │
  └────────────┬─────────────┘             │   'okf-search/node'             │
               │                           └────────────────┬────────────────┘
               │ WebAssembly.instantiateStreaming           │ node:fs/promises
               │ or Uint8Array / Module                     │ readFile -> wasm
               └─────────────────────┬──────────────────────┘
                                     ▼
                       ┌───────────────────────────┐
                       │  okf_search_wasm_bg.wasm  │  (wasm32-unknown-unknown)
                       │  wasm-bindgen glue        │  zero C, zero WASI,
                       │  MemoryStore + OkfParser  │  zero ambient Date/FS
                       └───────────────────────────┘
```

### Package `exports` map (`packages/okf-search/package.json`)

```json
{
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

- The universal `"."` entry (`web.js`) imports **zero** `node:*` built-in modules so Vite, esbuild, Rollup, Webpack, and native browser `<script type="module">` load it without polyfills.
- `initOkfSearch(source?)` is idempotent and concurrency-safe (concurrent calls share one in-flight promise).
  - In **Web** (`browser` / `default` condition): accepts `URL | RequestInfo | Response | BufferSource | WebAssembly.Module`. When omitted, resolves `new URL('../wasm/okf_search_wasm_bg.wasm', import.meta.url)` and calls `WebAssembly.instantiateStreaming` with `ArrayBuffer` fallback when MIME type is not `application/wasm`.
  - In **Node.js** (`node` condition): accepts `URL | BufferSource | WebAssembly.Module`. When omitted, reads the colocated `.wasm` file via `node:fs/promises` relative to `import.meta.url` and instantiates it with `WebAssembly.instantiate`.
- Calling `OkfIndex.create()` or `OkfIndex.fromSnapshot()` before `initOkfSearch()` completes throws `OkfSearchError` with `code: "invalid_config"`.

---

## TypeScript API contract

```ts
export type WasmSource =
  | URL
  | RequestInfo
  | Response
  | BufferSource
  | WebAssembly.Module;

export function initOkfSearch(source?: WasmSource): Promise<void>;

export class OkfIndex implements Disposable {
  static create(options?: CreateIndexOptions): OkfIndex;
  static fromSnapshot(bytes: Uint8Array, options?: OpenSnapshotOptions): OkfIndex;

  // Bundle registration and index mutation (synchronous, atomic per call).
  registerBundle(bundle: BundleRegistration): void;
  unregisterBundle(bundleKey: string): SyncReport;
  upsertDocument(bundleKey: string, relativePath: string, content: string): MutationReport;
  removeDocument(bundleKey: string, relativePath: string): MutationReport;
  upsertArtifact(bundleKey: string, relativePath: string): MutationReport;
  removeArtifact(bundleKey: string, relativePath: string): MutationReport;
  replaceBundle(bundleKey: string, documents: readonly DocumentInput[]): MutationReport;
  applyBatch(ops: readonly MutationOp[]): MutationReport;

  // Portable binary snapshot export (OSNP v1; default include_source: true).
  toSnapshot(options?: SnapshotOptions): Uint8Array;

  // Search and inspection (synchronous, bounded to 64 KiB JSON contract).
  lookup(request: LookupRequest): LookupResult;
  search(request: SearchRequest): SearchResult;
  relations(request: RelationsRequest): RelationsResult;
  read(request: ReadRequest): ReadResult;
  status(request?: StatusRequest): StatusResult;
  diagnostics(request?: DiagnosticsRequest): DiagnosticsResult;

  // Deterministic WASM heap release.
  dispose(): void;
  [Symbol.dispose](): void;
}

export class OkfSearchError extends Error {
  readonly code: ErrorCode;
  readonly details?: Record<string, unknown>;
}
```

### Optional Node.js helpers (`okf-search/node`)

```ts
export function indexDirectory(
  index: OkfIndex,
  bundleKey: string,
  rootDir: string,
  policy?: AdmissionPolicy,
): Promise<MutationReport>;

export function saveSnapshot(
  index: OkfIndex,
  filePath: string,
  options?: SnapshotOptions,
): Promise<void>;

export function loadSnapshot(
  filePath: string,
  options?: OpenSnapshotOptions,
): Promise<OkfIndex>;
```

- `indexDirectory` walks `rootDir` using `node:fs/promises` without following symlinks, applies `AdmissionPolicy` (excluding hidden/ignored paths as configured, cataloging non-Markdown files as artifacts, enforcing `DOCUMENT_BYTES_MAX` and `CORPUS_FILES_MAX`), and commits the bundle via `replaceBundle`.
- `saveSnapshot` writes to `<filePath>.tmp` and renames atomically to prevent truncated snapshot files.

---

## WASM boundary, memory, and error semantics

### Crossing the `wasm-bindgen` boundary

- Request and response DTOs cross `crates/wasm` as compact UTF-8 JSON strings validated against `canonical-types.schema.json` on both sides (`packages/okf-search` validates inputs before crossing; `crates/wasm` revalidates all requests via core before execution). Passing compact JSON avoids complex `JsValue` structural reflection, enforces the exact 64 KiB `RESPONSE_BYTES_MAX` cap identically to native Rust and CLI, and guarantees zero `undefined`-vs-`null` discrepancies.
- Bulk document content (`upsertDocument`, `replaceBundle`) passes strings directly; portable snapshots (`toSnapshot`, `fromSnapshot`) pass raw `Uint8Array` views (`&[u8]` / `Vec<u8>`) without base64 overhead.
- Wall-clock injection: whenever a caller omits `as_of` on `search`, `lookup`, `relations`, or `status`, `packages/okf-search` supplies `new Date().toISOString()` as an explicit RFC 3339 string so `crates/wasm` never calls ambient JS `Date.now()` inside core logic.

### Memory lifecycle and bounds

- `WasmOkfIndex` owns a Rust `MemoryIndex` inside WASM linear memory. `OkfIndex.dispose()` (and `using index = OkfIndex.create()` via `Symbol.dispose`) immediately calls `wasmHandle.free()` and marks the wrapper disposed.
- Any method invoked on a disposed `OkfIndex` throws `OkfSearchError` (`code: "invalid_request"`) rather than triggering a WASM null-pointer panic.
- A `FinalizationRegistry` safety net may free leaked handles on GC if supported by the runtime, but explicit `dispose()` is the documented contract.
- `crates/wasm` compiles with `opt-level = "z"`, `lto = "thin"`, `codegen-units = 1`, and `panic = "abort"`. Snapshot import enforces `WASM_SNAPSHOT_BYTES_MAX` (64 MiB default) before allocating inside 32-bit WASM linear memory.
- Every Rust `Error` serializes to `ErrorEnvelope` JSON; `packages/okf-search` parses it and throws `OkfSearchError` preserving `code` and `details`.

---

## Implementation layout

```
crates/wasm/
├── Cargo.toml                 crate-type = ["cdylib", "rlib"]; zero native store deps
└── src/
    ├── lib.rs                 WasmOkfIndex #[wasm_bindgen] exports & JSON boundary
    └── error.rs               CoreError -> ErrorEnvelope JSON conversion

packages/okf-search/
├── package.json               Dual ESM exports (browser, node, ./node, ./wasm)
├── tsconfig.json              Strict TS config (ES2022, verbatimModuleSyntax)
├── src/
│   ├── index.ts               Shared OkfIndex class, OkfSearchError, types
│   ├── web.ts                 Browser/universal initOkfSearch + re-exports
│   ├── node-entry.ts          Node.js default initOkfSearch + re-exports
│   ├── node.ts                Node filesystem helpers (indexDirectory, save/loadSnapshot)
│   ├── schema.ts              Runtime boundary validators matching canonical-types.schema.json
│   └── assert.ts              Tiger-style invariant() and assertNever() helpers
└── tests/
    ├── index.test.ts          Mutation, snapshot round-trip, search, error, disposal tests
    ├── web-loader.test.ts     Web init paths (Uint8Array, Response, URL) without node:*
    └── node-helpers.test.ts   indexDirectory (no-symlink, exclusions) + snapshot file tests
```

---

## Assumptions and open questions

**Assumptions**

- Target browsers and Node.js LTS runtimes support WebAssembly 1.0 (core), `TextEncoder`/`TextDecoder`, `Uint8Array`, and ES2022 modules.
- Host applications in browsers decide their own persistence mechanism (IndexedDB, OPFS, HTTP CDN, Service Worker cache) for `Uint8Array` snapshots.

**Decisions**

- *JSON strings + `Uint8Array` across the WASM boundary.* **Pass structured requests/responses as compact UTF-8 JSON and snapshots as `Uint8Array`.** Compact JSON keeps WASM results byte-for-byte identical to the CLI and Rust library, avoids slow JS-object reflection via `serde-wasm-bindgen`, and preserves exact 64 KiB payload fitting.
- *Explicit async `initOkfSearch()` with synchronous `OkfIndex` methods.* **Isolate async WASM instantiation to module boot so index mutations and queries stay synchronous.** Browsers forbid synchronous compilation of `.wasm` binaries larger than 4 KiB on the main thread, while synchronous queries keep UI/server call sites simple and deterministic.
- *Dedicated `okf-search/node` subpath for filesystem helpers.* **Keep the default `"."` entry free of `node:*` imports.** Bundlers targeting browsers fail or emit bloated polyfills when a shared module statically imports `node:fs`.

**Open questions**

- *Web Worker helper.* Should `packages/okf-search` stay main-thread/worker-agnostic (host decides whether to run `OkfIndex` inside a Web Worker) or ship an optional worker client wrapper later?
- *WASM binary size budget.* What target gzipped `.wasm` size ceiling (for example, ≤ 500 KiB gzipped) should CI enforce via a build-size check after M1 compiles?
- *CommonJS (`require`) compatibility.* Does any target Node.js consumer require dual CJS + ESM output, or is pure ESM (Node 20+/22+ LTS with `require(esm)` support) sufficient?
