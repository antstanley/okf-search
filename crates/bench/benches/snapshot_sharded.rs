//! Criterion benchmarks comparing single-file `OSNP` vs sharded `OSNM`/`OSNS` (`deflate` vs
//! `lz4` vs `none`, with and without `source` text), Stage-1 `meta`-only, Stage-2 `regions`,
//! lazy single-bucket `source` hydration + verified `read()`, and the 1-doc edit shard-diff
//! invariant (`changed_buckets == 1`).

use std::collections::BTreeMap;
use std::fs;
use std::hint::black_box;
use std::path::Path;
use std::time::Duration;

use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use okf_search::{
    BundleKey, BundleRegistration, DocumentInput, LookupBy, LookupRequest, MemoryIndex,
    ReadRequest, ReadTarget, RelativePath, ShardRole, ShardedFile, ShardedSnapshotBundle,
    ShardedSnapshotOptions, SnapshotCompression, SnapshotOptions,
};
use okf_search_bench::{
    CorpusScale, log_resource_line, resolve_bench_scales, resolve_corpus_root,
    select_stratified_subset,
};

fn bench_snapshot_sharded(c: &mut Criterion) {
    let (_name, root) = resolve_corpus_root();
    let Ok(bk) = BundleKey::parse("bench") else {
        return;
    };

    for scale in resolve_bench_scales(&[CorpusScale::Scale100]) {
        bench_scale_snapshots(c, &root, scale, &bk);
    }
}

fn bench_scale_snapshots(c: &mut Criterion, root: &Path, scale: CorpusScale, bk: &BundleKey) {
    let Ok(subset) = select_stratified_subset(root, scale) else {
        return;
    };
    let (mut mem, raw_bytes, first_rel) = build_memory_index(root, bk, &subset);
    if raw_bytes == 0 {
        return;
    }

    let (samples, secs) = scale.criterion_timing(false);
    let mut group = c.benchmark_group(format!("snapshot_{}", scale.as_str()));
    group.sample_size(samples.min(15));
    group.measurement_time(Duration::from_secs(secs));
    group.throughput(Throughput::Bytes(raw_bytes));

    bench_osnp_matrix(&mut group, &mem, raw_bytes, scale);
    bench_sharded_matrix(&mut group, &mem, raw_bytes, scale, &first_rel);
    verify_single_doc_edit_shard_diff(&mut mem, bk, root, &subset, &first_rel, scale);

    group.finish();
}

fn build_memory_index(
    root: &Path,
    bk: &BundleKey,
    subset: &[String],
) -> (MemoryIndex, u64, String) {
    let mut mem = MemoryIndex::new();
    let _ = mem.register_bundle(BundleRegistration::with_defaults(bk.clone()));
    let mut raw_bytes: u64 = 0;
    let mut first_rel = String::new();
    let mut docs = Vec::with_capacity(subset.len());
    for rel in subset {
        if let Ok(rp) = RelativePath::parse(rel)
            && let Ok(text) = fs::read_to_string(root.join(rel))
        {
            if first_rel.is_empty() {
                first_rel.clone_from(rel);
            }
            raw_bytes = raw_bytes.saturating_add(u64::try_from(text.len()).unwrap_or(0));
            docs.push(DocumentInput {
                relative_path: rp,
                content: text,
            });
        }
    }
    let _ = mem.replace_bundle(bk, docs);
    (mem, raw_bytes, first_rel)
}

fn bench_osnp_matrix(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    mem: &MemoryIndex,
    raw_bytes: u64,
    scale: CorpusScale,
) {
    for include_source in [true, false] {
        let src_tag = if include_source { "with_src" } else { "no_src" };
        for (label, compression) in [
            ("deflate", SnapshotCompression::Deflate),
            ("lz4", SnapshotCompression::Lz4),
            ("none", SnapshotCompression::None),
        ] {
            let opts = SnapshotOptions {
                include_source_text: include_source,
                compression,
            };
            group.bench_function(format!("osnp_export_{label}_{src_tag}"), |b| {
                b.iter(|| black_box(mem.export_snapshot(opts)));
            });
            if let Ok(encoded) = mem.export_snapshot(opts) {
                let ratio = ratio_str(encoded.len(), raw_bytes);
                log_resource_line(
                    &format!("snapshot_{}/osnp_{label}_{src_tag}", scale.as_str()),
                    &format!(
                        "raw_md_bytes={raw_bytes} encoded_bytes={} ratio={ratio}",
                        encoded.len()
                    ),
                );
                group.bench_function(format!("osnp_decode_{label}_{src_tag}"), |b| {
                    b.iter(|| black_box(MemoryIndex::from_snapshot(&encoded)));
                });
            }
        }
    }
}

fn bench_sharded_matrix(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    mem: &MemoryIndex,
    raw_bytes: u64,
    scale: CorpusScale,
    sample_rel: &str,
) {
    let target_rel = if sample_rel.is_empty() {
        "index.md"
    } else {
        sample_rel
    };
    let sample_eid = mem
        .search()
        .lookup(&LookupRequest {
            by: LookupBy::Path,
            value: target_rel.to_owned(),
            filters: None,
            limit: Some(1),
            as_of: None,
        })
        .ok()
        .and_then(|res| res.items.into_iter().next().map(|i| i.entity_id));

    for (label, compression) in [
        ("deflate", SnapshotCompression::Deflate),
        ("lz4", SnapshotCompression::Lz4),
    ] {
        for include_source in [true, false] {
            let src_tag = if include_source { "with_src" } else { "no_src" };
            let sharded_opts = ShardedSnapshotOptions {
                include_source_text: include_source,
                include_deps: false,
                compression,
                ..ShardedSnapshotOptions::default()
            };
            let Ok(bundle) = mem.export_sharded_snapshot(sharded_opts) else {
                continue;
            };
            let total_wire: usize = bundle
                .manifest_bytes
                .len()
                .saturating_add(bundle.shards.iter().map(|s| s.bytes.len()).sum());
            log_resource_line(
                &format!("snapshot_{}/osnm_{label}_{src_tag}", scale.as_str()),
                &format!(
                    "shards={} manifest_bytes={} total_wire_bytes={} ratio={}",
                    bundle.shards.len(),
                    bundle.manifest_bytes.len(),
                    total_wire,
                    ratio_str(total_wire, raw_bytes)
                ),
            );
            group.bench_function(format!("osnm_export_{label}_{src_tag}"), |b| {
                b.iter(|| black_box(mem.export_sharded_snapshot(sharded_opts)));
            });

            if !include_source {
                continue;
            }
            bench_sharded_hydration_stages(group, label, &bundle, sample_eid.as_ref());
        }
    }
}

fn bench_sharded_hydration_stages(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    label: &str,
    bundle: &ShardedSnapshotBundle,
    sample_eid: Option<&okf_search::EntityId>,
) {
    group.bench_function(format!("osnm_stage1_meta_only_{label}"), |b| {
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

    group.bench_function(format!("osnm_stage2_meta_regions_{label}"), |b| {
        b.iter(|| {
            if let Ok(idx) = build_stage2(&bundle.manifest_bytes, &bundle.shards) {
                let _ = black_box(idx.shard_state());
            }
        });
    });

    if let Some(eid) = sample_eid {
        let read_req = ReadRequest {
            target: ReadTarget::Entity {
                entity_id: eid.clone(),
            },
            context_lines: Some(0),
            max_bytes: None,
            as_of: None,
        };
        if let Some(src_shard) = find_source_shard_for_entity(bundle, &read_req) {
            group.bench_function(format!("osnm_lazy_single_source_bucket_{label}"), |b| {
                b.iter_batched(
                    || build_stage2(&bundle.manifest_bytes, &bundle.shards).ok(),
                    |setup| {
                        if let Some(mut idx) = setup {
                            let _ = idx.load_shard(&src_shard.bytes);
                            let res = idx.search().read(&read_req);
                            assert!(res.is_ok());
                            let _ = black_box(res);
                        }
                    },
                    BatchSize::PerIteration,
                );
            });
        }
    }

    group.bench_function(format!("osnm_full_hydrate_{label}"), |b| {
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

fn build_stage2(manifest_bytes: &[u8], shards: &[ShardedFile]) -> okf_search::Result<MemoryIndex> {
    let mut idx = MemoryIndex::from_shard_manifest(manifest_bytes)?;
    for shard in shards {
        if matches!(shard.descriptor.role, ShardRole::Meta | ShardRole::Regions) {
            idx.load_shard(&shard.bytes)?;
        }
    }
    Ok(idx)
}

fn find_source_shard_for_entity<'a>(
    bundle: &'a ShardedSnapshotBundle,
    read_req: &ReadRequest,
) -> Option<&'a ShardedFile> {
    for shard in &bundle.shards {
        if shard.descriptor.role != ShardRole::Source {
            continue;
        }
        if let Ok(mut probe) = build_stage2(&bundle.manifest_bytes, &bundle.shards)
            && probe.load_shard(&shard.bytes).is_ok()
            && probe.search().read(read_req).is_ok()
        {
            return Some(shard);
        }
    }
    None
}

fn verify_single_doc_edit_shard_diff(
    mem: &mut MemoryIndex,
    bk: &BundleKey,
    root: &Path,
    subset: &[String],
    first_rel: &str,
    scale: CorpusScale,
) {
    let target_rel = subset
        .iter()
        .find(|p| p.as_str() == "notes/quantization/kivi.md")
        .map_or(first_rel, String::as_str);
    let Ok(rp) = RelativePath::parse(target_rel) else {
        return;
    };
    let Ok(original) = fs::read_to_string(root.join(target_rel)) else {
        return;
    };
    let opts = ShardedSnapshotOptions {
        include_source_text: true,
        include_deps: false,
        compression: SnapshotCompression::Deflate,
        ..ShardedSnapshotOptions::default()
    };
    let Ok(before) = mem.export_sharded_snapshot(opts) else {
        return;
    };
    let before_hashes: BTreeMap<(ShardRole, u32), String> = before
        .shards
        .iter()
        .map(|s| {
            (
                (s.descriptor.role, s.descriptor.bucket),
                s.descriptor.blake3.as_str().to_owned(),
            )
        })
        .collect();

    let updated = format!("{original}\n<!-- bench shard diff edit -->\n");
    if mem.upsert_document(bk, &rp, &updated).is_err() {
        return;
    }
    if let Ok(after) = mem.export_sharded_snapshot(opts) {
        let mut changed_meta: u32 = 0;
        let mut changed_regions: u32 = 0;
        let mut changed_source: u32 = 0;
        for shard in &after.shards {
            let key = (shard.descriptor.role, shard.descriptor.bucket);
            if before_hashes.get(&key).map(String::as_str) != Some(shard.descriptor.blake3.as_str())
            {
                match shard.descriptor.role {
                    ShardRole::Meta => changed_meta = changed_meta.saturating_add(1),
                    ShardRole::Regions => changed_regions = changed_regions.saturating_add(1),
                    ShardRole::Source => changed_source = changed_source.saturating_add(1),
                    ShardRole::Deps => {}
                }
            }
        }
        assert_eq!(changed_source, 1);
        assert!(changed_meta <= 1);
        log_resource_line(
            &format!("snapshot_{}/single_doc_edit_shard_diff", scale.as_str()),
            &format!(
                "target={target_rel} shard_count={} changed_meta={changed_meta} changed_regions={changed_regions} changed_source={changed_source}",
                after.manifest.shard_count
            ),
        );
    }
    let _ = mem.upsert_document(bk, &rp, &original);
}

fn ratio_str(encoded: usize, raw: u64) -> String {
    if raw == 0 {
        return "n/a".to_owned();
    }
    #[allow(clippy::cast_precision_loss)]
    let pct = (encoded as f64 / raw as f64) * 100.0;
    format!("{pct:.1}%")
}

criterion_group!(benches, bench_snapshot_sharded);
criterion_main!(benches);
