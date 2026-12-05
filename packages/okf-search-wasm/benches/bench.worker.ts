import { initOkfSearch, loadShardedIndex, OkfIndex } from '../src/web.js';
import initWasm from '../wasm/okf_search_wasm.js';

type WorkerCommand =
  | { readonly type: 'cold_init' }
  | {
      readonly type: 'hydrate_http';
      readonly manifestUrl: string;
      readonly concurrency: number;
    }
  | {
      readonly type: 'hydrate_snapshot';
      readonly snapshot: Uint8Array;
    }
  | {
      readonly type: 'query';
      readonly query: string;
    }
  | { readonly type: 'dispose' };

let resident: OkfIndex | null = null;

async function currentWasmMemoryBytes(): Promise<number> {
  const out = await initWasm();
  return out.memory.buffer.byteLength;
}

self.addEventListener('message', async (event: MessageEvent<WorkerCommand>) => {
  const cmd = event.data;
  try {
    if (cmd.type === 'cold_init') {
      await initOkfSearch();
      const memBytes = await currentWasmMemoryBytes();
      self.postMessage({ ok: true, wasm_memory_bytes: memBytes });
      return;
    }
    if (cmd.type === 'hydrate_http') {
      await initOkfSearch();
      resident?.dispose();
      resident = await loadShardedIndex(cmd.manifestUrl, {
        concurrency: cmd.concurrency,
        source_mode: 'lazy',
      });
      const memBytes = await currentWasmMemoryBytes();
      const st = resident.status();
      const genCounts =
        st.generation && typeof st.generation === 'object' && 'counts' in st.generation
          ? st.generation['counts']
          : null;
      const docs =
        genCounts &&
        typeof genCounts === 'object' &&
        'documents' in genCounts &&
        typeof genCounts.documents === 'number'
          ? genCounts.documents
          : 0;
      self.postMessage({
        ok: true,
        docs,
        wasm_memory_bytes: memBytes,
      });
      return;
    }
    if (cmd.type === 'hydrate_snapshot') {
      await initOkfSearch();
      resident?.dispose();
      resident = OkfIndex.fromSnapshot(cmd.snapshot);
      const memBytes = await currentWasmMemoryBytes();
      const st = resident.status();
      const genCounts =
        st.generation && typeof st.generation === 'object' && 'counts' in st.generation
          ? st.generation['counts']
          : null;
      const docs =
        genCounts &&
        typeof genCounts === 'object' &&
        'documents' in genCounts &&
        typeof genCounts.documents === 'number'
          ? genCounts.documents
          : 0;
      self.postMessage({
        ok: true,
        docs,
        wasm_memory_bytes: memBytes,
      });
      return;
    }
    if (cmd.type === 'query') {
      if (!resident) {
        self.postMessage({ ok: false, error: 'worker index not hydrated' });
        return;
      }
      const res = resident.search({ query: cmd.query });
      const memBytes = await currentWasmMemoryBytes();
      self.postMessage({
        ok: true,
        items: res.items.length,
        top_title: res.items[0]?.title ?? null,
        wasm_memory_bytes: memBytes,
      });
      return;
    }
    if (cmd.type === 'dispose') {
      resident?.dispose();
      resident = null;
      self.postMessage({ ok: true });
    }
  } catch (err: unknown) {
    self.postMessage({
      ok: false,
      error: err instanceof Error ? err.message : String(err),
    });
  }
});
