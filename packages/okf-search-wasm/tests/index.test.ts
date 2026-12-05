import { describe, expect, it } from 'vitest';
import {
  initOkfSearch,
  isWasmInitialized,
  loadShardedIndex,
  OkfIndex,
  OkfSearchError,
  type LoadStage,
} from '../src/node-entry.js';

describe('okf-search-wasm core API', () => {
  it('throws invalid_config if OkfIndex is constructed before initOkfSearch completes', () => {
    if (!isWasmInitialized()) {
      expect(() => OkfIndex.create()).toThrowError(OkfSearchError);
      try {
        OkfIndex.create();
      } catch (err: unknown) {
        expect(err).toBeInstanceOf(OkfSearchError);
        if (err instanceof OkfSearchError) {
          expect(err.code).toBe('invalid_config');
        }
      }
    }
  });

  it('supports concurrent idempotent init, mutations, queries, and deterministic disposal', async () => {
    await Promise.all([initOkfSearch(), initOkfSearch()]);
    expect(isWasmInitialized()).toBe(true);

    const index = OkfIndex.create();
    index.registerBundle({ bundle_key: 'acme' });

    const rep1 = index.upsertDocument(
      'acme',
      'metrics/gross-margin.md',
      [
        '---',
        'type: Metric',
        'title: Gross Margin',
        'description: Revenue minus full COGS.',
        'tags: [finance, margin]',
        'status: stable',
        'verified:',
        '  - by: human:jsmith@acme',
        '    at: 2026-07-01T09:00:00Z',
        'sources:',
        '  - id: margin-std',
        '    resource: policies/margin-standard.md',
        '    title: Margin Standard',
        '---',
        '# Definition',
        '',
        'Gross margin subtracts full COGS.[^margin-std]',
        '',
        'See [Revenue](revenue.md).',
      ].join('\n'),
    );
    expect(rep1.counts.concepts).toBe(1);

    index.upsertDocument(
      'acme',
      'metrics/revenue.md',
      '---\ntype: Metric\ntitle: Revenue\n---\nRecognized revenue.\n',
    );
    index.upsertArtifact('acme', 'attesters/sql_equality.py');

    const status = index.status({ as_of: '2026-09-22T00:00:00Z' });
    expect(status.indexed).toBe(true);

    const lookup = index.lookup({ by: 'title', value: 'Gross Margin' });
    expect(lookup.items.length).toBe(1);
    const gmId = lookup.items[0]?.entity_id;
    expect(gmId).toBeDefined();
    if (gmId === undefined) {
      throw new Error('expected entity_id');
    }

    const search = index.search({
      query: 'gross margin',
      options: { explain: true },
    });
    expect(search.items.length).toBeGreaterThan(0);
    expect(search.items[0]?.entity_id).toBe(gmId);
    expect(search.plan).toBeDefined();

    const rel = index.relations({ seed_id: gmId, direction: 'out', depth: 1 });
    expect(rel.edges.length).toBeGreaterThan(0);

    const slice = index.read({ target: { entity_id: gmId } });
    expect(slice.excerpts.length).toBeGreaterThan(0);
    expect(slice.excerpts[0]?.text).toContain('Gross Margin');

    const diags = index.diagnostics({ limit: 20 });
    expect(diags.context.schema_version).toBe(1);

    // Disposal makes subsequent calls fail deterministically.
    index.dispose();
    expect(() => index.status()).toThrowError(OkfSearchError);
    try {
      index.status();
    } catch (err: unknown) {
      expect(err).toBeInstanceOf(OkfSearchError);
      if (err instanceof OkfSearchError) {
        expect(err.code).toBe('invalid_request');
      }
    }
  });

  it('validates boundary inputs with valibot and rejects malformed requests', async () => {
    await initOkfSearch();
    using index = OkfIndex.create();
    expect(() =>
      index.search({
        query: '',
      }),
    ).toThrowError(OkfSearchError);
    expect(() =>
      index.registerBundle({
        bundle_key: 'bad/key with spaces',
      }),
    ).toThrowError(OkfSearchError);
  });

  it('round-trips compressed OSNP snapshots and parallel OSNM/OSNS sharded loads', async () => {
    await initOkfSearch();
    using src = OkfIndex.create();
    src.registerBundle({ bundle_key: 'kb' });
    src.applyBatch([
      {
        op: 'upsert_document',
        bundle_key: 'kb',
        relative_path: 'a.md',
        content: '---\ntype: Metric\ntitle: Alpha Metric\n---\nAlpha body evidence.\n',
      },
      {
        op: 'upsert_document',
        bundle_key: 'kb',
        relative_path: 'b.md',
        content: '---\ntype: Metric\ntitle: Beta Metric\n---\nBeta links [Alpha](a.md).\n',
      },
    ]);

    for (const compression of ['none', 'deflate', 'lz4'] as const) {
      const snapBytes = src.toSnapshot({ compression, include_source_text: true });
      using reopened = OkfIndex.fromSnapshot(snapBytes);
      const res = reopened.search({ query: 'Alpha Metric' });
      expect(res.items[0]?.title).toBe('Alpha Metric');
    }

    const sharded = src.toShardedSnapshot({ compression: 'deflate', include_source_text: true });
    const fileMap = new Map<string, Uint8Array>();
    fileMap.set('https://example.test/idx/manifest.osnm', sharded.manifest_bytes);
    for (const shard of sharded.shards) {
      fileMap.set(`https://example.test/idx/${shard.descriptor.file}`, shard.bytes);
    }

    const mockFetch: typeof globalThis.fetch = async (input) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
      const bytes = fileMap.get(url);
      if (bytes === undefined) {
        return new Response('not found', { status: 404 });
      }
      const copy = new Uint8Array(bytes.byteLength);
      copy.set(bytes);
      return new Response(copy, { status: 200 });
    };

    const stages: LoadStage[] = [];
    using hydrated = await loadShardedIndex('https://example.test/idx/manifest.osnm', {
      concurrency: 4,
      source_mode: 'lazy',
      fetch: mockFetch,
      on_stage_ready: (stage) => {
        stages.push(stage);
      },
    });
    expect(stages).toEqual(['meta', 'regions']);

    const bucket = hydrated.shardBucketFor('kb', 'a.md');
    expect(bucket).not.toBeNull();
    const stateBefore = hydrated.shardState();
    expect(stateBefore?.unloaded_roles).toContain('source');

    // Lazy source shard fetch on demand enables verified `read`.
    const sourceShard = sharded.shards.find(
      (s) => s.descriptor.role === 'source' && s.descriptor.bucket === bucket,
    );
    expect(sourceShard).toBeDefined();
    if (sourceShard !== undefined) {
      hydrated.loadShard(sourceShard.bytes);
    }
    const readRes = hydrated.read({
      target: { bundle_key: 'kb', relative_path: 'a.md' },
    });
    expect(readRes.excerpts[0]?.text).toContain('Alpha body evidence.');
  });
});
