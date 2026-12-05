/**
 * Node.js conditional export entry point (`"exports".".".node`) for `okf-search-wasm`.
 *
 * Automatically reads the colocated `.wasm` artifact via `node:fs/promises` when `initOkfSearch()`
 * is called without an explicit `source`.
 */

import { readFile } from 'node:fs/promises';
import { initWasmWithResolver, type WasmSource } from './index.js';

/**
 * Initializes the WebAssembly module in Node.js 22+ LTS runtimes.
 *
 * Idempotent and concurrency-safe: omitting `source` reads `../wasm/okf_search_wasm_bg.wasm`
 * from disk via `node:fs/promises`.
 */
export function initOkfSearch(source?: WasmSource): Promise<void> {
  return initWasmWithResolver(source, async () => {
    const wasmUrl = new URL('../wasm/okf_search_wasm_bg.wasm', import.meta.url);
    const bytes = await readFile(wasmUrl);
    return bytes;
  });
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
