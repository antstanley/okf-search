//! Criterion cold-open vs warm-resident query benchmarks covering the full Spec 08 query matrix:
//! `lookup` (`entity_id`, `concept_key`, exact title, duplicate title, resource, prefix), `search`
//! (auto, terms, bm25f, identifiers, phrase, near, literal, filtered, explain), `relations`
//! (1-hop, 2-hop), `read`, `status`, and `diagnostics`.

use std::hint::black_box;
use std::path::PathBuf;
use std::time::Duration;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use okf_search::{
    AccessMode, AnalysisMode, BundleConfig, BundleKey, DiagnosticsRequest, EntityId,
    FieldNormalization, FreshnessMode, KnowledgeIndex, LookupBy, LookupRequest, OpenOptions,
    QueryFilters, ReadRequest, ReadTarget, RelationsRequest, SearchIntent, SearchOptions,
    SearchRequest, StatusRequest, Timestamp, TraversalDirection,
};
use okf_search_bench::{
    CorpusScale, log_resource_line, resolve_corpus_root, resolve_single_bench_scale,
    select_stratified_subset, stage_subset_tempdir,
};
use tempfile::TempDir;

struct QueryFixture {
    is_inkling: bool,
    seed_entity_id: Option<EntityId>,
    concept_key: String,
    exact_title: String,
    duplicate_title: String,
    resource: String,
    prefix: String,
}

fn bench_search(c: &mut Criterion) {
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
    let Ok(as_of) = Timestamp::parse("2026-12-05T00:00:00Z") else {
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
    log_resource_line(
        &format!("search/corpus_{}", scale.as_str()),
        &format!(
            "corpus={corpus_name} docs={} concepts={} sections={} edges={}",
            rep.counts.documents, rep.counts.concepts, rep.counts.sections, rep.counts.edges
        ),
    );

    let fixture = build_query_fixture(&corpus_name, &idx, &as_of);

    let (warm_samples, warm_secs) = scale.criterion_timing(true);
    let mut group = c.benchmark_group("search");
    group.sample_size(warm_samples);
    group.measurement_time(Duration::from_secs(warm_secs));
    group.throughput(Throughput::Elements(1));

    bench_warm_lookups(&mut group, &idx, &as_of, &fixture);
    bench_warm_lexical_searches(&mut group, &idx, &as_of, &fixture);
    bench_warm_positional_and_filtered(&mut group, &idx, &as_of, &fixture);
    bench_warm_graph_read_meta(&mut group, &idx, &as_of, &fixture);

    // Cold first-ranked query on freshly opened read-only NativeStore handle.
    let (cold_samples, cold_secs) = scale.criterion_timing(false);
    group.sample_size(cold_samples);
    group.measurement_time(Duration::from_secs(cold_secs));
    let ro_opts = OpenOptions {
        bundles: vec![BundleConfig::from_root(bk, bundle_root)],
        store_dir: Some(store_dir.path().to_path_buf()),
        access: AccessMode::ReadOnly,
        ..OpenOptions::default()
    };
    let cold_req = SearchRequest::new(if fixture.is_inkling {
        "virtual memory logical token blocks vLLM serving"
    } else {
        "gross margin revenue"
    });
    group.bench_function(format!("cold_open_and_search_{}", scale.as_str()), |b| {
        b.iter(|| {
            if let Ok(fresh) = KnowledgeIndex::open(ro_opts.clone()) {
                let svc = fresh.search().with_as_of(as_of.clone());
                let _ = black_box(svc.search(&cold_req));
            }
        });
    });

    group.finish();
}

fn build_query_fixture(corpus_name: &str, idx: &KnowledgeIndex, as_of: &Timestamp) -> QueryFixture {
    let is_inkling = corpus_name.contains("inkling");
    let svc = idx.search().with_as_of(as_of.clone());
    let concept_key = if is_inkling {
        "notes/papers/pagedattention".to_owned()
    } else {
        "metrics/gross-margin".to_owned()
    };
    let seed_entity_id = svc
        .lookup(&LookupRequest {
            by: LookupBy::ConceptKey,
            value: concept_key.clone(),
            filters: None,
            limit: Some(1),
            as_of: Some(as_of.clone()),
        })
        .ok()
        .and_then(|res| res.items.into_iter().next().map(|i| i.entity_id))
        .or_else(|| {
            svc.lookup(&LookupRequest {
                by: LookupBy::TitlePrefix,
                value: String::new(),
                filters: None,
                limit: Some(1),
                as_of: Some(as_of.clone()),
            })
            .ok()
            .and_then(|res| res.items.into_iter().next().map(|i| i.entity_id))
        });

    QueryFixture {
        is_inkling,
        seed_entity_id,
        concept_key,
        exact_title: if is_inkling {
            "KIVI: A Tuning-Free Asymmetric 2bit Quantization for KV Cache".to_owned()
        } else {
            "Gross Margin".to_owned()
        },
        duplicate_title: if is_inkling {
            "Deep Learning using Rectified Linear Units (ReLU)".to_owned()
        } else {
            "Gross Margin".to_owned()
        },
        resource: if is_inkling {
            "https://arxiv.org/pdf/1706.03762v7".to_owned()
        } else {
            "https://example.com".to_owned()
        },
        prefix: if is_inkling {
            "Deep ".to_owned()
        } else {
            "Gr".to_owned()
        },
    }
}

fn bench_warm_lookups(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    idx: &KnowledgeIndex,
    as_of: &Timestamp,
    fixture: &QueryFixture,
) {
    let svc = idx
        .search()
        .with_as_of(as_of.clone())
        .with_freshness(FreshnessMode::Unchecked);
    if let Some(ref eid) = fixture.seed_entity_id {
        let req = LookupRequest {
            by: LookupBy::EntityId,
            value: eid.as_str().to_owned(),
            filters: None,
            limit: Some(10),
            as_of: Some(as_of.clone()),
        };
        group.bench_function("warm_lookup_entity_id", |b| {
            b.iter(|| black_box(svc.lookup(&req)));
        });
    }

    let cases: [(&str, LookupBy, &str); 5] = [
        (
            "warm_lookup_concept_key",
            LookupBy::ConceptKey,
            &fixture.concept_key,
        ),
        (
            "warm_lookup_exact_title",
            LookupBy::Title,
            &fixture.exact_title,
        ),
        (
            "warm_lookup_duplicate_title",
            LookupBy::Title,
            &fixture.duplicate_title,
        ),
        (
            "warm_lookup_resource",
            LookupBy::Resource,
            &fixture.resource,
        ),
        ("warm_lookup_prefix", LookupBy::TitlePrefix, &fixture.prefix),
    ];
    for (name, by, val) in cases {
        let req = LookupRequest {
            by,
            value: val.to_owned(),
            filters: None,
            limit: Some(10),
            as_of: Some(as_of.clone()),
        };
        group.bench_function(name, |b| b.iter(|| black_box(svc.lookup(&req))));
    }
}

fn bench_warm_lexical_searches(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    idx: &KnowledgeIndex,
    as_of: &Timestamp,
    fixture: &QueryFixture,
) {
    let svc = idx
        .search()
        .with_as_of(as_of.clone())
        .with_freshness(FreshnessMode::Unchecked);
    let auto_q = if fixture.is_inkling {
        "virtual memory logical token blocks vLLM serving"
    } else {
        "gross margin revenue"
    };
    let auto_req = SearchRequest::new(auto_q);
    if let Ok(res) = svc.search(&auto_req)
        && let Ok(bytes) = serde_json::to_vec(&res)
    {
        log_resource_line(
            "search/warm_search_auto",
            &format!(
                "items={} sources_table={} payload_bytes={}",
                res.items.len(),
                res.context.sources_table.len(),
                bytes.len()
            ),
        );
    }
    group.bench_function("warm_search_auto", |b| {
        b.iter(|| black_box(svc.search(&auto_req)));
    });

    let terms_req = SearchRequest {
        intent: Some(SearchIntent::Terms),
        ..SearchRequest::new(auto_q)
    };
    group.bench_function("warm_search_terms", |b| {
        b.iter(|| black_box(svc.search(&terms_req)));
    });

    let bm25f_req = SearchRequest {
        intent: Some(SearchIntent::Terms),
        options: Some(SearchOptions {
            normalization: Some(FieldNormalization::Bm25f),
            ..SearchOptions::default()
        }),
        ..SearchRequest::new(auto_q)
    };
    group.bench_function("warm_search_bm25f", |b| {
        b.iter(|| black_box(svc.search(&bm25f_req)));
    });

    let ident_req = SearchRequest {
        intent: Some(SearchIntent::Terms),
        options: Some(SearchOptions {
            analysis: Some(AnalysisMode::Identifiers),
            ..SearchOptions::default()
        }),
        ..SearchRequest::new(if fixture.is_inkling {
            "PagedAttention"
        } else {
            "Gross"
        })
    };
    group.bench_function("warm_search_identifiers", |b| {
        b.iter(|| black_box(svc.search(&ident_req)));
    });

    let explain_req = SearchRequest {
        options: Some(SearchOptions {
            explain: Some(true),
            ..SearchOptions::default()
        }),
        ..SearchRequest::new(auto_q)
    };
    group.bench_function("warm_search_explain", |b| {
        b.iter(|| black_box(svc.search(&explain_req)));
    });
}

fn bench_warm_positional_and_filtered(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    idx: &KnowledgeIndex,
    as_of: &Timestamp,
    fixture: &QueryFixture,
) {
    let svc = idx
        .search()
        .with_as_of(as_of.clone())
        .with_freshness(FreshnessMode::Unchecked);
    let phrase_q = if fixture.is_inkling {
        "28.4 BLEU"
    } else {
        "gross margin"
    };
    let phrase_req = SearchRequest {
        intent: Some(SearchIntent::Phrase),
        ..SearchRequest::new(phrase_q)
    };
    group.bench_function("warm_search_phrase", |b| {
        b.iter(|| black_box(svc.search(&phrase_req)));
    });

    let near_q = if fixture.is_inkling {
        "pages Walsh–Hadamard quantization"
    } else {
        "gross margin"
    };
    let near_req = SearchRequest {
        intent: Some(SearchIntent::Near),
        options: Some(SearchOptions {
            near_window: Some(8),
            ..SearchOptions::default()
        }),
        ..SearchRequest::new(near_q)
    };
    group.bench_function("warm_search_near", |b| {
        b.iter(|| black_box(svc.search(&near_req)));
    });

    let lit_q = if fixture.is_inkling {
        "-EROFS"
    } else {
        "margin"
    };
    let lit_req = SearchRequest {
        intent: Some(SearchIntent::Literal),
        ..SearchRequest::new(lit_q)
    };
    group.bench_function("warm_search_literal", |b| {
        b.iter(|| black_box(svc.search(&lit_req)));
    });

    let filtered_req = SearchRequest {
        filters: Some(QueryFilters {
            concept_types: if fixture.is_inkling {
                vec!["Research Paper".to_owned()]
            } else {
                vec!["Metric".to_owned()]
            },
            ..QueryFilters::default()
        }),
        ..SearchRequest::new(if fixture.is_inkling {
            "KIVI quantization"
        } else {
            "margin"
        })
    };
    group.bench_function("warm_search_filtered_type", |b| {
        b.iter(|| black_box(svc.search(&filtered_req)));
    });
}

fn bench_warm_graph_read_meta(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    idx: &KnowledgeIndex,
    as_of: &Timestamp,
    fixture: &QueryFixture,
) {
    let svc = idx
        .search()
        .with_as_of(as_of.clone())
        .with_freshness(FreshnessMode::Unchecked);
    let meta_svc = idx.search().with_as_of(as_of.clone());
    if let Some(ref eid) = fixture.seed_entity_id {
        let rel_1hop = RelationsRequest {
            seed_id: eid.clone(),
            direction: Some(TraversalDirection::Both),
            kinds: Vec::new(),
            field_roles: Vec::new(),
            target_states: Vec::new(),
            depth: Some(1),
            filters: None,
            limits: None,
            as_of: Some(as_of.clone()),
        };
        group.bench_function("warm_relations_1hop", |b| {
            b.iter(|| black_box(svc.relations(&rel_1hop)));
        });

        let rel_2hop = RelationsRequest {
            depth: Some(2),
            ..rel_1hop
        };
        group.bench_function("warm_relations_2hop", |b| {
            b.iter(|| black_box(svc.relations(&rel_2hop)));
        });

        let read_req = ReadRequest {
            target: ReadTarget::Entity {
                entity_id: eid.clone(),
            },
            context_lines: Some(0),
            max_bytes: None,
            as_of: Some(as_of.clone()),
        };
        group.bench_function("warm_read_entity", |b| {
            b.iter(|| black_box(svc.read(&read_req)));
        });
    }

    let status_req = StatusRequest::default();
    group.bench_function("warm_status_metadata", |b| {
        b.iter(|| black_box(meta_svc.status(&status_req)));
    });

    let diag_req = DiagnosticsRequest {
        bundle_keys: Vec::new(),
        severities: Vec::new(),
        codes: Vec::new(),
        limit: Some(100),
    };
    group.bench_function("warm_diagnostics", |b| {
        b.iter(|| black_box(svc.diagnostics(&diag_req)));
    });
}

criterion_group!(benches, bench_search);
criterion_main!(benches);
