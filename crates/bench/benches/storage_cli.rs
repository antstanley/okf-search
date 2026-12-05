//! Criterion native store open/reopen/status latency, compaction peak-vs-steady disk accounting,
//! and one-shot `okf-search --json` CLI latency benchmarks honoring `CARGO_TARGET_DIR`.

use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use okf_search::{
    AccessMode, BundleConfig, BundleKey, FreshnessMode, KnowledgeIndex, OpenOptions, RelativePath,
    StatusRequest,
};
use okf_search_bench::{
    CorpusScale, directory_disk_bytes, log_resource_line, resolve_cli_binary, resolve_corpus_root,
    resolve_single_bench_scale, select_stratified_subset, stage_subset_tempdir,
};
use tempfile::TempDir;

fn bench_storage_cli(c: &mut Criterion) {
    let (corpus_name, root) = resolve_corpus_root();
    let scale = resolve_single_bench_scale(CorpusScale::Scale100);
    let Ok(subset) = select_stratified_subset(&root, scale) else {
        return;
    };
    let (_staged_guard, bundle_root): (Option<TempDir>, PathBuf) = if scale == CorpusScale::Full {
        (None, root)
    } else {
        let Ok(staged) = stage_subset_tempdir(&root, &subset) else {
            return;
        };
        let p = staged.path().to_path_buf();
        (Some(staged), p)
    };
    let Ok(store_dir) = TempDir::new() else {
        return;
    };
    let Ok(bk) = BundleKey::parse("bench") else {
        return;
    };

    let write_opts = OpenOptions {
        bundles: vec![BundleConfig::from_root(bk.clone(), bundle_root.clone())],
        store_dir: Some(store_dir.path().to_path_buf()),
        ..OpenOptions::default()
    };
    let Ok(mut idx) = KnowledgeIndex::open(write_opts) else {
        return;
    };
    let Ok(rep) = idx.reindex() else {
        return;
    };
    record_compaction_disk_accounting(
        &corpus_name,
        scale,
        &bk,
        store_dir.path(),
        &mut idx,
        rep.counts.documents,
    );

    let ro_opts = OpenOptions {
        bundles: vec![BundleConfig::from_root(bk, bundle_root)],
        store_dir: Some(store_dir.path().to_path_buf()),
        access: AccessMode::ReadOnly,
        ..OpenOptions::default()
    };
    let (samples, secs) = scale.criterion_timing(false);
    let mut group = c.benchmark_group("storage_cli");
    group.sample_size(samples);
    group.measurement_time(Duration::from_secs(secs));
    group.throughput(Throughput::Elements(1));

    bench_reopen_and_cli(&mut group, &corpus_name, scale, store_dir.path(), &ro_opts);
    group.finish();
}

fn record_compaction_disk_accounting(
    corpus_name: &str,
    scale: CorpusScale,
    bk: &BundleKey,
    store_path: &Path,
    idx: &mut KnowledgeIndex,
    docs: u64,
) {
    let steady_bytes = directory_disk_bytes(store_path).unwrap_or(0);
    log_resource_line(
        &format!("storage_cli/steady_{}", scale.as_str()),
        &format!("corpus={corpus_name} docs={docs} steady_disk_bytes={steady_bytes}"),
    );
    let Ok(churn_rp) = RelativePath::parse("bench-storage-churn.md") else {
        return;
    };
    let mut peak_bytes = steady_bytes;
    for i in 0..17u32 {
        let body = format!("---\ntype: Note\ntitle: Storage Churn\n---\nRevision {i}.\n");
        let _ = idx.upsert_document(bk, &churn_rp, &body);
        let cur = directory_disk_bytes(store_path).unwrap_or(0);
        peak_bytes = peak_bytes.max(cur);
    }
    let _ = idx.remove_document(bk, &churn_rp);
    let post_compact_bytes = directory_disk_bytes(store_path).unwrap_or(0);
    log_resource_line(
        &format!("storage_cli/compaction_{}", scale.as_str()),
        &format!(
            "initial_bytes={steady_bytes} peak_transient_bytes={peak_bytes} post_compact_bytes={post_compact_bytes}"
        ),
    );
}

fn bench_reopen_and_cli(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    corpus_name: &str,
    scale: CorpusScale,
    store_path: &Path,
    ro_opts: &OpenOptions,
) {
    let status_req = StatusRequest {
        freshness: Some(FreshnessMode::Metadata),
        as_of: None,
    };
    group.bench_function(
        format!("native_store_reopen_and_status_{}", scale.as_str()),
        |b| {
            b.iter(|| {
                if let Ok(ro) = KnowledgeIndex::open(ro_opts.clone()) {
                    let _ = black_box(ro.search().status(&status_req));
                }
            });
        },
    );

    let Some(bin) = resolve_cli_binary() else {
        return;
    };
    let store_str = store_path.display().to_string();
    log_resource_line("storage_cli/cli_binary", &bin.display().to_string());

    group.bench_function(format!("cli_oneshot_status_json_{}", scale.as_str()), |b| {
        b.iter(|| {
            let out = Command::new(&bin)
                .args(["--store", &store_str, "--read-only", "--json", "status"])
                .output();
            black_box(out)
        });
    });

    let query = if corpus_name.contains("inkling") {
        "PagedAttention"
    } else {
        "Gross Margin"
    };
    group.bench_function(format!("cli_oneshot_search_json_{}", scale.as_str()), |b| {
        b.iter(|| {
            let out = Command::new(&bin)
                .args([
                    "--store",
                    &store_str,
                    "--read-only",
                    "--json",
                    "search",
                    query,
                ])
                .output();
            black_box(out)
        });
    });
}

criterion_group!(benches, bench_storage_cli);
criterion_main!(benches);
