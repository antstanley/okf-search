/**
 * Pure-ESM universal core for `okf-search-wasm` (zero `node:*` imports).
 *
 * Exposes `OkfIndex`, `OkfSearchError`, `loadShardedIndex`, and canonical `snake_case` wire types
 * validated at runtime with `valibot`.
 */

import * as v from 'valibot';
import initWasm, { type InitInput, WasmOkfIndex } from '../wasm/okf_search_wasm.js';
import { assertNever, invariant } from './assert.js';
import {
  type BundleRegistration,
  BundleRegistrationSchema,
  BundleKeySchema,
  type CreateIndexOptions,
  CreateIndexOptionsSchema,
  type DiagnosticsRequest,
  DiagnosticsRequestSchema,
  type DiagnosticsResult,
  DiagnosticsResultSchema,
  type DocumentInput,
  DocumentInputSchema,
  type ErrorCode,
  ErrorEnvelopeSchema,
  isSafeShardFileName,
  type LookupRequest,
  LookupRequestSchema,
  type LookupResult,
  LookupResultSchema,
  type MutationOp,
  MutationOpSchema,
  type MutationReport,
  type OpenSnapshotOptions,
  type ReadRequest,
  ReadRequestSchema,
  type ReadResult,
  ReadResultSchema,
  type RelationsRequest,
  RelationsRequestSchema,
  type RelationsResult,
  RelationsResultSchema,
  RelativePathSchema,
  SHARD_CONCURRENCY_DEFAULT,
  SHARD_CONCURRENCY_MAX,
  SNAPSHOT_BYTES_MAX,
  type SearchRequest,
  SearchRequestSchema,
  type SearchResult,
  SearchResultSchema,
  type ShardDescriptor,
  ShardDescriptorSchema,
  type ShardLoadState,
  ShardLoadStateSchema,
  type ShardManifest,
  ShardManifestSchema,
  type ShardedSnapshotOptions,
  ShardedSnapshotOptionsSchema,
  type SnapshotOptions,
  SnapshotOptionsSchema,
  type StatusRequest,
  StatusRequestSchema,
  type StatusResult,
  StatusResultSchema,
  type SyncReport,
  SyncReportSchema,
} from './schema.js';

export type {
  AdmissionPolicy,
  AdmissionPolicyInput,
  BundleRegistration,
  CountPrecision,
  Coverage,
  CreateIndexOptions,
  DiagnosticsRequest,
  DiagnosticsResult,
  DocumentInput,
  ErrorCode,
  ErrorEnvelope,
  Excerpt,
  LineSpan,
  LookupRequest,
  LookupResult,
  MutationOp,
  MutationReport,
  OpenSnapshotOptions,
  QueryFilters,
  ReadRequest,
  ReadResult,
  ReadTarget,
  RelationsRequest,
  RelationsResult,
  ResultContext,
  SearchItem,
  SearchRequest,
  SearchResult,
  ShardDescriptor,
  ShardLoadState,
  ShardManifest,
  ShardRole,
  ShardedSnapshotOptions,
  SnapshotCompression,
  SnapshotOptions,
  SourceSpan,
  StatusRequest,
  StatusResult,
  StoreCounts,
  SyncReport,
  Truncation,
  VersionVector,
} from './schema.js';

/** Accepted WebAssembly binary or URL input for `initOkfSearch`. */
export type WasmSource = URL | RequestInfo | Response | BufferSource | WebAssembly.Module;

/** One independently compressed `.osns` shard returned by `toShardedSnapshot`. */
export interface ShardedFile {
  readonly descriptor: ShardDescriptor;
  readonly bytes: Uint8Array;
}

/** Complete sharded export bundle (`manifest.osnm` + `.osns` shards). */
export interface ShardedSnapshotBundle {
  readonly manifest: ShardManifest;
  readonly manifest_bytes: Uint8Array;
  readonly shards: readonly ShardedFile[];
}

/** Progressive hydration stage reported to `ShardedLoadOptions.on_stage_ready`. */
export type LoadStage = 'meta' | 'regions' | 'source';

/** Source shard loading strategy for `loadShardedIndex`. */
export type SourceLoadMode = 'eager' | 'lazy' | 'none';

/** Options controlling parallel sharded HTTP loading via `loadShardedIndex`. */
export interface ShardedLoadOptions {
  /** Maximum concurrent shard fetches (`1..=16`, default `6`). */
  readonly concurrency?: number;
  /** Whether `source-*` shards load eagerly, lazily on demand, or not at all (`"eager"` default). */
  readonly source_mode?: SourceLoadMode;
  /** Whether to load `deps-*` shards for subsequent in-memory mutations (`false` default). */
  readonly load_deps?: boolean;
  /** Custom `fetch` implementation for tests, workers, or Service Worker caches. */
  readonly fetch?: typeof globalThis.fetch;
  /** Optional cancellation signal aborting in-flight manifest or shard fetches. */
  readonly signal?: AbortSignal;
  /** Stage readiness callback invoked once all shards of a stage finish loading. */
  readonly on_stage_ready?: (stage: LoadStage, index: OkfIndex) => void;
}

/** Typed boundary error mirroring `ErrorEnvelope` from `canonical-types.schema.json`. */
export class OkfSearchError extends Error {
  readonly code: ErrorCode;
  readonly details: Record<string, unknown> | undefined;

  constructor(code: ErrorCode, message: string, details?: Record<string, unknown>) {
    super(message);
    this.name = 'OkfSearchError';
    this.code = code;
    this.details = details;
  }
}

let wasmReady = false;
let wasmInitPromise: Promise<void> | null = null;

/** Internal helper shared by `web.ts` and `node-entry.ts` for idempotent WASM initialization. */
export function initWasmWithResolver(
  source: WasmSource | undefined,
  resolveDefault: () => Promise<InitInput> | InitInput,
): Promise<void> {
  if (wasmReady) {
    return Promise.resolve();
  }
  if (wasmInitPromise !== null) {
    return wasmInitPromise;
  }
  const pending = (async (): Promise<void> => {
    const input = source ?? (await resolveDefault());
    await initWasm({ module_or_path: input });
    wasmReady = true;
  })();
  wasmInitPromise = pending.catch((err: unknown) => {
    wasmInitPromise = null;
    throw translateWasmError(err);
  });
  return wasmInitPromise;
}

/** Returns `true` once `initOkfSearch()` has completed successfully. */
export function isWasmInitialized(): boolean {
  return wasmReady;
}

function ensureWasmReady(): void {
  if (!wasmReady) {
    throw new OkfSearchError(
      'invalid_config',
      'okf-search-wasm is not initialized; await initOkfSearch() before creating an OkfIndex',
    );
  }
}

function validateInput<S extends v.BaseSchema<unknown, unknown, v.BaseIssue<unknown>>>(
  schema: S,
  value: unknown,
  label: string,
): v.InferOutput<S> {
  const parsed = v.safeParse(schema, value);
  if (!parsed.success) {
    const first = parsed.issues[0];
    const msg = first ? `${label}: ${first.message}` : `invalid ${label}`;
    throw new OkfSearchError('invalid_request', msg);
  }
  return parsed.output;
}

function decodeOutput<S extends v.BaseSchema<unknown, unknown, v.BaseIssue<unknown>>>(
  schema: S,
  rawJson: string,
  label: string,
): v.InferOutput<S> {
  invariant(rawJson.length > 0, `empty JSON returned from WASM for ${label}`);
  let parsedJson: unknown;
  try {
    parsedJson = JSON.parse(rawJson);
  } catch (err: unknown) {
    throw new OkfSearchError('io_error', `malformed JSON from WASM (${label}): ${String(err)}`);
  }
  const checked = v.safeParse(schema, parsedJson);
  if (!checked.success) {
    const first = checked.issues[0];
    invariant(
      false,
      `WASM output violated ${label} schema: ${first ? first.message : 'unknown issue'}`,
    );
  }
  return checked.output;
}

function translateWasmError(err: unknown): OkfSearchError {
  if (err instanceof OkfSearchError) {
    return err;
  }
  if (typeof err === 'string') {
    try {
      const parsed: unknown = JSON.parse(err);
      const checked = v.safeParse(ErrorEnvelopeSchema, parsed);
      if (checked.success) {
        return new OkfSearchError(
          checked.output.code,
          checked.output.message,
          checked.output.details ?? undefined,
        );
      }
    } catch {
      // Fall through to generic message below.
    }
    return new OkfSearchError('io_error', err);
  }
  if (err instanceof Error) {
    return new OkfSearchError('io_error', err.message);
  }
  return new OkfSearchError('io_error', String(err));
}

function callWasm<T>(fn: () => T): T {
  try {
    return fn();
  } catch (err: unknown) {
    throw translateWasmError(err);
  }
}

const RawShardedObjectSchema = v.object({
  manifest_json: v.string(),
  manifest_bytes: v.instance(Uint8Array),
  shards: v.array(
    v.object({
      descriptor_json: v.string(),
      bytes: v.instance(Uint8Array),
    }),
  ),
});

/**
 * In-memory OKF v0.2 knowledge index backed by WebAssembly (`WasmOkfIndex`).
 *
 * Always call `dispose()` (or use `using index = ...`) when finished so WASM linear memory is
 * reclaimed deterministically.
 */
export class OkfIndex implements Disposable {
  private inner: WasmOkfIndex | null;
  private readonly defaultAsOf: string | undefined;

  private constructor(inner: WasmOkfIndex, defaultAsOf?: string) {
    this.inner = inner;
    this.defaultAsOf = defaultAsOf;
  }

  /** Creates a new empty `OkfIndex`. */
  static create(options?: CreateIndexOptions): OkfIndex {
    ensureWasmReady();
    const validated = options ? validateInput(CreateIndexOptionsSchema, options, 'options') : {};
    const inner = callWasm(() => WasmOkfIndex.create(JSON.stringify(validated)));
    return new OkfIndex(inner, validated.as_of);
  }

  /** Reconstructs an `OkfIndex` from verified compressed single-file `OSNP` bytes. */
  static fromSnapshot(bytes: Uint8Array, options?: OpenSnapshotOptions): OkfIndex {
    ensureWasmReady();
    if (!(bytes instanceof Uint8Array)) {
      throw new OkfSearchError('invalid_request', 'snapshot bytes must be a Uint8Array');
    }
    if (bytes.byteLength === 0 || bytes.byteLength > SNAPSHOT_BYTES_MAX) {
      throw new OkfSearchError(
        'corrupt_snapshot',
        `snapshot length ${bytes.byteLength} outside 1..=${SNAPSHOT_BYTES_MAX}`,
      );
    }
    const validated = options ? validateInput(CreateIndexOptionsSchema, options, 'options') : {};
    const inner = callWasm(() => WasmOkfIndex.fromSnapshot(bytes, JSON.stringify(validated)));
    return new OkfIndex(inner, validated.as_of);
  }

  /** Initializes a progressively hydrating sharded index from `manifest.osnm` bytes. */
  static fromShardManifest(manifestBytes: Uint8Array): OkfIndex {
    ensureWasmReady();
    if (!(manifestBytes instanceof Uint8Array)) {
      throw new OkfSearchError('invalid_request', 'manifestBytes must be a Uint8Array');
    }
    const inner = callWasm(() => WasmOkfIndex.fromShardManifest(manifestBytes));
    return new OkfIndex(inner);
  }

  private live(): WasmOkfIndex {
    if (this.inner === null) {
      throw new OkfSearchError('invalid_request', 'OkfIndex has been disposed');
    }
    return this.inner;
  }

  /** Verifies and hydrates one `.osns` shard frame into this sharded index. */
  loadShard(shardBytes: Uint8Array): ShardLoadState {
    if (!(shardBytes instanceof Uint8Array)) {
      throw new OkfSearchError('invalid_request', 'shardBytes must be a Uint8Array');
    }
    const raw = callWasm(() => this.live().loadShard(shardBytes));
    return decodeOutput(ShardLoadStateSchema, raw, 'ShardLoadState');
  }

  /** Returns the deterministic hash bucket for `(bundle_key, relative_path)` if sharded. */
  shardBucketFor(bundle_key: string, relative_path: string): number | null {
    const bk = validateInput(BundleKeySchema, bundle_key, 'bundle_key');
    const rp = validateInput(RelativePathSchema, relative_path, 'relative_path');
    const bucket = callWasm(() => this.live().shardBucketFor(bk, rp));
    return bucket === undefined ? null : bucket;
  }

  /** Returns the current progressive shard load status (or `null` when not sharded). */
  shardState(): ShardLoadState | null {
    const raw = callWasm(() => this.live().shardState());
    return decodeOutput(v.nullable(ShardLoadStateSchema), raw, 'ShardLoadState');
  }

  /** Registers a new bundle namespace in this index. */
  registerBundle(bundle: BundleRegistration): void {
    const validated = validateInput(BundleRegistrationSchema, bundle, 'bundle');
    const nowIso = new Date().toISOString();
    callWasm(() => this.live().registerBundle(JSON.stringify(validated), nowIso));
  }

  /** Removes a registered bundle namespace and all its derived entities. */
  unregisterBundle(bundle_key: string): SyncReport {
    const bk = validateInput(BundleKeySchema, bundle_key, 'bundle_key');
    const nowIso = new Date().toISOString();
    const raw = callWasm(() => this.live().unregisterBundle(bk, nowIso));
    return decodeOutput(SyncReportSchema, raw, 'SyncReport');
  }

  /** Parses, resolves, and upserts one UTF-8 OKF document atomically. */
  upsertDocument(bundle_key: string, relative_path: string, content: string): MutationReport {
    const bk = validateInput(BundleKeySchema, bundle_key, 'bundle_key');
    const rp = validateInput(RelativePathSchema, relative_path, 'relative_path');
    const text = validateInput(v.string(), content, 'content');
    const nowIso = new Date().toISOString();
    const raw = callWasm(() => this.live().upsertDocument(bk, rp, text, nowIso));
    return decodeOutput(SyncReportSchema, raw, 'MutationReport');
  }

  /** Deletes one document and repairs incoming dependents atomically. */
  removeDocument(bundle_key: string, relative_path: string): MutationReport {
    const bk = validateInput(BundleKeySchema, bundle_key, 'bundle_key');
    const rp = validateInput(RelativePathSchema, relative_path, 'relative_path');
    const nowIso = new Date().toISOString();
    const raw = callWasm(() => this.live().removeDocument(bk, rp, nowIso));
    return decodeOutput(SyncReportSchema, raw, 'MutationReport');
  }

  /** Registers or refreshes one non-Markdown local artifact link target. */
  upsertArtifact(bundle_key: string, relative_path: string): MutationReport {
    const bk = validateInput(BundleKeySchema, bundle_key, 'bundle_key');
    const rp = validateInput(RelativePathSchema, relative_path, 'relative_path');
    const nowIso = new Date().toISOString();
    const raw = callWasm(() => this.live().upsertArtifact(bk, rp, nowIso));
    return decodeOutput(SyncReportSchema, raw, 'MutationReport');
  }

  /** Removes one non-Markdown local artifact link target. */
  removeArtifact(bundle_key: string, relative_path: string): MutationReport {
    const bk = validateInput(BundleKeySchema, bundle_key, 'bundle_key');
    const rp = validateInput(RelativePathSchema, relative_path, 'relative_path');
    const nowIso = new Date().toISOString();
    const raw = callWasm(() => this.live().removeArtifact(bk, rp, nowIso));
    return decodeOutput(SyncReportSchema, raw, 'MutationReport');
  }

  /** Atomically replaces one bundle's complete document set. */
  replaceBundle(bundle_key: string, documents: readonly DocumentInput[]): MutationReport {
    const bk = validateInput(BundleKeySchema, bundle_key, 'bundle_key');
    const docs = validateInput(v.array(DocumentInputSchema), documents, 'documents');
    const nowIso = new Date().toISOString();
    const raw = callWasm(() => this.live().replaceBundle(bk, JSON.stringify(docs), nowIso));
    return decodeOutput(SyncReportSchema, raw, 'MutationReport');
  }

  /** Applies multiple mutations in a single atomic generation commit. */
  applyBatch(ops: readonly MutationOp[]): MutationReport {
    const validated = validateInput(v.array(MutationOpSchema), ops, 'ops');
    const nowIso = new Date().toISOString();
    const raw = callWasm(() => this.live().applyBatch(JSON.stringify(validated), nowIso));
    return decodeOutput(SyncReportSchema, raw, 'MutationReport');
  }

  /** Exports a compressed single-file `OSNP` snapshot (`deflate` + source text default). */
  toSnapshot(options?: SnapshotOptions): Uint8Array {
    const validated = validateInput(SnapshotOptionsSchema, options ?? {}, 'SnapshotOptions');
    return callWasm(() => this.live().toSnapshot(JSON.stringify(validated)));
  }

  /** Exports a compressed sharded `OSNM`/`OSNS` bundle (`deflate` + source text default). */
  toShardedSnapshot(options?: ShardedSnapshotOptions): ShardedSnapshotBundle {
    const validated = validateInput(
      ShardedSnapshotOptionsSchema,
      options ?? {},
      'ShardedSnapshotOptions',
    );
    const rawObj: unknown = callWasm(() =>
      this.live().toShardedSnapshot(JSON.stringify(validated)),
    );
    const parsedObj = v.safeParse(RawShardedObjectSchema, rawObj);
    invariant(parsedObj.success, 'WASM toShardedSnapshot returned unexpected shape');

    const manifest = decodeOutput(
      ShardManifestSchema,
      parsedObj.output.manifest_json,
      'ShardManifest',
    );
    const shards: ShardedFile[] = parsedObj.output.shards.map((entry) => ({
      descriptor: decodeOutput(ShardDescriptorSchema, entry.descriptor_json, 'ShardDescriptor'),
      bytes: entry.bytes,
    }));
    invariant(shards.length === manifest.shards.length, 'shard list length must match manifest');
    return {
      manifest,
      manifest_bytes: parsedObj.output.manifest_bytes,
      shards,
    };
  }

  private resolveAsOf(explicit: string | undefined): string {
    return explicit ?? this.defaultAsOf ?? new Date().toISOString();
  }

  /** Executes exact or prefix navigation (`lookup`) with zero conceptual fallback. */
  lookup(request: LookupRequest): LookupResult {
    const validated = validateInput(LookupRequestSchema, request, 'LookupRequest');
    const payload = { ...validated, as_of: this.resolveAsOf(validated.as_of) };
    const raw = callWasm(() => this.live().lookup(JSON.stringify(payload)));
    return decodeOutput(LookupResultSchema, raw, 'LookupResult');
  }

  /** Executes ranked, positional (`phrase`/`near`), or literal search. */
  search(request: SearchRequest): SearchResult {
    const validated = validateInput(SearchRequestSchema, request, 'SearchRequest');
    const payload = { ...validated, as_of: this.resolveAsOf(validated.as_of) };
    const raw = callWasm(() => this.live().search(JSON.stringify(payload)));
    return decodeOutput(SearchResultSchema, raw, 'SearchResult');
  }

  /** Executes bounded authored graph traversal (`relations`) from an anchor entity. */
  relations(request: RelationsRequest): RelationsResult {
    const validated = validateInput(RelationsRequestSchema, request, 'RelationsRequest');
    const payload = { ...validated, as_of: this.resolveAsOf(validated.as_of) };
    const raw = callWasm(() => this.live().relations(JSON.stringify(payload)));
    return decodeOutput(RelationsResultSchema, raw, 'RelationsResult');
  }

  /** Executes hash-verified source slicing (`read`). */
  read(request: ReadRequest): ReadResult {
    const validated = validateInput(ReadRequestSchema, request, 'ReadRequest');
    const payload = { ...validated, as_of: this.resolveAsOf(validated.as_of) };
    const raw = callWasm(() => this.live().read(JSON.stringify(payload)));
    return decodeOutput(ReadResultSchema, raw, 'ReadResult');
  }

  /** Returns committed generation metadata, counts, coverage, and shard load state. */
  status(request?: StatusRequest): StatusResult {
    const validated = validateInput(StatusRequestSchema, request ?? {}, 'StatusRequest');
    const payload = { ...validated, as_of: this.resolveAsOf(validated.as_of) };
    const raw = callWasm(() => this.live().status(JSON.stringify(payload)));
    return decodeOutput(StatusResultSchema, raw, 'StatusResult');
  }

  /** Returns bounded conformance, metadata, and link/citation diagnostics. */
  diagnostics(request?: DiagnosticsRequest): DiagnosticsResult {
    const validated = validateInput(DiagnosticsRequestSchema, request ?? {}, 'DiagnosticsRequest');
    const raw = callWasm(() => this.live().diagnostics(JSON.stringify(validated)));
    return decodeOutput(DiagnosticsResultSchema, raw, 'DiagnosticsResult');
  }

  /** Releases WASM linear memory deterministically; subsequent calls throw `OkfSearchError`. */
  dispose(): void {
    if (this.inner !== null) {
      const handle = this.inner;
      this.inner = null;
      handle.dispose();
      handle.free();
    }
  }

  /** Explicit resource management hook (`using index = ...`). */
  [Symbol.dispose](): void {
    this.dispose();
  }
}

/**
 * Fetches `manifest.osnm` and parallel-loads `.osns` shards in three progressive stages
 * (`meta` -> `regions` -> optional `source` / `deps`) with bounded concurrency.
 */
export async function loadShardedIndex(
  manifestUrl: string | URL,
  options?: ShardedLoadOptions,
): Promise<OkfIndex> {
  ensureWasmReady();
  const fetchFn = options?.fetch ?? globalThis.fetch;
  invariant(typeof fetchFn === 'function', 'fetch implementation is required for loadShardedIndex');

  const rawConcurrency = options?.concurrency ?? SHARD_CONCURRENCY_DEFAULT;
  if (
    !Number.isInteger(rawConcurrency) ||
    rawConcurrency < 1 ||
    rawConcurrency > SHARD_CONCURRENCY_MAX
  ) {
    throw new OkfSearchError(
      'invalid_request',
      `concurrency must be an integer in 1..=${SHARD_CONCURRENCY_MAX}`,
    );
  }
  const sourceMode: SourceLoadMode = options?.source_mode ?? 'eager';
  const loadDeps = options?.load_deps ?? false;
  const baseUrl = resolveManifestUrl(manifestUrl);

  const manifestBytes = await fetchBytes(fetchFn, baseUrl, options?.signal);
  // Let Rust validate size, JSON, VersionVector (`incompatible_index`), and descriptors FIRST.
  const index = OkfIndex.fromShardManifest(manifestBytes);
  let manifest: ShardManifest;
  try {
    const parsedJson: unknown = JSON.parse(new TextDecoder().decode(manifestBytes));
    const checked = v.safeParse(ShardManifestSchema, parsedJson);
    if (!checked.success) {
      throw new OkfSearchError('corrupt_snapshot', 'manifest.osnm failed schema validation');
    }
    manifest = checked.output;
  } catch (err: unknown) {
    index.dispose();
    if (err instanceof OkfSearchError) {
      throw err;
    }
    throw new OkfSearchError('corrupt_snapshot', `invalid manifest.osnm JSON: ${String(err)}`);
  }

  try {
    await loadStageShards(
      index,
      manifest,
      'meta',
      baseUrl,
      fetchFn,
      rawConcurrency,
      options?.signal,
    );
    options?.on_stage_ready?.('meta', index);

    await loadStageShards(
      index,
      manifest,
      'regions',
      baseUrl,
      fetchFn,
      rawConcurrency,
      options?.signal,
    );
    options?.on_stage_ready?.('regions', index);

    if (loadDeps) {
      await loadStageShards(
        index,
        manifest,
        'deps',
        baseUrl,
        fetchFn,
        rawConcurrency,
        options?.signal,
      );
    }

    switch (sourceMode) {
      case 'eager': {
        const hasSourceShards = manifest.shards.some((d) => d.role === 'source');
        if (hasSourceShards) {
          await loadStageShards(
            index,
            manifest,
            'source',
            baseUrl,
            fetchFn,
            rawConcurrency,
            options?.signal,
          );
          options?.on_stage_ready?.('source', index);
        }
        break;
      }
      case 'lazy':
      case 'none':
        break;
      default:
        assertNever(sourceMode);
    }
    return index;
  } catch (err: unknown) {
    index.dispose();
    throw err;
  }
}

function resolveManifestUrl(manifestUrl: string | URL): URL {
  if (manifestUrl instanceof URL) {
    return manifestUrl;
  }
  try {
    const locationHref =
      typeof globalThis.location?.href === 'string' ? globalThis.location.href : undefined;
    return locationHref !== undefined ? new URL(manifestUrl, locationHref) : new URL(manifestUrl);
  } catch (err: unknown) {
    throw new OkfSearchError(
      'invalid_request',
      `invalid manifestUrl '${manifestUrl}': ${String(err)}`,
    );
  }
}

async function loadStageShards(
  index: OkfIndex,
  manifest: ShardManifest,
  role: 'meta' | 'regions' | 'deps' | 'source',
  baseUrl: URL,
  fetchFn: typeof globalThis.fetch,
  concurrency: number,
  signal: AbortSignal | undefined,
): Promise<void> {
  const descriptors = manifest.shards.filter((d) => d.role === role);
  if (descriptors.length === 0) {
    return;
  }
  for (const desc of descriptors) {
    if (!isSafeShardFileName(desc.file)) {
      throw new OkfSearchError('corrupt_snapshot', `unsafe shard file '${desc.file}'`);
    }
  }
  const frames = await fetchPool(descriptors, concurrency, (desc) =>
    fetchBytes(fetchFn, new URL(desc.file, baseUrl), signal),
  );
  invariant(frames.length === descriptors.length, 'fetched shard count must match descriptors');
  for (const frame of frames) {
    index.loadShard(frame);
  }
}

async function fetchBytes(
  fetchFn: typeof globalThis.fetch,
  url: URL,
  signal: AbortSignal | undefined,
): Promise<Uint8Array> {
  const init: RequestInit = signal ? { signal } : {};
  try {
    const res = await fetchFn(url, init);
    if (!res.ok) {
      throw new OkfSearchError('io_error', `HTTP ${res.status} fetching ${url.href}`);
    }
    const buf = await res.arrayBuffer();
    return new Uint8Array(buf);
  } catch (err: unknown) {
    if (err instanceof OkfSearchError) {
      throw err;
    }
    if (signal?.aborted) {
      throw new OkfSearchError('cancelled', `fetch aborted for ${url.href}`);
    }
    throw new OkfSearchError('io_error', `fetch failed for ${url.href}: ${String(err)}`);
  }
}

async function fetchPool<T, R>(
  items: readonly T[],
  concurrency: number,
  worker: (item: T) => Promise<R>,
): Promise<R[]> {
  invariant(concurrency >= 1, 'pool concurrency must be >= 1');
  const results = new Map<number, R>();
  let cursor = 0;

  async function runWorker(): Promise<void> {
    while (cursor < items.length) {
      const idx = cursor;
      cursor += 1;
      const item = items[idx];
      invariant(item !== undefined, 'pool index within bounds');
      results.set(idx, await worker(item));
    }
  }

  const workerCount = Math.min(concurrency, items.length);
  const workers: Promise<void>[] = [];
  for (let i = 0; i < workerCount; i += 1) {
    workers.push(runWorker());
  }
  await Promise.all(workers);

  const ordered: R[] = [];
  for (let i = 0; i < items.length; i += 1) {
    const val = results.get(i);
    invariant(val !== undefined, 'every pool slot must be populated');
    ordered.push(val);
  }
  return ordered;
}
