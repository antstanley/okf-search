//! Criterion clean `reindex`, no-op `sync`, proportional body-edit `sync`, and `MemoryIndex`
//! direct mutation benchmarks using isolated temporary copies of the corpus subset.

use std::fs;
use std::hint::black_box;
use std::time::Duration;

use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use okf_search::{
    BundleConfig, BundleKey, BundleRegistration, KnowledgeIndex, MemoryIndex, OpenOptions,
    RelativePath,
};
use okf_search_bench::{
    CorpusScale, resolve_corpus_root, select_stratified_subset, stage_subset_tempdir,
};
use tempfile::TempDir;

fn bench_index_sync(c: &mut Criterion) {
    let (_name, root) = resolve_corpus_root();
    let Ok(subset) = select_stratified_subset(&root, CorpusScale::Scale100) else {
        return;
    };
    let Ok(staged) = stage_subset_tempdir(&root, &subset) else {
        return;
    };
    let Ok(bk) = BundleKey::parse("bench") else {
        return;
    };

    let mut group = c.benchmark_group("index_sync");
    group.sample_size(10);
    group.measurement_time(Duration::from_secs(5));
    group.throughput(Throughput::Elements(
        u64::try_from(subset.len()).unwrap_or(1),
    ));

    group.bench_function("clean_reindex_scale_100", |b| {
        b.iter_batched(
            || {
                let store = TempDir::new().ok()?;
                let opts = OpenOptions {
                    bundles: vec![BundleConfig::from_root(
                        bk.clone(),
                        staged.path().to_path_buf(),
                    )],
                    store_dir: Some(store.path().to_path_buf()),
                    ..OpenOptions::default()
                };
                let idx = KnowledgeIndex::open(opts).ok()?;
                Some((store, idx))
            },
            |setup| {
                if let Some((_store, mut idx)) = setup {
                    let _ = black_box(idx.reindex());
                }
            },
            BatchSize::PerIteration,
        );
    });

    // No-op sync on an already indexed NativeStore.
    if let Ok(noop_store) = TempDir::new() {
        let opts = OpenOptions {
            bundles: vec![BundleConfig::from_root(
                bk.clone(),
                staged.path().to_path_buf(),
            )],
            store_dir: Some(noop_store.path().to_path_buf()),
            ..OpenOptions::default()
        };
        if let Ok(mut idx) = KnowledgeIndex::open(opts)
            && idx.reindex().is_ok()
        {
            group.bench_function("noop_sync_scale_100", |b| {
                b.iter(|| black_box(idx.sync()));
            });
        }
    }

    // MemoryIndex direct upsert benchmark verifying proportional zero-rebind body edit.
    let mut mem = MemoryIndex::new();
    let _ = mem.register_bundle(BundleRegistration::with_defaults(bk.clone()));
    for rel in &subset {
        if let Ok(rp) = RelativePath::parse(rel)
            && let Ok(text) = fs::read_to_string(staged.path().join(rel))
        {
            let _ = mem.upsert_document(&bk, &rp, &text);
        }
    }
    if let Ok(edit_rp) = RelativePath::parse("bench-edit-target.md") {
        let _ = mem.upsert_document(
            &bk,
            &edit_rp,
            "---\ntype: Metric\ntitle: Edit Target\n---\nInitial body.\n",
        );
        let mut rev: u64 = 0;
        group.throughput(Throughput::Elements(1));
        group.bench_function("memory_upsert_body_edit", |b| {
            b.iter(|| {
                rev = rev.saturating_add(1);
                let content = format!(
                    "---\ntype: Metric\ntitle: Edit Target\n---\nUpdated body revision {rev}.\n"
                );
                let report = mem.upsert_document(&bk, &edit_rp, &content);
                if let Ok(ref rep) = report {
                    assert_eq!(rep.rebound_documents, 0);
                }
                black_box(report)
            });
        });
    }

    group.finish();
}

criterion_group!(benches, bench_index_sync);
criterion_main!(benches);
