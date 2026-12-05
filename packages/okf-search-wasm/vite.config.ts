import { playwright } from '@vitest/browser-playwright';
import { defineConfig } from 'vite-plus';

export default defineConfig({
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
        },
      },
      {
        test: {
          name: 'browser',
          include: ['tests/web-loader.test.ts'],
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
