import { existsSync, readFileSync, statSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { playwright } from '@vitest/browser-playwright';
import { defineConfig } from 'vite-plus';

interface ShardServerInfo {
  readonly mode: 'external' | 'fallback';
  readonly manifestUrl?: string;
  readonly corpusName?: string;
  readonly sampleQuery?: string;
  readonly sampleBundleKey?: string;
  readonly sampleRelativePath?: string;
}

function isSafeShardFile(name: string): boolean {
  if (name === 'manifest.osnm') {
    return true;
  }
  return (
    name.endsWith('.osns') &&
    !name.includes('/') &&
    !name.includes('\\') &&
    !name.includes('..') &&
    !name.includes(':')
  );
}

function okfBenchShardServerPlugin() {
  return {
    name: 'okf-bench-shard-server',
    configureServer(server: {
      middlewares: {
        use: (
          handler: (
            req: { url?: string },
            res: {
              statusCode: number;
              setHeader: (k: string, v: string) => void;
              end: (body?: string | Uint8Array) => void;
            },
            next: () => void,
          ) => void,
        ) => void;
      };
    }) {
      server.middlewares.use((req, res, next) => {
        const url = req.url ?? '';
        const prefix = '/__okf_bench_shards/';
        if (!url.startsWith(prefix)) {
          next();
          return;
        }
        const fileName = url.slice(prefix.length).split('?')[0] ?? '';
        const shardsDirEnv = process.env['OKF_BENCH_SHARDS_DIR'];
        const shardsDir = shardsDirEnv ? resolve(shardsDirEnv) : null;

        if (fileName === 'info.json') {
          let payload: ShardServerInfo = { mode: 'fallback' };
          if (shardsDir && existsSync(join(shardsDir, 'manifest.osnm'))) {
            payload = {
              mode: 'external',
              manifestUrl: `${prefix}manifest.osnm`,
              corpusName: process.env['OKF_BENCH_CORPUS_NAME'] ?? 'inkling-research-graph',
              sampleQuery:
                process.env['OKF_BENCH_QUERY'] ??
                'virtual memory logical token blocks vLLM serving',
              sampleBundleKey: process.env['OKF_BENCH_BUNDLE_KEY'] ?? 'corpus',
              sampleRelativePath:
                process.env['OKF_BENCH_SAMPLE_PATH'] ?? 'notes/papers/pagedattention.md',
            };
          }
          res.statusCode = 200;
          res.setHeader('Content-Type', 'application/json');
          res.setHeader('Cache-Control', 'no-store');
          res.end(JSON.stringify(payload));
          return;
        }

        if (!shardsDir || !isSafeShardFile(fileName)) {
          res.statusCode = 404;
          res.end('not found');
          return;
        }
        const fullPath = join(shardsDir, fileName);
        if (!existsSync(fullPath) || !statSync(fullPath).isFile()) {
          res.statusCode = 404;
          res.end('not found');
          return;
        }
        const data = readFileSync(fullPath);
        res.statusCode = 200;
        res.setHeader(
          'Content-Type',
          fileName.endsWith('.osnm') ? 'application/json' : 'application/octet-stream',
        );
        res.setHeader('Cache-Control', 'no-store');
        res.end(data);
      });
    },
  };
}

export default defineConfig({
  plugins: [okfBenchShardServerPlugin()],
  fmt: {
    printWidth: 100,
    singleQuote: true,
    semi: true,
    ignorePatterns: ['wasm/**', 'dist/**'],
  },
  lint: {
    ignorePatterns: ['wasm/**', 'dist/**'],
    options: {
      typeAware: true,
      typeCheck: true,
    },
    rules: {
      'typescript/no-explicit-any': 'error',
    },
  },
  pack: {
    entry: {
      index: 'src/index.ts',
      web: 'src/web.ts',
      'node-entry': 'src/node-entry.ts',
      node: 'src/node.ts',
    },
    format: ['esm'],
    fixedExtension: false,
    dts: true,
    clean: true,
    outDir: 'dist',
    deps: {
      neverBundle: [/^\.\.\/wasm\//],
    },
  },
  test: {
    projects: [
      {
        test: {
          name: 'node',
          environment: 'node',
          include: ['tests/index.test.ts', 'tests/node-helpers.test.ts'],
          benchmark: {
            include: ['benches/sharded-load.bench.ts'],
          },
        },
      },
      {
        test: {
          name: 'browser',
          include: ['tests/web-loader.test.ts'],
          benchmark: {
            include: ['benches/browser-sharded.bench.ts'],
          },
          browser: {
            enabled: true,
            headless: true,
            provider: playwright(),
            instances: [{ browser: 'chromium' }],
          },
        },
      },
    ],
  },
});
