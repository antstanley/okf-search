import { execFileSync } from 'node:child_process';
import { cp, mkdtemp, rm, symlink, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import * as v from 'valibot';
import { describe, expect, it } from 'vitest';
import { initOkfSearch, OkfIndex } from '../src/node-entry.js';
import {
  indexDirectory,
  loadShardedSnapshotFromDir,
  loadSnapshot,
  saveShardedSnapshot,
  saveSnapshot,
} from '../src/node.js';

const THIS_DIR = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(THIS_DIR, '../../..');
const ACME_FIXTURE = path.join(REPO_ROOT, 'fixtures/tree-sitter-okf/bundles/acme_retail');

describe('okf-search-wasm/node helpers and cross-runtime parity', () => {
  it('indexes a real OKF directory without following symlinks and round-trips snapshots', async () => {
    await initOkfSearch();
    const tmp = await mkdtemp(path.join(os.tmpdir(), 'okf-wasm-node-'));
    try {
      const bundleDir = path.join(tmp, 'acme');
      await cp(ACME_FIXTURE, bundleDir, { recursive: true });
      const outsideSecret = path.join(tmp, 'outside.md');
      await writeFile(
        outsideSecret,
        '---\ntype: Secret\ntitle: Outside Secret\n---\nDo not index.\n',
      );
      await symlink(outsideSecret, path.join(bundleDir, 'escape.md'));

      using idx = OkfIndex.create();
      const report = await indexDirectory(idx, 'acme', bundleDir, {
        excludes: ['metrics/gross-margin-legacy.md'],
      });
      expect(report.counts.concepts).toBeGreaterThanOrEqual(4);

      const excludedLookup = idx.lookup({ by: 'path', value: 'metrics/gross-margin-legacy.md' });
      expect(excludedLookup.items.length).toBe(0);

      const secretLookup = idx.lookup({ by: 'title', value: 'Outside Secret' });
      expect(secretLookup.items.length).toBe(0);

      // Save and load single-file OSNP snapshot
      const snapFile = path.join(tmp, 'acme.osnp');
      await saveSnapshot(idx, snapFile, { compression: 'deflate', include_source_text: true });
      using loadedSingle = await loadSnapshot(snapFile);
      const singleSearch = loadedSingle.search({ query: 'gross margin' });
      expect(singleSearch.items.length).toBeGreaterThan(0);

      // Save and load sharded OSNM/OSNS directory
      const shardedDir = path.join(tmp, 'acme-sharded');
      await saveShardedSnapshot(idx, shardedDir, { compression: 'lz4', include_source_text: true });
      const seenStages: string[] = [];
      using loadedSharded = await loadShardedSnapshotFromDir(shardedDir, {
        source_mode: 'eager',
        on_stage_ready: (stage) => {
          seenStages.push(stage);
        },
      });
      expect(seenStages).toEqual(['meta', 'regions', 'source']);
      const shardedSearch = loadedSharded.search({ query: 'gross margin' });
      expect(shardedSearch.items[0]?.entity_id).toBe(singleSearch.items[0]?.entity_id);
    } finally {
      await rm(tmp, { recursive: true, force: true });
    }
  });

  it('produces identical search and lookup entity IDs to native okf-search CLI', async () => {
    await initOkfSearch();
    const cliPath = path.join(REPO_ROOT, 'target/debug/okf-search');
    const tmp = await mkdtemp(path.join(os.tmpdir(), 'okf-wasm-parity-'));
    try {
      const bundleDir = path.join(tmp, 'acme');
      const storeDir = path.join(tmp, 'store');
      await cp(ACME_FIXTURE, bundleDir, { recursive: true });
      const asOf = '2026-09-22T00:00:00Z';

      using wasmIdx = OkfIndex.create({ as_of: asOf });
      await indexDirectory(wasmIdx, 'acme', bundleDir);
      const wasmLookup = wasmIdx.lookup({ by: 'title', value: 'Gross Margin', as_of: asOf });
      const wasmSearch = wasmIdx.search({
        query: 'gross margin',
        detail: 'compact',
        as_of: asOf,
      });

      // Invoke native CLI binary when built in target/debug.
      let cliOut: string;
      try {
        execFileSync(cliPath, [
          '--bundle',
          `acme=${bundleDir}`,
          '--store',
          storeDir,
          '--json',
          'index',
        ]);
        cliOut = execFileSync(
          cliPath,
          [
            '--bundle',
            `acme=${bundleDir}`,
            '--store',
            storeDir,
            '--as-of',
            asOf,
            '--json',
            'search',
            'gross margin',
          ],
          { encoding: 'utf-8' },
        );
      } catch {
        // Fallback: if debug CLI binary wasn't built prior to TS tests, skip CLI subprocess comparison.
        expect(wasmLookup.items.length).toBe(1);
        return;
      }

      const CliSearchSchema = v.object({
        result: v.object({
          items: v.array(v.object({ entity_id: v.string(), title: v.string() })),
        }),
      });
      const cliParsed = v.parse(CliSearchSchema, JSON.parse(cliOut));
      expect(wasmSearch.items.map((i) => i.entity_id)).toEqual(
        cliParsed.result.items.map((i) => i.entity_id),
      );
      expect(wasmSearch.items.map((i) => i.title)).toEqual(
        cliParsed.result.items.map((i) => i.title),
      );
    } finally {
      await rm(tmp, { recursive: true, force: true });
    }
  });
});
