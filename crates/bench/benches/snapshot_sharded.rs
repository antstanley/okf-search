//! Criterion benchmarks comparing compressed single-file `OSNP` vs sharded `OSNM`/`OSNS`
//! (`deflate` vs `lz4` vs `none`), Stage-1 `meta` vs Stage-2 `regions`, and single-bucket edit diff.

use std::fs;
use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use okf_search::{
    BundleKey, BundleRegistration, MemoryIndex, RelativePath, ShardRole, ShardedSnapshotOptions,
    SnapshotCompression, SnapshotOptions,
};
use okf_search_bench::{CorpusScale, resolve_corpus_root, select_stratified_subset};

fn bench_snapshot_sharded(c: &mut Criterion) {
    let (_name, root) = resolve_corpus_root();
    let Ok(subset) = select_stratified_subset(&root, CorpusScale::Scale100) else {
        return;
    };
    let Ok(bk) = BundleKey::parse("bench") else {
        return;
    };

    let mut mem = MemoryIndex::new();
    if mem
        .register_bundle(BundleRegistration::with_defaults(bk.clone()))
        .is_err()
    {
        return;
    }
    let mut raw_bytes: u64 = 0;
    for rel in &subset {
        if let Ok(rp) = RelativePath::parse(rel)
            && let Ok(text) = fs::read_to_string(root.join(rel))
        {
            raw_bytes = raw_bytes.saturating_add(u64::try_from(text.len()).unwrap_or(0));
            let _ = mem.upsert_document(&bk, &rp, &text);
        }
    }
    if raw_bytes == 0 {
        return;
    }

    let mut group = c.benchmark_group("snapshot_sharded");
    group.sample_size(15);
    group.measurement_time(Duration::from_secs(5));
    group.throughput(Throughput::Bytes(raw_bytes));

    for (label, compression) in [
        ("deflate", SnapshotCompression::Deflate),
        ("lz4", SnapshotCompression::Lz4),
        ("none", SnapshotCompression::None),
    ] {
        let opts = SnapshotOptions {
            include_source_text: true,
            compression,
        };
        group.bench_function(format!("osnp_export_{label}"), |b| {
            b.iter(|| black_box(mem.export_snapshot(opts)));
        });

        if let Ok(encoded) = mem.export_snapshot(opts) {
            group.bench_function(format!("osnp_decode_{label}"), |b| {
                b.iter(|| black_box(MemoryIndex::from_snapshot(&encoded)));
            });
        }
    }

    let sharded_opts = ShardedSnapshotOptions {
        include_source_text: true,
        include_deps: false,
        compression: SnapshotCompression::Deflate,
        ..ShardedSnapshotOptions::default()
    };
    if let Ok(bundle) = mem.export_sharded_snapshot(sharded_opts) {
        group.bench_function("osnm_stage1_meta_only_hydrate", |b| {
            b.iter(|| {
                if let Ok(mut idx) = MemoryIndex::from_shard_manifest(&bundle.manifest_bytes) {
                    for shard in &bundle.shards {
                        if shard.descriptor.role == ShardRole::Meta {
                            let _ = idx.load_shard(&shard.bytes);
                        }
                    }
                    let _ = black_box(idx.shard_state());
                }
            });
        });

        group.bench_function("osnm_full_hydrate_deflate", |b| {
            b.iter(|| {
                if let Ok(mut idx) = MemoryIndex::from_shard_manifest(&bundle.manifest_bytes) {
                    for shard in &bundle.shards {
                        let _ = idx.load_shard(&shard.bytes);
                    }
                    let _ = black_box(idx.shard_state());
                }
            });
        });
    }

    group.finish();
}

criterion_group!(benches, bench_snapshot_sharded);
criterion_main!(benches);
