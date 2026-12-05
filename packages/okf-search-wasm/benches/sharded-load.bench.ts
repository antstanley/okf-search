import { describe, test } from 'vitest';
import { initOkfSearch, OkfIndex } from '../src/node-entry.js';

await initOkfSearch();

const builder = OkfIndex.create();
builder.registerBundle({ bundle_key: 'bench' });
const ops = Array.from({ length: 64 }, (_, i) => ({
  op: 'upsert_document' as const,
  bundle_key: 'bench',
  relative_path: `doc-${i}.md`,
  content: `---\ntype: Metric\ntitle: Metric ${i}\ntags: [finance]\n---\nRevenue and margin body ${i}.\n`,
}));
builder.applyBatch(ops);

const osnpDeflate = builder.toSnapshot({ compression: 'deflate', include_source_text: true });
const osnpLz4 = builder.toSnapshot({ compression: 'lz4', include_source_text: true });
const sharded = builder.toShardedSnapshot({ compression: 'deflate', include_source_text: true });
builder.dispose();

describe('snapshot decode & hydration', () => {
  test('compare single-file and sharded hydration', async ({ bench }) => {
    await bench.compare(
      bench('OSNP deflate fromSnapshot', () => {
        using idx = OkfIndex.fromSnapshot(osnpDeflate);
        idx.search({ query: 'margin' });
      }),
      bench('OSNP lz4 fromSnapshot', () => {
        using idx = OkfIndex.fromSnapshot(osnpLz4);
        idx.search({ query: 'margin' });
      }),
      bench('OSNM/OSNS deflate sharded hydrate', () => {
        using idx = OkfIndex.fromShardManifest(sharded.manifest_bytes);
        for (const shard of sharded.shards) {
          idx.loadShard(shard.bytes);
        }
        idx.search({ query: 'margin' });
      }),
    );
  });
});
