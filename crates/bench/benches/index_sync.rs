//! Criterion clean `reindex`, no-op `sync`, proportional body-edit `sync`, high-fan-in retitle,
//! add/delete doc, `KnowledgeIndex`/`MemoryIndex` direct mutations, and 16-commit compaction
//! benchmarks using isolated temporary corpus copies so the reference checkout is never modified.

use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::Duration;

use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use okf_search::{
    BundleConfig, BundleKey, BundleRegistration, DocumentInput, KnowledgeIndex, MemoryIndex,
    OpenOptions, RelativePath,
};
use okf_search_bench::{
    CorpusScale, directory_disk_bytes, log_resource_line, resolve_bench_scales,
    resolve_corpus_root, resolve_single_bench_scale, select_stratified_subset,
    stage_subset_tempdir,
};
use tempfile::TempDir;

fn bench_index_sync(c: &mut Criterion) {
    let (_name, root) = resolve_corpus_root();
    let Ok(bk) = BundleKey::parse("bench") else {
        return;
    };

    for scale in resolve_bench_scales(&[CorpusScale::Scale100]) {
        bench_reindex_and_noop(c, &root, scale, &bk);
    }

    let mut_scale = resolve_single_bench_scale(CorpusScale::Scale100);
    bench_incremental_mutations(c, &root, mut_scale, &bk);
}

fn bench_reindex_and_noop(c: &mut Criterion, root: &Path, scale: CorpusScale, bk: &BundleKey) {
    let Ok(subset) = select_stratified_subset(root, scale) else {
        return;
    };
    let (_staged_guard, bundle_root): (Option<TempDir>, PathBuf) = if scale == CorpusScale::Full {
        (None, root.to_path_buf())
    } else {
        let Ok(staged) = stage_subset_tempdir(root, &subset) else {
            return;
        };
        let p = staged.path().to_path_buf();
        (Some(staged), p)
    };

    let (samples, secs) = scale.criterion_timing(false);
    let mut group = c.benchmark_group("index_sync");
    group.sample_size(samples);
    group.measurement_time(Duration::from_secs(secs));
    group.throughput(Throughput::Elements(
        u64::try_from(subset.len()).unwrap_or(1),
    ));

    group.bench_function(format!("clean_reindex_{}", scale.as_str()), |b| {
        b.iter_batched(
            || open_fresh_native(bk, &bundle_root),
            |setup| {
                if let Some((_store, mut idx)) = setup {
                    let _ = black_box(idx.reindex());
                }
            },
            BatchSize::PerIteration,
        );
    });

    if let Some((noop_store, mut idx)) = open_fresh_native(bk, &bundle_root)
        && let Ok(rep) = idx.reindex()
    {
        let disk_bytes = directory_disk_bytes(noop_store.path()).unwrap_or(0);
        log_resource_line(
            &format!("index_sync/clean_reindex_{}", scale.as_str()),
            &format!(
                "docs={} concepts={} sections={} edges={} disk_bytes={disk_bytes}",
                rep.counts.documents, rep.counts.concepts, rep.counts.sections, rep.counts.edges
            ),
        );
        let (noop_samples, noop_secs) = scale.criterion_timing(scale == CorpusScale::Scale100);
        group.sample_size(noop_samples);
        group.measurement_time(Duration::from_secs(noop_secs));
        group.bench_function(format!("noop_sync_{}", scale.as_str()), |b| {
            b.iter(|| {
                let res = idx.sync();
                if let Ok(ref s) = res {
                    assert_eq!(s.parsed_documents, 0);
                    assert_eq!(s.rebound_documents, 0);
                }
                black_box(res)
            });
        });
    }
    group.finish();
}

fn bench_incremental_mutations(c: &mut Criterion, root: &Path, scale: CorpusScale, bk: &BundleKey) {
    let Ok(subset) = select_stratified_subset(root, scale) else {
        return;
    };
    let Ok(staged) = stage_subset_tempdir(root, &subset) else {
        return;
    };
    let Some((store_dir, mut idx)) = open_fresh_native(bk, staged.path()) else {
        return;
    };
    if idx.reindex().is_err() {
        return;
    }

    let (samples, secs) = scale.criterion_timing(false);
    let mut group = c.benchmark_group("index_sync_mutations");
    group.sample_size(samples.min(20));
    group.measurement_time(Duration::from_secs(secs.min(15)));
    group.throughput(Throughput::Elements(1));

    bench_native_body_edit(&mut group, &staged, &store_dir, &mut idx, &subset);
    bench_native_retitle(&mut group, &staged, &store_dir, &mut idx, &subset);
    bench_native_add_delete(&mut group, &staged, &mut idx);
    bench_native_direct_upsert_remove(&mut group, bk, &mut idx);
    bench_native_compaction_16(&mut group, bk, &staged);
    bench_memory_mutations(&mut group, bk, &staged, &subset);

    group.finish();
}

fn bench_native_body_edit(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    staged: &TempDir,
    store_dir: &TempDir,
    idx: &mut KnowledgeIndex,
    subset: &[String],
) {
    let target_rel = subset
        .iter()
        .find(|p| p.as_str() == "notes/quantization/kivi.md")
        .or_else(|| subset.first())
        .cloned();
    let Some(rel) = target_rel else {
        return;
    };
    let path = staged.path().join(&rel);
    let Ok(original) = fs::read_to_string(&path) else {
        return;
    };

    let before_bytes = directory_disk_bytes(store_dir.path()).unwrap_or(0);
    let mut rev: u64 = 0;
    let mut logged = false;
    group.bench_function("native_sync_body_edit", |b| {
        b.iter(|| {
            rev = rev.saturating_add(1);
            let updated = format!("{original}\n<!-- bench body edit rev {rev} -->\n");
            let _ = fs::write(&path, updated);
            let res = idx.sync();
            if let Ok(ref rep) = res {
                assert_eq!(rep.parsed_documents, 1);
                assert_eq!(rep.rebound_documents, 0);
                if !logged {
                    let after_bytes = directory_disk_bytes(store_dir.path()).unwrap_or(0);
                    log_resource_line(
                        "index_sync/native_sync_body_edit",
                        &format!(
                            "target={rel} parsed={} rebound={} retained={} disk_delta_bytes={}",
                            rep.parsed_documents,
                            rep.rebound_documents,
                            rep.retained_documents,
                            after_bytes.saturating_sub(before_bytes)
                        ),
                    );
                    logged = true;
                }
            }
            black_box(res)
        });
    });
    let _ = fs::write(&path, original);
    let _ = idx.sync();
}

fn bench_native_retitle(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    staged: &TempDir,
    store_dir: &TempDir,
    idx: &mut KnowledgeIndex,
    subset: &[String],
) {
    let target_rel = subset
        .iter()
        .find(|p| p.as_str() == "notes/article/inkling-ikv.md")
        .or_else(|| subset.get(1))
        .or_else(|| subset.first())
        .cloned();
    let Some(rel) = target_rel else {
        return;
    };
    let path = staged.path().join(&rel);
    let Ok(original) = fs::read_to_string(&path) else {
        return;
    };

    let before_bytes = directory_disk_bytes(store_dir.path()).unwrap_or(0);
    let mut rev: u64 = 0;
    let mut logged = false;
    group.bench_function("native_sync_high_fanin_retitle", |b| {
        b.iter(|| {
            rev = rev.saturating_add(1);
            let updated = replace_frontmatter_title(&original, &format!("Retitled Bench {rev}"));
            let _ = fs::write(&path, updated);
            let res = idx.sync();
            if let Ok(ref rep) = res
                && !logged
            {
                let after_bytes = directory_disk_bytes(store_dir.path()).unwrap_or(0);
                log_resource_line(
                    "index_sync/native_sync_high_fanin_retitle",
                    &format!(
                        "target={rel} parsed={} rebound={} retained={} disk_delta_bytes={}",
                        rep.parsed_documents,
                        rep.rebound_documents,
                        rep.retained_documents,
                        after_bytes.saturating_sub(before_bytes)
                    ),
                );
                logged = true;
            }
            black_box(res)
        });
    });
    let _ = fs::write(&path, original);
    let _ = idx.sync();
}

fn bench_native_add_delete(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    staged: &TempDir,
    idx: &mut KnowledgeIndex,
) {
    let transient = staged.path().join("bench-transient-doc.md");
    let mut rev: u64 = 0;
    group.bench_function("native_sync_add_and_delete", |b| {
        b.iter(|| {
            rev = rev.saturating_add(1);
            let body = format!(
                "---\ntype: Note\ntitle: Transient {rev}\n---\nTemporary benchmark document {rev}.\n"
            );
            let _ = fs::write(&transient, body);
            let add_rep = idx.sync();
            let _ = fs::remove_file(&transient);
            let del_rep = idx.sync();
            black_box((add_rep, del_rep))
        });
    });
}

fn bench_native_direct_upsert_remove(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    bk: &BundleKey,
    idx: &mut KnowledgeIndex,
) {
    let Ok(rp) = RelativePath::parse("bench-direct-upsert.md") else {
        return;
    };
    let mut rev: u64 = 0;
    group.bench_function("native_upsert_and_remove_doc", |b| {
        b.iter(|| {
            rev = rev.saturating_add(1);
            let body = format!(
                "---\ntype: Metric\ntitle: Direct {rev}\n---\nDirect native upsert {rev}.\n"
            );
            let up = idx.upsert_document(bk, &rp, &body);
            let rm = idx.remove_document(bk, &rp);
            black_box((up, rm))
        });
    });
}

fn bench_native_compaction_16(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    bk: &BundleKey,
    staged: &TempDir,
) {
    let Ok(rp) = RelativePath::parse("bench-compact-churn.md") else {
        return;
    };
    let mut logged = false;
    group.bench_function("native_16_commit_compaction", |b| {
        b.iter_batched(
            || {
                let (store, mut idx) = open_fresh_native(bk, staged.path())?;
                idx.reindex().ok()?;
                Some((store, idx))
            },
            |setup| {
                if let Some((store, mut idx)) = setup {
                    let mut peak_bytes = directory_disk_bytes(store.path()).unwrap_or(0);
                    for i in 0..17u32 {
                        let content = format!(
                            "---\ntype: Metric\ntitle: Compaction Target\n---\nChurn iteration {i}.\n"
                        );
                        let _ = idx.upsert_document(bk, &rp, &content);
                        let cur = directory_disk_bytes(store.path()).unwrap_or(0);
                        peak_bytes = peak_bytes.max(cur);
                    }
                    let steady_bytes = directory_disk_bytes(store.path()).unwrap_or(0);
                    if !logged {
                        log_resource_line(
                            "index_sync/native_16_commit_compaction",
                            &format!("peak_disk_bytes={peak_bytes} steady_disk_bytes={steady_bytes}"),
                        );
                        logged = true;
                    }
                    black_box(steady_bytes);
                }
            },
            BatchSize::PerIteration,
        );
    });
}

fn bench_memory_mutations(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    bk: &BundleKey,
    staged: &TempDir,
    subset: &[String],
) {
    let mut mem = MemoryIndex::new();
    let _ = mem.register_bundle(BundleRegistration::with_defaults(bk.clone()));
    let mut docs = Vec::with_capacity(subset.len());
    for rel in subset {
        if let Ok(rp) = RelativePath::parse(rel)
            && let Ok(text) = fs::read_to_string(staged.path().join(rel))
        {
            docs.push(DocumentInput {
                relative_path: rp,
                content: text,
            });
        }
    }
    let _ = mem.replace_bundle(bk, docs);
    let Ok(edit_rp) = RelativePath::parse("bench-edit-target.md") else {
        return;
    };
    let _ = mem.upsert_document(
        bk,
        &edit_rp,
        "---\ntype: Metric\ntitle: Edit Target\n---\nInitial body.\n",
    );
    let mut rev: u64 = 0;
    group.bench_function("memory_upsert_body_edit", |b| {
        b.iter(|| {
            rev = rev.saturating_add(1);
            let content = format!(
                "---\ntype: Metric\ntitle: Edit Target\n---\nUpdated body revision {rev}.\n"
            );
            let report = mem.upsert_document(bk, &edit_rp, &content);
            if let Ok(ref rep) = report {
                assert_eq!(rep.rebound_documents, 0);
            }
            black_box(report)
        });
    });

    let Ok(rm_rp) = RelativePath::parse("bench-mem-transient.md") else {
        return;
    };
    group.bench_function("memory_upsert_and_remove", |b| {
        b.iter(|| {
            rev = rev.saturating_add(1);
            let content = format!("---\ntype: Note\ntitle: Temp {rev}\n---\nBody {rev}.\n");
            let up = mem.upsert_document(bk, &rm_rp, &content);
            let rm = mem.remove_document(bk, &rm_rp);
            black_box((up, rm))
        });
    });
}

fn open_fresh_native(bk: &BundleKey, bundle_root: &Path) -> Option<(TempDir, KnowledgeIndex)> {
    let store = TempDir::new().ok()?;
    let opts = OpenOptions {
        bundles: vec![BundleConfig::from_root(
            bk.clone(),
            bundle_root.to_path_buf(),
        )],
        store_dir: Some(store.path().to_path_buf()),
        ..OpenOptions::default()
    };
    let idx = KnowledgeIndex::open(opts).ok()?;
    Some((store, idx))
}

fn replace_frontmatter_title(doc: &str, new_title: &str) -> String {
    let mut out = String::with_capacity(doc.len().saturating_add(32));
    let mut replaced = false;
    for line in doc.lines() {
        if !replaced && line.starts_with("title:") {
            out.push_str("title: ");
            out.push_str(new_title);
            out.push('\n');
            replaced = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !replaced {
        return format!("---\ntype: Note\ntitle: {new_title}\n---\n{doc}");
    }
    out
}

criterion_group!(benches, bench_index_sync);
criterion_main!(benches);
