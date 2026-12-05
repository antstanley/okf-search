/**
 * Browser / default pure-ESM entry point for `okf-search-wasm` (zero `node:*` imports).
 */

import { initWasmWithResolver, type WasmSource } from './index.js';

/**
 * Initializes the WebAssembly module in browser, Web Worker, and edge runtimes.
 *
 * Idempotent and concurrency-safe: omitting `source` loads the colocated
 * `okf_search_wasm_bg.wasm` relative to `import.meta.url` via `WebAssembly.instantiateStreaming`
 * (with automatic `ArrayBuffer` fallback).
 */
export function initOkfSearch(source?: WasmSource): Promise<void> {
  return initWasmWithResolver(
    source,
    () => new URL('../wasm/okf_search_wasm_bg.wasm', import.meta.url),
  );
}

export {
  isWasmInitialized,
  loadShardedIndex,
  OkfIndex,
  OkfSearchError,
  type AdmissionPolicy,
  type AdmissionPolicyInput,
  type BundleRegistration,
  type CountPrecision,
  type Coverage,
  type CreateIndexOptions,
  type DiagnosticsRequest,
  type DiagnosticsResult,
  type DocumentInput,
  type ErrorCode,
  type ErrorEnvelope,
  type Excerpt,
  type LineSpan,
  type LoadStage,
  type LookupRequest,
  type LookupResult,
  type MutationOp,
  type MutationReport,
  type OpenSnapshotOptions,
  type QueryFilters,
  type ReadRequest,
  type ReadResult,
  type ReadTarget,
  type RelationsRequest,
  type RelationsResult,
  type ResultContext,
  type SearchItem,
  type SearchRequest,
  type SearchResult,
  type ShardDescriptor,
  type ShardedFile,
  type ShardedLoadOptions,
  type ShardedSnapshotBundle,
  type ShardedSnapshotOptions,
  type ShardLoadState,
  type ShardManifest,
  type ShardRole,
  type SnapshotCompression,
  type SnapshotOptions,
  type SourceLoadMode,
  type SourceSpan,
  type StatusRequest,
  type StatusResult,
  type StoreCounts,
  type SyncReport,
  type Truncation,
  type VersionVector,
  type WasmSource,
} from './index.js';
