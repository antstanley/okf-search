import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, test } from 'vitest';
import { initOkfSearch, OkfIndex, type ShardedSnapshotBundle } from '../src/node-entry.js';
import { loadShardedSnapshotFromDir } from '../src/node.js';
import initWasm from '../wasm/okf_search_wasm.js';

await initOkfSearch();
const wasmOut = await initWasm();

const externalDir = process.env['OKF_BENCH_SHARDS_DIR'];
const useExternal = Boolean(externalDir && existsSync(join(externalDir, 'manifest.osnm')));

let sharded: ShardedSnapshotBundle;
let osnpDeflate: Uint8Array | null = null;
let osnpLz4: Uint8Array | null = null;
let sampleQuery = 'margin';
let sampleBundleKey = 'bench';
let sampleRelativePath = 'doc-0.md';

if (useExternal && externalDir) {
  const manifestBytes = new Uint8Array(readFileSync(join(externalDir, 'manifest.osnm')));
  const manifestJson: unknown = JSON.parse(new TextDecoder().decode(manifestBytes));
  if (
    typeof manifestJson !== 'object' ||
    manifestJson === null ||
    !('shards' in manifestJson) ||
    !Array.isArray(manifestJson.shards)
  ) {
    throw new Error('invalid external manifest.osnm');
  }
  using fullIdx = await loadShardedSnapshotFromDir(externalDir, { source_mode: 'eager' });
  sharded = fullIdx.toShardedSnapshot({
    compression: 'deflate',
    include_source_text: true,
    include_deps: false,
  });
  osnpDeflate = fullIdx.toSnapshot({ compression: 'deflate', include_source_text: true });
  osnpLz4 = fullIdx.toSnapshot({ compression: 'lz4', include_source_text: true });
  sampleQuery =
    process.env['OKF_BENCH_QUERY'] ?? 'virtual memory logical token blocks vLLM serving';
  sampleBundleKey = process.env['OKF_BENCH_BUNDLE_KEY'] ?? 'corpus';
  sampleRelativePath = process.env['OKF_BENCH_SAMPLE_PATH'] ?? 'notes/papers/pagedattention.md';
} else {
  using builder = OkfIndex.create();
  builder.registerBundle({ bundle_key: 'bench' });
  const ops = Array.from({ length: 64 }, (_, i) => ({
    op: 'upsert_document' as const,
    bundle_key: 'bench',
    relative_path: `doc-${i}.md`,
    content: `---\ntype: Metric\ntitle: Metric ${i}\ntags: [finance]\n---\nRevenue and margin body ${i}.\n`,
  }));
  builder.applyBatch(ops);
  osnpDeflate = builder.toSnapshot({ compression: 'deflate', include_source_text: true });
  osnpLz4 = builder.toSnapshot({ compression: 'lz4', include_source_text: true });
  sharded = builder.toShardedSnapshot({
    compression: 'deflate',
    include_source_text: true,
    include_deps: false,
  });
}

const metaShards = sharded.shards.filter((s) => s.descriptor.role === 'meta');
const regionShards = sharded.shards.filter((s) => s.descriptor.role === 'regions');
const sourceShards = sharded.shards.filter((s) => s.descriptor.role === 'source');

const stage2ForRead = OkfIndex.fromShardManifest(sharded.manifest_bytes);
for (const shard of metaShards) {
  stage2ForRead.loadShard(shard.bytes);
}
for (const shard of regionShards) {
  stage2ForRead.loadShard(shard.bytes);
}
const targetBucket = stage2ForRead.shardBucketFor(sampleBundleKey, sampleRelativePath) ?? 0;
const targetSourceShard =
  sourceShards.find((s) => s.descriptor.bucket === targetBucket) ?? sourceShards[0];
const lookupProbe = stage2ForRead.lookup({ by: 'path', value: sampleRelativePath, limit: 1 });
const sampleEntityId = lookupProbe.items[0]?.entity_id;
const warmMemBytes = wasmOut.memory.buffer.byteLength;
console.info(
  `[wasm-bench-node] corpus=${useExternal ? (process.env['OKF_BENCH_CORPUS_NAME'] ?? 'external') : 'synthetic-64'} shards=${sharded.shards.length} wasm_memory_bytes=${warmMemBytes}`,
);

describe('node WASM snapshot decode, hydration & warm query', () => {
  test('compare single-file and staged sharded hydration', async ({ bench }) => {
    const deflateBuf = osnpDeflate;
    const lz4Buf = osnpLz4;
    await bench.compare(
      bench('OSNM Stage-1 meta-only hydrate', () => {
        using idx = OkfIndex.fromShardManifest(sharded.manifest_bytes);
        for (const shard of metaShards) {
          idx.loadShard(shard.bytes);
        }
        idx.lookup({ by: 'path', value: sampleRelativePath, limit: 1 });
      }),
      bench('OSNM Stage-2 meta+regions hydrate & search', () => {
        using idx = OkfIndex.fromShardManifest(sharded.manifest_bytes);
        for (const shard of metaShards) {
          idx.loadShard(shard.bytes);
        }
        for (const shard of regionShards) {
          idx.loadShard(shard.bytes);
        }
        idx.search({ query: sampleQuery });
      }),
      bench('OSNM full hydrate (meta+regions+source)', () => {
        using idx = OkfIndex.fromShardManifest(sharded.manifest_bytes);
        for (const shard of sharded.shards) {
          idx.loadShard(shard.bytes);
        }
        idx.search({ query: sampleQuery });
      }),
      ...(deflateBuf
        ? [
            bench('OSNP deflate fromSnapshot', () => {
              using idx = OkfIndex.fromSnapshot(deflateBuf);
              idx.search({ query: sampleQuery });
            }),
          ]
        : []),
      ...(lz4Buf
        ? [
            bench('OSNP lz4 fromSnapshot', () => {
              using idx = OkfIndex.fromSnapshot(lz4Buf);
              idx.search({ query: sampleQuery });
            }),
          ]
        : []),
      { iterations: 5, warmupIterations: 1, time: 0 },
    );
  });

  test('warm search, lookup, and lazy single-bucket source read', async ({ bench }) => {
    if (targetSourceShard) {
      stage2ForRead.loadShard(targetSourceShard.bytes);
    }
    await bench.compare(
      bench('warm search (auto)', () => {
        stage2ForRead.search({ query: sampleQuery });
      }),
      bench('warm lookup (path)', () => {
        stage2ForRead.lookup({ by: 'path', value: sampleRelativePath, limit: 1 });
      }),
      ...(sampleEntityId
        ? [
            bench('warm read (verified source)', () => {
              stage2ForRead.read({ target: { entity_id: sampleEntityId } });
            }),
          ]
        : []),
    );
    stage2ForRead.dispose();
  });
});
