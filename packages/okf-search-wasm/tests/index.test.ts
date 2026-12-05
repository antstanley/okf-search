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
    // Bare frontmatter citation `[^margin-std]` without body definition must join into sources_table.
    expect(search.items[0]?.excerpts[0]?.source_refs.length).toBeGreaterThan(0);
    expect(Object.keys(search.context.sources_table).length).toBeGreaterThan(0);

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

    // Stage-2 body search MUST find body-only terms BEFORE any `source` shard is loaded.
    const stage2Body = hydrated.search({
      query: 'evidence',
      intent: 'terms',
      options: { ranking: 'body' },
    });
    expect(stage2Body.items.length).toBe(1);
    expect(stage2Body.items[0]?.title).toBe('Alpha Metric');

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

  it('preserves pinned CreateIndexOptions.as_of and reports typed errors for corrupt/incompatible manifests', async () => {
    await initOkfSearch();
    const pinnedAsOf = '2026-06-01T00:00:00Z';
    using idx = OkfIndex.create({ as_of: pinnedAsOf });
    idx.registerBundle({ bundle_key: 'kb' });
    idx.upsertDocument(
      'kb',
      'doc.md',
      '---\ntype: Metric\ntitle: Dated Metric\nstale_after: 2026-07-01T00:00:00Z\n---\nBody.\n',
    );
    // Query without explicit `as_of` must use pinned `2026-06-01T00:00:00Z` (not wall clock).
    const status = idx.status();
    expect(status.context.as_of).toBe(pinnedAsOf);

    const corruptFetch: typeof globalThis.fetch = async () =>
      new Response(new TextEncoder().encode('not-json'), { status: 200 });
    await expect(
      loadShardedIndex('https://example.test/corrupt/manifest.osnm', { fetch: corruptFetch }),
    ).rejects.toSatisfy(
      (err: unknown) => err instanceof OkfSearchError && err.code === 'corrupt_snapshot',
    );

    const sharded = idx.toShardedSnapshot();
    const badManifestText = new TextDecoder()
      .decode(sharded.manifest_bytes)
      .replace('"format_version":1', '"format_version":99');
    const incompatFetch: typeof globalThis.fetch = async () =>
      new Response(new TextEncoder().encode(badManifestText), { status: 200 });
    await expect(
      loadShardedIndex('https://example.test/incompat/manifest.osnm', { fetch: incompatFetch }),
    ).rejects.toSatisfy(
      (err: unknown) => err instanceof OkfSearchError && err.code === 'incompatible_index',
    );
  });
});
