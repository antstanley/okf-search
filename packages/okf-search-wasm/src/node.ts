/**
 * Optional Node.js filesystem helpers exported under `okf-search-wasm/node`.
 *
 * Never follows symlinks during bundle walks and writes snapshots/shards atomically via sibling
 * temporary files and rename.
 */

import { mkdir, readdir, readFile, rename, rm, lstat, writeFile } from 'node:fs/promises';
import path from 'node:path';
import * as v from 'valibot';
import { assertNever, invariant } from './assert.js';
import { type LoadStage, OkfIndex, OkfSearchError, type SourceLoadMode } from './index.js';
import {
  type AdmissionPolicy,
  type AdmissionPolicyInput,
  AdmissionPolicySchema,
  BundleKeySchema,
  isSafeShardFileName,
  type MutationOp,
  type MutationReport,
  type OpenSnapshotOptions,
  type ShardManifest,
  ShardManifestSchema,
  type ShardedSnapshotOptions,
  type SnapshotOptions,
} from './schema.js';

/** Options for loading a sharded snapshot directory from local disk in Node.js. */
export interface LoadShardedDirOptions {
  /** Whether `source-*` shards load eagerly, lazily on demand, or not at all (`"eager"` default). */
  readonly source_mode?: SourceLoadMode;
  /** Whether to load `deps-*` shards for subsequent in-memory mutations (`false` default). */
  readonly load_deps?: boolean;
  /** Stage readiness callback invoked once all shards of a stage finish loading. */
  readonly on_stage_ready?: (stage: LoadStage, index: OkfIndex) => void;
}

let tempSeq = 1;

async function writeAtomicFile(destPath: string, bytes: Uint8Array): Promise<void> {
  invariant(destPath.length > 0, 'destPath must be non-empty');
  const dir = path.dirname(destPath);
  await mkdir(dir, { recursive: true });
  const seq = tempSeq;
  tempSeq += 1;
  const tmpPath = path.join(dir, `.${path.basename(destPath)}.${process.pid}.${seq}.tmp`);
  invariant(tmpPath !== destPath, 'temp path must differ from destination');
  try {
    await writeFile(tmpPath, bytes);
    await rename(tmpPath, destPath);
  } catch (err: unknown) {
    await rm(tmpPath, { force: true }).catch(() => undefined);
    throw new OkfSearchError('io_error', `failed writing '${destPath}': ${String(err)}`);
  }
}

function compileExcludeGlob(pattern: string): RegExp {
  let out = '^';
  let i = 0;
  while (i < pattern.length) {
    const ch = pattern[i];
    if (ch === '*') {
      if (pattern[i + 1] === '*') {
        if (pattern[i + 2] === '/') {
          out += '(?:.*/)?';
          i += 3;
        } else {
          out += '.*';
          i += 2;
        }
      } else {
        out += '[^/]*';
        i += 1;
      }
    } else if (ch === '?') {
      out += '[^/]';
      i += 1;
    } else if (ch !== undefined && /[.+^${}()|[\]\\]/.test(ch)) {
      out += `\\${ch}`;
      i += 1;
    } else if (ch !== undefined) {
      out += ch;
      i += 1;
    }
  }
  out += '$';
  return new RegExp(out);
}

function isMarkdownFile(fileName: string, allowMarkdownExt: boolean): boolean {
  const lower = fileName.toLowerCase();
  return lower.endsWith('.md') || (allowMarkdownExt && lower.endsWith('.markdown'));
}

async function collectBundleOps(
  rootDir: string,
  bundleKey: string,
  policy: AdmissionPolicy,
  ops: MutationOp[],
): Promise<void> {
  const excludeRegexes = policy.excludes.map(compileExcludeGlob);
  const stack: string[] = [''];
  while (stack.length > 0) {
    const relDir = stack.pop();
    invariant(relDir !== undefined, 'walk stack non-empty');
    const absDir = relDir.length === 0 ? rootDir : path.join(rootDir, relDir);
    const entries = await readdir(absDir);
    entries.sort();

    for (const name of entries) {
      if (!policy.include_hidden && name.startsWith('.')) {
        continue;
      }
      const absPath = path.join(absDir, name);
      const stat = await lstat(absPath);
      if (stat.isSymbolicLink()) {
        // Security boundary: never follow symlinks.
        continue;
      }
      const relPosix = relDir.length === 0 ? name : `${relDir}/${name}`;
      if (stat.isDirectory()) {
        stack.push(relPosix);
        continue;
      }
      if (!stat.isFile()) {
        continue;
      }
      if (excludeRegexes.some((re) => re.test(relPosix))) {
        continue;
      }
      if (isMarkdownFile(name, policy.allow_markdown_extension)) {
        if (stat.size > policy.max_document_bytes) {
          continue;
        }
        const bytes = await readFile(absPath);
        if (bytes.includes(0)) {
          continue;
        }
        let text: string;
        try {
          text = new TextDecoder('utf-8', { fatal: true }).decode(bytes);
        } catch {
          continue;
        }
        ops.push({
          op: 'upsert_document',
          bundle_key: bundleKey,
          relative_path: relPosix,
          content: text,
        });
      } else if (!name.toLowerCase().endsWith('.markdown')) {
        ops.push({
          op: 'upsert_artifact',
          bundle_key: bundleKey,
          relative_path: relPosix,
        });
      }
    }
  }
}

/**
 * Walks a local directory without following symlinks and indexes every admitted OKF Markdown
 * document and local artifact into `index` in one atomic batch.
 */
export async function indexDirectory(
  index: OkfIndex,
  bundle_key: string,
  root_dir: string,
  policy?: AdmissionPolicyInput,
): Promise<MutationReport> {
  const parsedKey = v.safeParse(BundleKeySchema, bundle_key);
  if (!parsedKey.success) {
    throw new OkfSearchError('invalid_request', `invalid bundle_key '${bundle_key}'`);
  }
  const parsedPolicy = v.safeParse(AdmissionPolicySchema, policy ?? {});
  if (!parsedPolicy.success) {
    throw new OkfSearchError('invalid_request', 'invalid AdmissionPolicy');
  }
  const resolvedRoot = path.resolve(root_dir);
  const rootStat = await lstat(resolvedRoot);
  if (!rootStat.isDirectory() || rootStat.isSymbolicLink()) {
    throw new OkfSearchError('invalid_config', `root_dir '${root_dir}' must be a real directory`);
  }

  const ops: MutationOp[] = [
    {
      op: 'register_bundle',
      bundle: {
        bundle_key: parsedKey.output,
        policy: parsedPolicy.output,
      },
    },
  ];
  await collectBundleOps(resolvedRoot, parsedKey.output, parsedPolicy.output, ops);
  return index.applyBatch(ops);
}

/** Atomically exports and writes a single-file `OSNP` snapshot to `file_path`. */
export async function saveSnapshot(
  index: OkfIndex,
  file_path: string,
  options?: SnapshotOptions,
): Promise<void> {
  const bytes = index.toSnapshot(options);
  await writeAtomicFile(file_path, bytes);
}

/** Reads and verifies a single-file `OSNP` snapshot from `file_path`. */
export async function loadSnapshot(
  file_path: string,
  options?: OpenSnapshotOptions,
): Promise<OkfIndex> {
  const buf = await readFile(file_path);
  return OkfIndex.fromSnapshot(new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength), options);
}

/** Atomically exports and writes a sharded `OSNM`/`OSNS` bundle into `dir_path`. */
export async function saveShardedSnapshot(
  index: OkfIndex,
  dir_path: string,
  options?: ShardedSnapshotOptions,
): Promise<void> {
  const bundle = index.toShardedSnapshot(options);
  await mkdir(dir_path, { recursive: true });
  for (const shard of bundle.shards) {
    invariant(
      isSafeShardFileName(shard.descriptor.file),
      `unsafe shard filename ${shard.descriptor.file}`,
    );
    await writeAtomicFile(path.join(dir_path, shard.descriptor.file), shard.bytes);
  }
  await writeAtomicFile(path.join(dir_path, 'manifest.osnm'), bundle.manifest_bytes);
}

/** Loads a sharded `OSNM`/`OSNS` bundle from `dir_path` in progressive stages. */
export async function loadShardedSnapshotFromDir(
  dir_path: string,
  options?: LoadShardedDirOptions,
): Promise<OkfIndex> {
  const manifestPath = path.join(dir_path, 'manifest.osnm');
  let rawBuf: Buffer;
  try {
    rawBuf = await readFile(manifestPath);
  } catch (err: unknown) {
    throw new OkfSearchError('io_error', `failed reading '${manifestPath}': ${String(err)}`);
  }
  const manifestBytes = new Uint8Array(rawBuf.buffer, rawBuf.byteOffset, rawBuf.byteLength);
  // Let Rust validate size, JSON, VersionVector (`incompatible_index`), and descriptors FIRST.
  const index = OkfIndex.fromShardManifest(manifestBytes);
  let manifest: ShardManifest;
  try {
    const parsedJson: unknown = JSON.parse(new TextDecoder().decode(manifestBytes));
    const manifestRes = v.safeParse(ShardManifestSchema, parsedJson);
    if (!manifestRes.success) {
      throw new OkfSearchError('corrupt_snapshot', 'manifest.osnm failed schema validation');
    }
    manifest = manifestRes.output;
  } catch (err: unknown) {
    index.dispose();
    if (err instanceof OkfSearchError) {
      throw err;
    }
    throw new OkfSearchError('corrupt_snapshot', `invalid manifest.osnm JSON: ${String(err)}`);
  }
  const sourceMode: SourceLoadMode = options?.source_mode ?? 'eager';
  const loadDeps = options?.load_deps ?? false;

  const loadRole = async (role: 'meta' | 'regions' | 'deps' | 'source'): Promise<void> => {
    for (const desc of manifest.shards) {
      if (desc.role !== role) {
        continue;
      }
      if (!isSafeShardFileName(desc.file)) {
        throw new OkfSearchError('corrupt_snapshot', `unsafe shard file '${desc.file}'`);
      }
      const shardPath = path.join(dir_path, desc.file);
      let shardBuf: Buffer;
      try {
        shardBuf = await readFile(shardPath);
      } catch (err: unknown) {
        throw new OkfSearchError('io_error', `failed reading shard '${shardPath}': ${String(err)}`);
      }
      index.loadShard(new Uint8Array(shardBuf.buffer, shardBuf.byteOffset, shardBuf.byteLength));
    }
  };

  try {
    await loadRole('meta');
    options?.on_stage_ready?.('meta', index);
    await loadRole('regions');
    options?.on_stage_ready?.('regions', index);
    if (loadDeps) {
      await loadRole('deps');
    }
    switch (sourceMode) {
      case 'eager': {
        const hasSourceShards = manifest.shards.some((d) => d.role === 'source');
        if (hasSourceShards) {
          await loadRole('source');
          options?.on_stage_ready?.('source', index);
        }
        break;
      }
      case 'lazy':
      case 'none':
        break;
      default:
        assertNever(sourceMode);
    }
    return index;
  } catch (err: unknown) {
    index.dispose();
    throw err;
  }
}
