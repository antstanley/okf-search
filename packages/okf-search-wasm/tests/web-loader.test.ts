import { describe, expect, it } from 'vitest';
import { initOkfSearch, loadShardedIndex, OkfIndex, type LoadStage } from '../src/web.js';

describe('okf-search-wasm browser WebAssembly & Worker integration', () => {
  it('instantiates WASM in browser, parallel-loads sharded snapshots, and searches in a Web Worker', async () => {
    await initOkfSearch();

    using builder = OkfIndex.create();
    builder.registerBundle({ bundle_key: 'web' });
    builder.applyBatch([
      {
        op: 'upsert_document',
        bundle_key: 'web',
        relative_path: 'metrics/gross-margin.md',
        content: [
          '---',
          'type: Metric',
          'title: Gross Margin',
          'tags: [finance, margin]',
          '---',
          'Browser WebAssembly verified margin evidence.',
        ].join('\n'),
      },
      {
        op: 'upsert_document',
        bundle_key: 'web',
        relative_path: 'metrics/revenue.md',
        content: '---\ntype: Metric\ntitle: Revenue\n---\nSee [Gross Margin](gross-margin.md).\n',
      },
    ]);

    const sharded = builder.toShardedSnapshot({
      compression: 'deflate',
      include_source_text: true,
    });
    const urlMap = new Map<string, Uint8Array>();
    urlMap.set('https://browser.test/bundle/manifest.osnm', sharded.manifest_bytes);
    for (const shard of sharded.shards) {
      urlMap.set(`https://browser.test/bundle/${shard.descriptor.file}`, shard.bytes);
    }

    const stages: LoadStage[] = [];
    using loaded = await loadShardedIndex('https://browser.test/bundle/manifest.osnm', {
      concurrency: 6,
      source_mode: 'eager',
      fetch: async (input) => {
        const href =
          typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        const payload = urlMap.get(href);
        if (payload === undefined) {
          return new Response('missing', { status: 404 });
        }
        const copy = new Uint8Array(payload.byteLength);
        copy.set(payload);
        return new Response(copy, { status: 200 });
      },
      on_stage_ready: (stage) => {
        stages.push(stage);
      },
    });
    expect(stages).toEqual(['meta', 'regions', 'source']);

    const browserSearch = loaded.search({ query: 'gross margin' });
    expect(browserSearch.items[0]?.title).toBe('Gross Margin');

    // Run real dedicated ES module Web Worker with zero-copy Transferable snapshot buffer.
    const snapBytes = builder.toSnapshot({ compression: 'deflate', include_source_text: true });
    const workerReply = await new Promise<{ top_title: string | null; count: number }>(
      (resolve, reject) => {
        const worker = new Worker(new URL('./okf.worker.ts', import.meta.url), { type: 'module' });
        worker.addEventListener(
          'message',
          (ev: MessageEvent<{ top_title: string | null; count: number }>) => {
            worker.terminate();
            resolve(ev.data);
          },
        );
        worker.addEventListener('error', (err) => {
          worker.terminate();
          reject(new Error(err.message));
        });
        worker.postMessage({ snapshot: snapBytes, query: 'gross margin' }, [snapBytes.buffer]);
      },
    );
    expect(workerReply.top_title).toBe('Gross Margin');
    expect(workerReply.count).toBeGreaterThan(0);
  });
});
