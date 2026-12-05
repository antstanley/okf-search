//! Criterion native store open/reopen/status and one-shot `okf-search --json` CLI latency benchmark.

use std::hint::black_box;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use okf_search::{
    AccessMode, BundleConfig, BundleKey, FreshnessMode, KnowledgeIndex, OpenOptions, StatusRequest,
};
use okf_search_bench::{
    CorpusScale, resolve_corpus_root, select_stratified_subset, stage_subset_tempdir,
};
use tempfile::TempDir;

fn bench_storage_cli(c: &mut Criterion) {
    let (_name, root) = resolve_corpus_root();
    let Ok(subset) = select_stratified_subset(&root, CorpusScale::Scale100) else {
        return;
    };
    let Ok(staged) = stage_subset_tempdir(&root, &subset) else {
        return;
    };
    let Ok(store_dir) = TempDir::new() else {
        return;
    };
    let Ok(bk) = BundleKey::parse("bench") else {
        return;
    };

    let write_opts = OpenOptions {
        bundles: vec![BundleConfig::from_root(
            bk.clone(),
            staged.path().to_path_buf(),
        )],
        store_dir: Some(store_dir.path().to_path_buf()),
        ..OpenOptions::default()
    };
    let Ok(mut idx) = KnowledgeIndex::open(write_opts) else {
        return;
    };
    if idx.reindex().is_err() {
        return;
    }

    let ro_opts = OpenOptions {
        bundles: vec![BundleConfig::from_root(bk, staged.path().to_path_buf())],
        store_dir: Some(store_dir.path().to_path_buf()),
        access: AccessMode::ReadOnly,
        ..OpenOptions::default()
    };
    let status_req = StatusRequest {
        freshness: Some(FreshnessMode::Metadata),
        as_of: None,
    };

    let mut group = c.benchmark_group("storage_cli");
    group.sample_size(20);
    group.measurement_time(Duration::from_secs(5));
    group.throughput(Throughput::Elements(1));

    group.bench_function("native_store_reopen_and_status", |b| {
        b.iter(|| {
            if let Ok(ro) = KnowledgeIndex::open(ro_opts.clone()) {
                let _ = black_box(ro.search().status(&status_req));
            }
        });
    });

    // Optional one-shot CLI invocation benchmark when `target/release/okf-search` or debug exists.
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cli_candidate = repo_root.join("target/release/okf-search");
    let cli_bin = if cli_candidate.is_file() {
        Some(cli_candidate)
    } else {
        let dbg = repo_root.join("target/debug/okf-search");
        dbg.is_file().then_some(dbg)
    };
    if let Some(bin) = cli_bin {
        let store_str = store_dir.path().display().to_string();
        group.bench_function("cli_oneshot_status_json", |b| {
            b.iter(|| {
                let out = Command::new(&bin)
                    .args(["--store", &store_str, "--read-only", "--json", "status"])
                    .output();
                black_box(out)
            });
        });
    }

    group.finish();
}

criterion_group!(benches, bench_storage_cli);
criterion_main!(benches);
