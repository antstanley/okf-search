# `okf-search-wasm`

Universal pure-ESM WebAssembly SDK for OKF v0.2 knowledge search in **Node.js 22+ LTS** and **Web browsers** (including dedicated Web Workers and Service Workers).

## Usage

### Browser / Web Worker

```ts
import { initOkfSearch, loadShardedIndex } from 'okf-search-wasm';

await initOkfSearch();

using index = await loadShardedIndex('https://example.com/okf-index/manifest.osnm', {
  concurrency: 6,
  source_mode: 'lazy',
  on_stage_ready(stage, idx) {
    if (stage === 'meta') {
      console.log('lookup ready:', idx.status().indexed);
    }
  },
});

const results = index.search({ query: 'gross margin' });
```

### Node.js

```ts
import { initOkfSearch, OkfIndex } from 'okf-search-wasm';
import { indexDirectory, saveShardedSnapshot } from 'okf-search-wasm/node';

await initOkfSearch();

using index = OkfIndex.create();
await indexDirectory(index, 'acme', './bundles/acme_retail');
await saveShardedSnapshot(index, './dist/acme-sharded', {
  compression: 'deflate',
  include_source_text: true,
});
```
