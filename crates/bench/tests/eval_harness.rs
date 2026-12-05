#![cfg(test)]
//! Verification tests for `fixtures/eval/inkling-queries.json`, `okf-eval` metrics, per-family
//! regression diffing, and the independent parser-free corpus oracle.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use jsonschema::{Registry, Resource, Validator};
use okf_search::{
    AccuracyQuery, AccuracyQueryRequest, BundleConfig, BundleKey, EvalFamily, EvalSplit,
    KnowledgeIndex, LookupBy, LookupRequest, OpenOptions, RelativePath, SearchRequest, Timestamp,
};
use okf_search_bench::metrics::{EvalArm, EvalRunConfig, diff_reports, evaluate_suite};
use okf_search_bench::oracle::{oracle_literal_matches, scan_corpus_oracle};
use okf_search_bench::{CorpusScale, select_stratified_subset};
use serde_json::Value;
use tempfile::tempdir;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn build_validator(def_ref: &str) -> Validator {
    let root_text = fs::read_to_string(workspace_root().join(".specs/canonical-types.schema.json"))
        .expect("read root schema");
    let okf_text = fs::read_to_string(
        workspace_root().join(".specs/okf-search/specs/canonical-types.schema.json"),
    )
    .expect("read okf schema");

    let registry = Registry::new()
        .add(
            "https://okf-search.dev/schemas/canonical-types.schema.json",
            Resource::from_contents(serde_json::from_str(&root_text).expect("root json")),
        )
        .expect("add root")
        .add(
            "https://okf-search.dev/schemas/okf-search-canonical-types.schema.json",
            Resource::from_contents(serde_json::from_str(&okf_text).expect("okf json")),
        )
        .expect("add okf")
        .prepare()
        .expect("prepare");

    jsonschema::draft202012::options()
        .with_registry(&registry)
        .should_validate_formats(true)
        .build(&serde_json::json!({ "$ref": def_ref }))
        .expect("validator")
}

#[test]
fn inkling_queries_fixture_matches_schema_and_split_invariants() {
    let validator = build_validator(
        "https://okf-search.dev/schemas/okf-search-canonical-types.schema.json#/$defs/AccuracyQuery",
    );
    let raw = fs::read_to_string(workspace_root().join("fixtures/eval/inkling-queries.json"))
        .expect("read inkling-queries.json");
    let json_arr: Vec<Value> = serde_json::from_str(&raw).expect("parse array");
    assert_eq!(json_arr.len(), 25);

    for (idx, item) in json_arr.iter().enumerate() {
        if let Err(err) = validator.validate(item) {
            panic!("inkling-queries.json[{idx}] failed schema validation: {err}");
        }
    }

    let queries: Vec<AccuracyQuery> = serde_json::from_str(&raw).expect("deserialize queries");
    let mut ids = BTreeSet::new();
    let mut families = BTreeSet::new();
    let mut dev_count = 0usize;
    let mut held_out_count = 0usize;

    for q in &queries {
        assert!(
            ids.insert(q.query_id.clone()),
            "duplicate query_id {}",
            q.query_id
        );
        families.insert(q.family);
        match q.split {
            EvalSplit::Dev => dev_count += 1,
            EvalSplit::HeldOut => held_out_count += 1,
        }
    }

    assert_eq!(families.len(), 6, "all 6 EvalFamily values must be covered");
    assert_eq!(dev_count, 15, "dev split must be 60% (15/25)");
    assert_eq!(held_out_count, 10, "held_out split must be 40% (10/25)");
}

#[test]
fn evaluate_suite_report_matches_schema_and_diff_detects_per_family_regression() {
    let validator = build_validator(
        "https://okf-search.dev/schemas/okf-search-canonical-types.schema.json#/$defs/AccuracyRunReport",
    );
    let acme_root = workspace_root().join("fixtures/tree-sitter-okf/bundles/acme_retail");
    let store_dir = tempdir().expect("store dir");
    let bk = BundleKey::parse("acme").expect("bk");

    let mut idx = KnowledgeIndex::open(OpenOptions {
        bundles: vec![BundleConfig::from_root(bk, acme_root.clone())],
        store_dir: Some(store_dir.path().to_path_buf()),
        ..OpenOptions::default()
    })
    .expect("open");
    idx.reindex().expect("reindex");

    let queries = vec![
        AccuracyQuery {
            query_id: "q-nav".to_owned(),
            corpus_revision: "acme-v0.2".to_owned(),
            family: EvalFamily::ExactNav,
            split: EvalSplit::Dev,
            request: AccuracyQueryRequest::Lookup(LookupRequest {
                by: LookupBy::Title,
                value: "Gross Margin".to_owned(),
                filters: None,
                limit: None,
                as_of: None,
            }),
            expected_paths: vec![RelativePath::parse("metrics/gross-margin.md").expect("rp")],
            expected_entity_ids: Vec::new(),
            required_spans: Vec::new(),
            expected_source_ids: Vec::new(),
        },
        AccuracyQuery {
            query_id: "q-search".to_owned(),
            corpus_revision: "acme-v0.2".to_owned(),
            family: EvalFamily::ParaphraseDiscovery,
            split: EvalSplit::Dev,
            request: AccuracyQueryRequest::Search(SearchRequest::new("gross margin COGS")),
            expected_paths: vec![RelativePath::parse("metrics/gross-margin.md").expect("rp")],
            expected_entity_ids: Vec::new(),
            required_spans: Vec::new(),
            expected_source_ids: vec!["margin-standard".to_owned()],
        },
        AccuracyQuery {
            query_id: "q-neg".to_owned(),
            corpus_revision: "acme-v0.2".to_owned(),
            family: EvalFamily::NegativeAndFiltered,
            split: EvalSplit::Dev,
            request: AccuracyQueryRequest::Search(SearchRequest::new("nonexistent_zxq99")),
            expected_paths: Vec::new(),
            expected_entity_ids: Vec::new(),
            required_spans: Vec::new(),
            expected_source_ids: Vec::new(),
        },
    ];

    let as_of = Timestamp::parse("2026-09-22T00:00:00Z").expect("ts");
    let svc = idx.search().with_as_of(as_of);
    let report = evaluate_suite(
        &svc,
        &queries,
        EvalRunConfig {
            corpus_name: "acme_retail",
            corpus_revision: "acme-v0.2",
            arm: EvalArm::Auto,
            split: EvalSplit::Dev,
            elapsed_ms: 12,
        },
    )
    .expect("eval");

    let report_val = serde_json::to_value(&report).expect("to_value");
    if let Err(err) = validator.validate(&report_val) {
        panic!("AccuracyRunReport failed schema validation: {err}");
    }
    assert!(report.overall.hit_at_1 >= 0.99);

    // Regression detection catches a per-family drop cleanly.
    let mut degraded = report.clone();
    degraded
        .by_family
        .get_mut("exact_nav")
        .expect("exact_nav")
        .hit_at_1 = 0.0;
    let regressions = diff_reports(&report, &degraded, 0.005);
    assert!(
        regressions
            .iter()
            .any(|r| r.scope == "exact_nav" && r.metric == "hit_at_1")
    );

    // Independent parser-free oracle cross-check on acme_retail.
    let subset = select_stratified_subset(&acme_root, CorpusScale::Full).expect("subset");
    let oracle_facts = scan_corpus_oracle(&acme_root, &subset).expect("oracle");
    let gm_facts = oracle_facts
        .get("metrics/gross-margin.md")
        .expect("gross-margin facts");
    assert!(gm_facts.joined_source_ids.contains("margin-standard"));

    let literal_hits = oracle_literal_matches(&acme_root, &subset, "Gross Margin").expect("lit");
    assert!(literal_hits.contains("metrics/gross-margin.md"));
}
