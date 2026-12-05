import { initOkfSearch, OkfIndex } from '../src/web.js';

interface WorkerRequest {
  readonly snapshot: Uint8Array;
  readonly query: string;
}

self.addEventListener('message', async (event: MessageEvent<WorkerRequest>) => {
  await initOkfSearch();
  using index = OkfIndex.fromSnapshot(event.data.snapshot);
  const result = index.search({ query: event.data.query });
  self.postMessage({
    top_title: result.items[0]?.title ?? null,
    count: result.items.length,
  });
});
