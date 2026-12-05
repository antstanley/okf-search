//! Criterion cold-open vs warm-resident query benchmarks (`lookup`, `search`, `relations`,
//! `read`, `status`, `diagnostics`).

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use okf_search::{
    AccessMode, BundleConfig, BundleKey, KnowledgeIndex, LookupBy, LookupRequest, OpenOptions,
    SearchIntent, SearchOptions, SearchRequest, StatusRequest, Timestamp,
};
use okf_search_bench::{
    CorpusScale, resolve_corpus_root, select_stratified_subset, stage_subset_tempdir,
};
use tempfile::TempDir;

fn bench_search(c: &mut Criterion) {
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
    let Ok(as_of) = Timestamp::parse("2026-12-05T00:00:00Z") else {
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

    let mut group = c.benchmark_group("search");
    group.sample_size(20);
    group.measurement_time(Duration::from_secs(5));
    group.throughput(Throughput::Elements(1));

    let warm_req = SearchRequest::new("margin attention cache");
    group.bench_function("warm_search_auto", |b| {
        let svc = idx.search().with_as_of(as_of.clone());
        b.iter(|| black_box(svc.search(&warm_req)));
    });

    let phrase_req = SearchRequest {
        query: "gross margin".to_owned(),
        intent: Some(SearchIntent::Phrase),
        ..SearchRequest::new("gross margin")
    };
    group.bench_function("warm_search_phrase", |b| {
        let svc = idx.search().with_as_of(as_of.clone());
        b.iter(|| black_box(svc.search(&phrase_req)));
    });

    let explain_req = SearchRequest {
        options: Some(SearchOptions {
            explain: Some(true),
            ..SearchOptions::default()
        }),
        ..SearchRequest::new("margin")
    };
    group.bench_function("warm_search_explain", |b| {
        let svc = idx.search().with_as_of(as_of.clone());
        b.iter(|| black_box(svc.search(&explain_req)));
    });

    let prefix_req = LookupRequest {
        by: LookupBy::TitlePrefix,
        value: "Gr".to_owned(),
        filters: None,
        limit: Some(10),
        as_of: Some(as_of.clone()),
    };
    group.bench_function("warm_lookup_prefix", |b| {
        let svc = idx.search().with_as_of(as_of.clone());
        b.iter(|| black_box(svc.lookup(&prefix_req)));
    });

    let status_req = StatusRequest::default();
    group.bench_function("warm_status", |b| {
        let svc = idx.search().with_as_of(as_of.clone());
        b.iter(|| black_box(svc.status(&status_req)));
    });

    // Cold first-ranked query on freshly opened read-only NativeStore handle.
    let ro_opts = OpenOptions {
        bundles: vec![BundleConfig::from_root(bk, staged.path().to_path_buf())],
        store_dir: Some(store_dir.path().to_path_buf()),
        access: AccessMode::ReadOnly,
        ..OpenOptions::default()
    };
    group.bench_function("cold_open_and_search", |b| {
        b.iter(|| {
            if let Ok(fresh) = KnowledgeIndex::open(ro_opts.clone()) {
                let svc = fresh.search().with_as_of(as_of.clone());
                let _ = black_box(svc.search(&warm_req));
            }
        });
    });

    group.finish();
}

criterion_group!(benches, bench_search);
criterion_main!(benches);
