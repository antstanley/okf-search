import * as v from 'valibot';
import { describe, test } from 'vitest';
import { initOkfSearch, loadShardedIndex, OkfIndex } from '../src/web.js';
import initWasm from '../wasm/okf_search_wasm.js';

const ShardServerInfoSchema = v.object({
  mode: v.picklist(['external', 'fallback']),
  manifestUrl: v.optional(v.string()),
  corpusName: v.optional(v.string()),
  sampleQuery: v.optional(v.string()),
  sampleBundleKey: v.optional(v.string()),
  sampleRelativePath: v.optional(v.string()),
});

const ManifestProbeSchema = v.object({
  shards: v.array(
    v.object({
      role: v.string(),
      bucket: v.number(),
      file: v.string(),
    }),
  ),
});

interface WorkerReply {
  readonly ok: boolean;
  readonly wasm_memory_bytes?: number;
  readonly docs?: number;
  readonly items?: number;
  readonly error?: string;
}

function workerRpc(
  worker: Worker,
  msg: object,
  transfer: Transferable[] = [],
): Promise<WorkerReply> {
  return new Promise((resolve, reject) => {
    const onMessage = (ev: MessageEvent<WorkerReply>): void => {
      worker.removeEventListener('message', onMessage);
      worker.removeEventListener('error', onError);
      if (!ev.data.ok) {
        reject(new Error(ev.data.error ?? 'worker command failed'));
        return;
      }
      resolve(ev.data);
    };
    const onError = (err: ErrorEvent): void => {
      worker.removeEventListener('message', onMessage);
      worker.removeEventListener('error', onError);
      reject(new Error(err.message));
    };
    worker.addEventListener('message', onMessage);
    worker.addEventListener('error', onError);
    worker.postMessage(msg, transfer);
  });
}

await initOkfSearch();
const wasmOut = await initWasm();

const infoRes = await fetch('/__okf_bench_shards/info.json');
const info = v.parse(ShardServerInfoSchema, await infoRes.json());

let manifestUrl: string;
let customFetch: typeof fetch | undefined;
let sampleQuery = 'margin revenue';
let sampleBundleKey = 'bench';
let sampleRelativePath = 'doc-0.md';
let fallbackSnapshot: Uint8Array | null = null;

if (info.mode === 'external' && info.manifestUrl) {
  manifestUrl = new URL(info.manifestUrl, window.location.origin).href;
  sampleQuery = info.sampleQuery ?? 'virtual memory logical token blocks vLLM serving';
  sampleBundleKey = info.sampleBundleKey ?? 'corpus';
  sampleRelativePath = info.sampleRelativePath ?? 'notes/papers/pagedattention.md';
} else {
  using builder = OkfIndex.create();
  builder.registerBundle({ bundle_key: 'bench' });
  const ops = Array.from({ length: 64 }, (_, i) => ({
    op: 'upsert_document' as const,
    bundle_key: 'bench',
    relative_path: `doc-${i}.md`,
    content: `---\ntype: Metric\ntitle: Metric ${i}\ntags: [finance]\n---\nBrowser benchmark revenue and margin body ${i}.\n`,
  }));
  builder.applyBatch(ops);
  fallbackSnapshot = builder.toSnapshot({ compression: 'deflate', include_source_text: true });
  const sharded = builder.toShardedSnapshot({
    compression: 'deflate',
    include_source_text: true,
    include_deps: false,
  });
  manifestUrl = 'https://bench.local/bundle/manifest.osnm';
  const urlMap = new Map<string, Uint8Array>();
  urlMap.set(manifestUrl, sharded.manifest_bytes);
  for (const shard of sharded.shards) {
    urlMap.set(`https://bench.local/bundle/${shard.descriptor.file}`, shard.bytes);
  }
  customFetch = async (input) => {
    const href = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
    const payload = urlMap.get(href);
    if (payload === undefined) {
      return new Response('missing', { status: 404 });
    }
    const copy = new Uint8Array(payload.byteLength);
    copy.set(payload);
    return new Response(copy, { status: 200 });
  };
}

// Probe manifest for lazy single-bucket source fetch target.
const manifestRes = await (customFetch ?? fetch)(manifestUrl);
const manifestBytes = new Uint8Array(await manifestRes.arrayBuffer());
const manifestObj = v.parse(
  ManifestProbeSchema,
  JSON.parse(new TextDecoder().decode(manifestBytes)),
);
using probeIdx = await loadShardedIndex(manifestUrl, {
  concurrency: 6,
  source_mode: 'lazy',
  ...(customFetch ? { fetch: customFetch } : {}),
});
const targetBucket = probeIdx.shardBucketFor(sampleBundleKey, sampleRelativePath) ?? 0;
const targetSourceDesc =
  manifestObj.shards.find((s) => s.role === 'source' && s.bucket === targetBucket) ??
  manifestObj.shards.find((s) => s.role === 'source');
const targetSourceUrl = targetSourceDesc ? new URL(targetSourceDesc.file, manifestUrl).href : null;
const sampleEntityId = probeIdx.lookup({ by: 'path', value: sampleRelativePath, limit: 1 }).items[0]
  ?.entity_id;

console.info(
  `[wasm-bench-browser] mode=${info.mode} corpus=${info.corpusName ?? 'synthetic-64'} shards=${manifestObj.shards.length} wasm_memory_bytes=${wasmOut.memory.buffer.byteLength}`,
);

describe('browser Chromium WASM cold init, parallel sharded hydration & Worker queries', () => {
  test('cold WASM instantiation in fresh Web Worker', async ({ bench }) => {
    await bench('cold initOkfSearch() in dedicated Web Worker', async () => {
      const worker = new Worker(new URL('./bench.worker.ts', import.meta.url), {
        type: 'module',
      });
      try {
        await workerRpc(worker, { type: 'cold_init' });
      } finally {
        worker.terminate();
      }
    }).run({ iterations: 5, warmupIterations: 1, time: 0 });
  });

  test('parallel sharded HTTP hydration: concurrency 1 vs 4 vs 6 (Stage-1 + Stage-2)', async ({
    bench,
  }) => {
    await bench.compare(
      bench('loadShardedIndex concurrency=1 (lazy source)', async () => {
        using idx = await loadShardedIndex(manifestUrl, {
          concurrency: 1,
          source_mode: 'lazy',
          ...(customFetch ? { fetch: customFetch } : {}),
        });
        idx.search({ query: sampleQuery });
      }),
      bench('loadShardedIndex concurrency=4 (lazy source)', async () => {
        using idx = await loadShardedIndex(manifestUrl, {
          concurrency: 4,
          source_mode: 'lazy',
          ...(customFetch ? { fetch: customFetch } : {}),
        });
        idx.search({ query: sampleQuery });
      }),
      bench('loadShardedIndex concurrency=6 (lazy source)', async () => {
        using idx = await loadShardedIndex(manifestUrl, {
          concurrency: 6,
          source_mode: 'lazy',
          ...(customFetch ? { fetch: customFetch } : {}),
        });
        idx.search({ query: sampleQuery });
      }),
      { iterations: 5, warmupIterations: 1, time: 0 },
    );
    console.info(
      `[wasm-bench-browser] post_hydration_wasm_memory_bytes=${wasmOut.memory.buffer.byteLength}`,
    );
  });

  test('lazy single-bucket source HTTP fetch and verified read', async ({ bench }) => {
    if (!targetSourceUrl || !sampleEntityId) {
      return;
    }
    using lazyIdx = await loadShardedIndex(manifestUrl, {
      concurrency: 6,
      source_mode: 'lazy',
      ...(customFetch ? { fetch: customFetch } : {}),
    });
    await bench('lazy single-bucket source fetch + loadShard + verified read', async () => {
      const res = await (customFetch ?? fetch)(targetSourceUrl);
      const bytes = new Uint8Array(await res.arrayBuffer());
      lazyIdx.loadShard(bytes);
      lazyIdx.read({ target: { entity_id: sampleEntityId } });
    }).run({ iterations: 10, warmupIterations: 2, time: 0 });
  });

  test('warm in-Worker search query latency and linear memory', async ({ bench }) => {
    const worker = new Worker(new URL('./bench.worker.ts', import.meta.url), { type: 'module' });
    try {
      const hydrated =
        info.mode === 'external'
          ? await workerRpc(worker, {
              type: 'hydrate_http',
              manifestUrl,
              concurrency: 6,
            })
          : await workerRpc(
              worker,
              {
                type: 'hydrate_snapshot',
                snapshot: fallbackSnapshot ?? new Uint8Array(),
              },
              fallbackSnapshot ? [fallbackSnapshot.buffer] : [],
            );
      console.info(
        `[wasm-bench-browser] worker_hydrated docs=${hydrated.docs ?? 0} worker_wasm_memory_bytes=${hydrated.wasm_memory_bytes ?? 0}`,
      );

      let peakWorkerMem = hydrated.wasm_memory_bytes ?? 0;
      await bench('warm in-Worker search (auto)', async () => {
        const reply = await workerRpc(worker, { type: 'query', query: sampleQuery });
        if ((reply.wasm_memory_bytes ?? 0) > peakWorkerMem) {
          peakWorkerMem = reply.wasm_memory_bytes ?? peakWorkerMem;
        }
      }).run({ iterations: 20, warmupIterations: 3, time: 0 });
      console.info(`[wasm-bench-browser] peak_worker_wasm_memory_bytes=${peakWorkerMem}`);
      await workerRpc(worker, { type: 'dispose' });
    } finally {
      worker.terminate();
    }
  });
});
