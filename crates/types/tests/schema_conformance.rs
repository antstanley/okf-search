//! Schema conformance, boundary validation, and property tests for `okf-search-types`.

#![cfg(test)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use okf_search_types::{
    AccuracyQuery, AccuracyQueryRequest, AccuracyRunReport, AdmissionPolicy, AnalysisMode,
    BundleKey, BundleRegistration, CliEnvelope, CliResultPayload, ComputationMetadata, Concept,
    ConceptId, ContentHash, ContentStaleness, CountPrecision, Coverage, DeclaredTrustTier,
    DetailLevel, Diagnostic, DiagnosticSeverity, DiagnosticsResult, DocumentId, DocumentInput,
    DocumentKind, DocumentRecord, DuplicateKeyRecord, EdgeId, EntityId, EntityKind, ErrorCode,
    ErrorEnvelope, EvalFamily, EvalSplit, Excerpt, ExcerptRole, FamilyMetrics, FieldNormalization,
    FieldRole, FootnoteDefinition, FootnoteDefinitionId, FreshnessMode, Frontmatter, GenerationId,
    IndexGeneration, LifecycleSummary, LineSpan, LookupBy, LookupRequest, LookupResult,
    MetadataMapEntry, MetadataValue, MutationOp, OccurrenceId, OccurrenceKind, QueryFilters,
    QueryLimits, RankingStrategy, ReadRequest, ReadResult, ReadTarget, ReferenceOccurrence,
    RelationContext, RelationEdge, RelationKind, RelationsRequest, RelationsResult, RelativePath,
    ResolutionMethod, ResourceKind, ResultContext, RetrievalPlan, RetrievalRoute,
    SearchGranularity, SearchIntent, SearchItem, SearchOptions, SearchRequest, SearchResult,
    Section, SectionId, ShardDescriptor, ShardLoadState, ShardManifest, ShardRole,
    SnapshotCompression, SourceDeclaration, SourceDeclarationId, SourceIdentity, SourceRegion,
    SourceSpan, SourceVerification, StalenessReport, StatusResult, StoreCounts, SyncReport,
    TargetResolution, TargetState, TermMatch, Timestamp, TraversalDirection, Truncation,
    TruncationKind, TrustSummary, VerifiedEntry, VersionVector, limits,
};
use proptest::prelude::*;
use serde::Serialize;
use serde_json::{Map, Value};

fn workspace_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("crates/types sits two levels below workspace root")
        .to_path_buf()
}

fn validate_against_def<T: Serialize>(def_name: &str, value: &T) {
    let root = workspace_root();
    let global_text = std::fs::read_to_string(root.join(".specs/canonical-types.schema.json"))
        .expect("read global schema");
    let pkg_text =
        std::fs::read_to_string(root.join(".specs/okf-search/specs/canonical-types.schema.json"))
            .expect("read package schema");
    let global_json: Value = serde_json::from_str(&global_text).expect("parse global schema");
    let pkg_json: Value = serde_json::from_str(&pkg_text).expect("parse package schema");

    let target_ref = if let Some(bare) = def_name.strip_prefix("global:") {
        format!("https://okf-search.dev/schemas/canonical-types.schema.json#/$defs/{bare}")
    } else {
        format!(
            "https://okf-search.dev/schemas/okf-search-canonical-types.schema.json#/$defs/{def_name}"
        )
    };
    let wrapper = serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": target_ref
    });

    let registry = jsonschema::Registry::new()
        .add(
            "https://okf-search.dev/schemas/canonical-types.schema.json",
            jsonschema::Resource::from_contents(global_json),
        )
        .expect("register global schema")
        .add(
            "https://okf-search.dev/schemas/okf-search-canonical-types.schema.json",
            jsonschema::Resource::from_contents(pkg_json),
        )
        .expect("register package schema")
        .prepare()
        .expect("prepare JSON schema registry");
    let validator = jsonschema::draft202012::options()
        .with_registry(&registry)
        .should_validate_formats(true)
        .build(&wrapper)
        .expect("compile JSON schema validator");

    let instance = serde_json::to_value(value).expect("serialize test value");
    if let Err(err) = validator.validate(&instance) {
        panic!("schema validation failed for {def_name}: {err}\ninstance: {instance}");
    }
}

fn sample_hash() -> ContentHash {
    ContentHash::parse(format!("blake3:{}", "a".repeat(64))).unwrap()
}

fn sample_span() -> SourceSpan {
    SourceSpan::new(0, 42, 1, 3).unwrap()
}

fn sample_source_decl() -> SourceDeclaration {
    SourceDeclaration {
        id: SourceDeclarationId::parse(format!("src_{}", "2".repeat(32))).unwrap(),
        document_id: DocumentId::parse(format!("doc_{}", "1".repeat(32))).unwrap(),
        source_id: Some("margin-standard".to_owned()),
        declaration_ordinal: 0,
        duplicate_id: false,
        resource: "policies/margin-standard.md".to_owned(),
        resource_kind: ResourceKind::LocalPath,
        title: Some("Margin Standard".to_owned()),
        author: Some("human:jsmith".to_owned()),
        usage_count: Some(12),
        usage_count_raw: None,
        modified_at: Some("2026-06-15T00:00:00Z".to_owned()),
        usage_window: None,
        resolved_target: Some(TargetResolution {
            state: TargetState::Resolved,
            method: Some(ResolutionMethod::BundleRootFallback),
            target_id: Some(EntityId::parse(format!("con_{}", "3".repeat(32))).unwrap()),
            target_path: Some("policies/margin-standard.md".to_owned()),
            fragment_unverified: None,
        }),
        span: sample_span(),
    }
}

fn sample_context() -> ResultContext {
    let bk = BundleKey::parse("acme").unwrap();
    let rp = RelativePath::parse("metrics/gross-margin.md").unwrap();
    let mut source_identities = BTreeMap::new();
    source_identities.insert(
        "acme:metrics/gross-margin.md".to_owned(),
        SourceIdentity {
            bundle_key: bk.clone(),
            relative_path: rp,
            indexed_hash: Some(sample_hash()),
            observed_hash: Some(sample_hash()),
            verification: SourceVerification::Verified,
        },
    );
    let mut sources_table = BTreeMap::new();
    sources_table.insert("s1".to_owned(), sample_source_decl());
    ResultContext {
        schema_version: limits::WIRE_SCHEMA_VERSION,
        generation_id: Some(GenerationId::parse("g-100-1-1").unwrap()),
        as_of: Timestamp::parse("2026-12-05T10:00:00Z").unwrap(),
        freshness: FreshnessMode::Unchecked,
        versions: VersionVector::current(),
        bundles: vec![BundleRegistration::with_defaults(bk)],
        coverage: Coverage::default(),
        staleness: StalenessReport::default(),
        source_identities,
        sources_table,
        shard_state: Some(ShardLoadState {
            total_shards: 4,
            loaded_shards: 4,
            loaded_roles: vec![ShardRole::Meta, ShardRole::Regions],
            unloaded_roles: Vec::new(),
            missing_shard_ids: Vec::new(),
        }),
    }
}

fn sample_item() -> SearchItem {
    SearchItem {
        entity_id: EntityId::parse(format!("con_{}", "4".repeat(32))).unwrap(),
        entity_kind: EntityKind::Concept,
        bundle_key: BundleKey::parse("acme").unwrap(),
        relative_path: RelativePath::parse("metrics/gross-margin.md").unwrap(),
        concept_key: Some("metrics/gross-margin".to_owned()),
        title: "Gross Margin".to_owned(),
        concept_type: Some("Metric".to_owned()),
        description: Some("Gross margin metric".to_owned()),
        tags: vec!["finance".to_owned()],
        trust: Some(TrustSummary {
            declared_trust_tier: DeclaredTrustTier::HumanReviewed,
            verification_metadata_valid: true,
            verified_entries: vec![VerifiedEntry {
                by: Some("human:jsmith".to_owned()),
                at: Some("2026-07-01T09:00:00Z".to_owned()),
                method: None,
                note: None,
                valid: true,
            }],
            edited_after_verification: false,
        }),
        lifecycle: Some(LifecycleSummary {
            status: "stable".to_owned(),
            generated_at: Some("2026-06-30T14:00:00Z".to_owned()),
            stale_after: Some(Timestamp::parse("2026-12-31T00:00:00Z").unwrap()),
            stale_after_raw: Some("2026-12-31T00:00:00Z".to_owned()),
            staleness: Some(ContentStaleness::Fresh),
        }),
        metadata_inherited: false,
        connected: false,
        score: Some(12.5),
        metadata_rank: Some(1),
        body_rank: Some(2),
        excerpts: vec![Excerpt {
            role: ExcerptRole::Primary,
            bundle_key: BundleKey::parse("acme").unwrap(),
            relative_path: RelativePath::parse("metrics/gross-margin.md").unwrap(),
            source_hash: sample_hash(),
            span: sample_span(),
            text: "Revenue minus COGS.[^margin-standard]".to_owned(),
            heading_ancestry: vec!["Definition".to_owned()],
            table_header: None,
            fence_info: None,
            source_refs: vec!["s1".to_owned()],
            attribution_complete: true,
        }],
        omitted_regions: 0,
    }
}

fn sample_frontmatter() -> Frontmatter {
    let mut raw_fields = BTreeMap::new();
    raw_fields.insert(
        "type".to_owned(),
        MetadataValue::String {
            value: "Metric".to_owned(),
            span: sample_span(),
        },
    );
    raw_fields.insert(
        "nested".to_owned(),
        MetadataValue::Map {
            entries: vec![MetadataMapEntry {
                key: "items".to_owned(),
                value: MetadataValue::List {
                    items: vec![MetadataValue::Null {
                        span: sample_span(),
                    }],
                    span: sample_span(),
                },
            }],
            span: sample_span(),
        },
    );
    Frontmatter {
        present: true,
        closed: true,
        has_unsupported: false,
        partial_coverage: false,
        span: Some(sample_span()),
        raw_fields,
        duplicate_keys: vec![DuplicateKeyRecord {
            key: "type".to_owned(),
            path: Vec::new(),
            spans: vec![sample_span(), sample_span()],
        }],
    }
}

#[test]
fn core_entity_types_conform_to_json_schema() {
    let bk = BundleKey::parse("acme").unwrap();
    let rp = RelativePath::parse("metrics/gross-margin.md").unwrap();
    let doc_id = DocumentId::parse(format!("doc_{}", "1".repeat(32))).unwrap();
    let con_id = ConceptId::parse(format!("con_{}", "2".repeat(32))).unwrap();
    let sec_id = SectionId::parse(format!("sec_{}", "3".repeat(32))).unwrap();

    validate_against_def(
        "global:ErrorEnvelope",
        &ErrorEnvelope::new(ErrorCode::InvalidRequest, "bad input"),
    );
    validate_against_def(
        "global:Truncation",
        &Truncation::new(TruncationKind::Results, 8, Some(4), "results truncated"),
    );
    validate_against_def("AdmissionPolicy", &AdmissionPolicy::default());
    validate_against_def("SourceDeclaration", &sample_source_decl());
    validate_against_def(
        "DocumentRecord",
        &DocumentRecord {
            id: doc_id.clone(),
            bundle_key: bk.clone(),
            relative_path: rp.clone(),
            kind: DocumentKind::Concept,
            source_hash: sample_hash(),
            byte_len: 42,
            line_count: 3,
            concept_id: Some(con_id.clone()),
            frontmatter: Some(sample_frontmatter()),
            diagnostics: vec![Diagnostic {
                code: "duplicate-key".to_owned(),
                severity: DiagnosticSeverity::Warning,
                bundle_key: Some(bk.clone()),
                document_id: Some(doc_id.clone()),
                relative_path: Some(rp.clone()),
                span: Some(sample_span()),
                message: "duplicate key".to_owned(),
            }],
        },
    );
    validate_against_def(
        "Concept",
        &Concept {
            id: con_id.clone(),
            bundle_key: bk.clone(),
            document_id: doc_id.clone(),
            relative_path: rp.clone(),
            concept_key: "metrics/gross-margin".to_owned(),
            title: "Gross Margin".to_owned(),
            concept_type: Some("Metric".to_owned()),
            description: None,
            resource: None,
            tags: vec!["finance".to_owned()],
            trust: TrustSummary::default(),
            lifecycle: LifecycleSummary::default(),
            computation: Some(ComputationMetadata {
                runtime: Some("bigquery".to_owned()),
                ..ComputationMetadata::default()
            }),
            span: sample_span(),
        },
    );
    validate_against_def(
        "Section",
        &Section {
            id: sec_id,
            bundle_key: bk,
            document_id: doc_id,
            relative_path: rp,
            parent_id: con_id.to_entity_id(),
            heading_level: 1,
            heading_text: "Definition".to_owned(),
            heading_ancestry: vec!["Definition".to_owned()],
            duplicate_ordinal: 0,
            span: sample_span(),
            heading_span: sample_span(),
        },
    );
}

#[test]
fn graph_and_region_types_conform_to_json_schema() {
    let doc_id = DocumentId::parse(format!("doc_{}", "1".repeat(32))).unwrap();
    let con_id = ConceptId::parse(format!("con_{}", "2".repeat(32))).unwrap();
    let fn_id = FootnoteDefinitionId::parse(format!("fn_{}", "4".repeat(32))).unwrap();
    let occ_id = OccurrenceId::parse(format!("occ_{}", "5".repeat(32))).unwrap();
    let edg_id = EdgeId::parse(format!("edg_{}", "6".repeat(32))).unwrap();

    validate_against_def(
        "FootnoteDefinition",
        &FootnoteDefinition {
            id: fn_id,
            document_id: doc_id.clone(),
            label: "margin-standard".to_owned(),
            span: sample_span(),
            matched_source_id: None,
            outbound_occurrence_ids: vec![occ_id.clone()],
        },
    );
    validate_against_def(
        "ReferenceOccurrence",
        &ReferenceOccurrence {
            id: occ_id,
            document_id: doc_id.clone(),
            owner_id: con_id.to_entity_id(),
            source_hash: sample_hash(),
            span: sample_span(),
            kind: OccurrenceKind::Cites,
            field_role: None,
            raw_destination: "margin-standard".to_owned(),
            decoded_path: None,
            query: None,
            fragment: None,
            footnote_label: Some("margin-standard".to_owned()),
            resolution: TargetResolution {
                state: TargetState::Resolved,
                method: None,
                target_id: None,
                target_path: None,
                fragment_unverified: None,
            },
        },
    );
    validate_against_def(
        "RelationEdge",
        &RelationEdge {
            id: edg_id,
            from_id: con_id.to_entity_id(),
            kind: RelationKind::FieldRef,
            field_role: Some(FieldRole::Executor),
            target_state: TargetState::Missing,
            to_id: None,
            to_display: "skills/run.md".to_owned(),
            occurrence_count: 1,
        },
    );
    validate_against_def(
        "SourceRegion",
        &SourceRegion {
            document_id: doc_id,
            owner_id: con_id.to_entity_id(),
            source_hash: sample_hash(),
            span: sample_span(),
            heading_ancestry: vec!["Definition".to_owned()],
            table_header_span: None,
            fence_info: Some("sql".to_owned()),
        },
    );
}

#[test]
fn mutation_and_snapshot_types_conform_to_json_schema() {
    let bk = BundleKey::parse("acme").unwrap();
    let rp = RelativePath::parse("metrics/gross-margin.md").unwrap();
    let generation = IndexGeneration {
        generation_id: GenerationId::parse("g-1-1-1").unwrap(),
        created_at: Timestamp::parse("2026-12-05T10:00:00Z").unwrap(),
        versions: VersionVector::current(),
        bundles: vec![BundleRegistration::with_defaults(bk.clone())],
        counts: StoreCounts::default(),
        coverage: Coverage::default(),
    };
    validate_against_def("IndexGeneration", &generation);
    validate_against_def(
        "MutationOp",
        &MutationOp::ReplaceBundle {
            bundle_key: bk.clone(),
            documents: vec![DocumentInput {
                relative_path: rp,
                content: "---\ntype: Metric\n---\n".to_owned(),
            }],
        },
    );
    validate_against_def(
        "ShardManifest",
        &ShardManifest {
            format_version: 1,
            compression: SnapshotCompression::Deflate,
            shard_count: 4,
            versions: VersionVector::current(),
            bundles: vec![BundleRegistration::with_defaults(bk)],
            counts: StoreCounts::default(),
            coverage: Coverage::default(),
            shards: vec![ShardDescriptor {
                id: "meta-00".to_owned(),
                role: ShardRole::Meta,
                bucket: 0,
                file: RelativePath::parse("meta-00-0123456789abcdef.osns").unwrap(),
                blake3: sample_hash(),
                compressed_bytes: 128,
                raw_bytes: 512,
                document_count: 1,
            }],
        },
    );
    validate_against_def(
        "SyncReport",
        &SyncReport {
            generation_id: GenerationId::parse("g-1-1-1").unwrap(),
            parsed_documents: 1,
            rebound_documents: 0,
            retained_documents: 0,
            removed_documents: 0,
            quarantined_documents: 0,
            counts: StoreCounts::default(),
            coverage: Coverage::default(),
            elapsed_ms: 5,
            truncations: Vec::new(),
        },
    );
}

fn sample_search_request(bk: &BundleKey) -> SearchRequest {
    SearchRequest {
        query: "gross margin".to_owned(),
        intent: Some(SearchIntent::Terms),
        granularity: Some(SearchGranularity::Concept),
        detail: Some(DetailLevel::Evidence),
        filters: Some(QueryFilters {
            bundle_keys: vec![bk.clone()],
            path_glob: Some("metrics/*.md".to_owned()),
            entity_kinds: vec![EntityKind::Concept],
            concept_types: vec!["Metric".to_owned()],
            tags_any: vec!["finance".to_owned()],
            ..QueryFilters::default()
        }),
        options: Some(SearchOptions {
            analysis: Some(AnalysisMode::Split),
            ranking: Some(RankingStrategy::Fusion),
            normalization: Some(FieldNormalization::Bm25f),
            term_match: Some(TermMatch::AtLeast(2)),
            relation_context: Some(RelationContext::Citations),
            explain: Some(true),
            ..SearchOptions::default()
        }),
        limits: Some(QueryLimits {
            limit: Some(8),
            max_bytes: Some(limits::RESPONSE_BYTES_MAX),
            ..QueryLimits::default()
        }),
        as_of: Some(Timestamp::parse("2026-12-05T10:00:00Z").unwrap()),
    }
}

#[test]
fn search_and_lookup_types_conform_to_json_schema() {
    let bk = BundleKey::parse("acme").unwrap();
    let con_id = ConceptId::parse(format!("con_{}", "2".repeat(32))).unwrap();
    let edg_id = EdgeId::parse(format!("edg_{}", "6".repeat(32))).unwrap();
    let edge = RelationEdge {
        id: edg_id,
        from_id: con_id.to_entity_id(),
        kind: RelationKind::LinksTo,
        field_role: None,
        target_state: TargetState::Resolved,
        to_id: Some(con_id.to_entity_id()),
        to_display: "Gross Margin".to_owned(),
        occurrence_count: 1,
    };
    let search_request = sample_search_request(&bk);
    validate_against_def("SearchRequest", &search_request);
    let search_output = SearchResult {
        context: sample_context(),
        plan: Some(RetrievalPlan {
            query: "gross margin".to_owned(),
            effective_intent: SearchIntent::Terms,
            analyzed_terms: vec!["gross".to_owned(), "margin".to_owned()],
            routes: vec![RetrievalRoute::Metadata, RetrievalRoute::Body],
            navigation_credit_applied: false,
        }),
        items: vec![sample_item()],
        edges: vec![edge],
        total_matches: CountPrecision::Exact { value: 1 },
        truncations: Vec::new(),
    };
    validate_against_def("SearchResult", &search_output);
    validate_against_def(
        "CliEnvelope",
        &CliEnvelope {
            schema_version: 1,
            command: "search".to_owned(),
            request: Map::new(),
            result: CliResultPayload::Search(Box::new(search_output)),
        },
    );
    validate_against_def(
        "LookupRequest",
        &LookupRequest {
            by: LookupBy::ConceptKey,
            value: "metrics/gross-margin".to_owned(),
            filters: None,
            limit: Some(10),
            as_of: None,
        },
    );
    validate_against_def(
        "LookupResult",
        &LookupResult {
            context: sample_context(),
            ambiguous: false,
            items: vec![sample_item()],
            total_matches: CountPrecision::Exact { value: 1 },
            truncations: Vec::new(),
        },
    );
}

#[test]
fn relations_and_read_types_conform_to_json_schema() {
    let bk = BundleKey::parse("acme").unwrap();
    let rp = RelativePath::parse("metrics/gross-margin.md").unwrap();
    let con_id = ConceptId::parse(format!("con_{}", "2".repeat(32))).unwrap();
    let edg_id = EdgeId::parse(format!("edg_{}", "6".repeat(32))).unwrap();
    let edge = RelationEdge {
        id: edg_id,
        from_id: con_id.to_entity_id(),
        kind: RelationKind::LinksTo,
        field_role: None,
        target_state: TargetState::Resolved,
        to_id: Some(con_id.to_entity_id()),
        to_display: "Gross Margin".to_owned(),
        occurrence_count: 1,
    };
    validate_against_def(
        "RelationsRequest",
        &RelationsRequest {
            seed_id: con_id.to_entity_id(),
            direction: Some(TraversalDirection::Both),
            kinds: vec![RelationKind::LinksTo],
            field_roles: Vec::new(),
            target_states: vec![TargetState::Resolved],
            depth: Some(2),
            filters: None,
            limits: None,
            as_of: None,
        },
    );
    validate_against_def(
        "RelationsResult",
        &RelationsResult {
            context: sample_context(),
            seed_id: con_id.to_entity_id(),
            nodes: vec![sample_item()],
            edges: vec![edge],
            occurrences: Vec::new(),
            truncations: Vec::new(),
        },
    );
    validate_against_def(
        "ReadRequest",
        &ReadRequest {
            target: ReadTarget::Coordinates {
                bundle_key: bk,
                relative_path: rp,
                lines: Some(LineSpan::new(1, 10).unwrap()),
            },
            context_lines: Some(2),
            max_bytes: Some(4096),
            as_of: None,
        },
    );
    validate_against_def(
        "ReadResult",
        &ReadResult {
            context: sample_context(),
            entity_id: Some(con_id.to_entity_id()),
            excerpts: vec![sample_item().excerpts.remove(0)],
            truncations: Vec::new(),
        },
    );
}

#[test]
fn status_diagnostics_and_eval_types_conform_to_json_schema() {
    let bk = BundleKey::parse("acme").unwrap();
    let rp = RelativePath::parse("metrics/gross-margin.md").unwrap();
    validate_against_def(
        "StatusResult",
        &StatusResult {
            indexed: true,
            generation: None,
            context: sample_context(),
        },
    );
    validate_against_def(
        "DiagnosticsResult",
        &DiagnosticsResult {
            context: sample_context(),
            diagnostics: Vec::new(),
            total_diagnostics: CountPrecision::Exact { value: 0 },
            truncations: Vec::new(),
        },
    );
    validate_against_def(
        "AccuracyQuery",
        &AccuracyQuery {
            query_id: "q-001".to_owned(),
            corpus_revision: "c8541d9d3765".to_owned(),
            family: EvalFamily::ExactNav,
            split: EvalSplit::Dev,
            request: AccuracyQueryRequest::Search(sample_search_request(&bk)),
            expected_paths: vec![rp],
            expected_entity_ids: Vec::new(),
            required_spans: vec![LineSpan::new(1, 5).unwrap()],
            expected_source_ids: vec!["margin-standard".to_owned()],
        },
    );
    let mut by_family = BTreeMap::new();
    by_family.insert(
        EvalFamily::ExactNav.as_str().to_owned(),
        FamilyMetrics::default(),
    );
    validate_against_def(
        "AccuracyRunReport",
        &AccuracyRunReport {
            schema_version: 1,
            corpus_name: "inkling-research-graph".to_owned(),
            corpus_revision: "c8541d9d3765".to_owned(),
            arm: "auto".to_owned(),
            split: EvalSplit::Dev,
            versions: VersionVector::current(),
            overall: FamilyMetrics::default(),
            by_family,
            elapsed_ms: 42,
        },
    );
}

#[test]
fn boundary_validation_positive_and_negative_space() {
    assert!(BundleKey::parse("").is_err());
    assert!(BundleKey::parse("a").is_ok());
    assert!(BundleKey::parse("a".repeat(128)).is_ok());
    assert!(BundleKey::parse("a".repeat(129)).is_err());
    assert!(BundleKey::parse("-leading-dash").is_err());
    assert!(BundleKey::parse("bad/slash").is_err());

    assert!(RelativePath::parse("").is_err());
    assert!(RelativePath::parse("/abs.md").is_err());
    assert!(RelativePath::parse("dir/").is_err());
    assert!(RelativePath::parse("../escape.md").is_err());
    assert!(RelativePath::parse("a/../b.md").is_err());
    assert!(RelativePath::parse("a/./b.md").is_err());
    assert!(RelativePath::parse("a//b.md").is_err());
    assert!(RelativePath::parse("a\\b.md").is_err());
    assert!(RelativePath::parse("a\0b.md").is_err());
    let valid_path = RelativePath::parse("metrics/gross-margin.md").unwrap();
    assert_eq!(valid_path.concept_key(), "metrics/gross-margin");
    assert_eq!(valid_path.parent_dir(), "metrics");
    assert_eq!(valid_path.file_name(), "gross-margin.md");
    assert_eq!(valid_path.file_stem(), "gross-margin");

    // Hidden dotfiles named `.md` / `dir/.md` / `.markdown` must never panic in `concept_key()`.
    let dot_md = RelativePath::parse(".md").unwrap();
    assert_eq!(dot_md.concept_key(), ".md");
    let nested_dot_md = RelativePath::parse("dir/.md").unwrap();
    assert_eq!(nested_dot_md.concept_key(), "dir/.md");
    let dot_markdown = RelativePath::parse(".markdown").unwrap();
    assert_eq!(dot_markdown.concept_key(), ".markdown");

    // Untrusted VersionVector with version 0 must return false instead of panicking.
    let current = VersionVector::current();
    let mut zero_store = current.clone();
    zero_store.store_format = 0;
    assert!(!current.is_store_compatible(&zero_store));
    let mut zero_snap = current.clone();
    zero_snap.snapshot_format = 0;
    assert!(!current.is_snapshot_compatible(&zero_snap));

    // ReadTarget variants reject unknown fields per JSON schema `additionalProperties: false`.
    let bad_target: Result<ReadTarget, _> = serde_json::from_str(
        r#"{"entity_id":"con_00000000000000000000000000000000","extra":true}"#,
    );
    assert!(bad_target.is_err());

    assert!(ContentHash::parse(format!("blake3:{}", "a".repeat(63))).is_err());
    assert!(ContentHash::parse(format!("blake3:{}", "a".repeat(64))).is_ok());
    assert!(ContentHash::parse(format!("blake3:{}", "a".repeat(65))).is_err());
    assert!(ContentHash::parse(format!("blake3:{}", "A".repeat(64))).is_err());
    assert!(ContentHash::parse("missing-colon").is_err());

    assert!(EntityId::parse(format!("con_{}", "0".repeat(32))).is_ok());
    assert!(EntityId::parse(format!("con_{}", "0".repeat(31))).is_err());
    assert!(EntityId::parse(format!("bad_{}", "0".repeat(32))).is_err());

    assert!(LineSpan::new(0, 1).is_err());
    assert!(LineSpan::new(2, 1).is_err());
    assert_eq!(LineSpan::new(5, 5).unwrap().line_count(), 1);
    assert!(SourceSpan::new(10, 9, 1, 1).is_err());
    assert_eq!(SourceSpan::new(10, 10, 1, 1).unwrap().byte_len(), 0);

    assert!(Timestamp::parse("2026-09-23T10:00:00Z").is_ok());
    assert!(Timestamp::parse("2026-09-23T12:00:00+02:00").is_ok());
    assert_eq!(
        Timestamp::parse("2026-09-23T10:00:00Z").unwrap(),
        Timestamp::parse("2026-09-23T12:00:00+02:00").unwrap()
    );
    assert!(Timestamp::parse("2026-09-23T10:00:00").is_err());
    assert!(Timestamp::parse("2026-09-23").is_err());
    assert!(Timestamp::parse("2026-02-29T00:00:00Z").is_err());
    assert!(Timestamp::parse("2024-02-29T00:00:00Z").is_ok());
    assert!(Timestamp::parse_lenient("2026-02-30").is_err());
    assert!(Timestamp::parse_lenient("September 1 2026").is_err());
    let (lenient_dt, used_fallback) = Timestamp::parse_lenient("2026-09-23T10:00:00").unwrap();
    assert!(used_fallback);
    assert_eq!(
        lenient_dt,
        Timestamp::parse("2026-09-23T10:00:00Z").unwrap()
    );
    let (lenient_date, used_date_fallback) = Timestamp::parse_lenient("2026-09-23").unwrap();
    assert!(used_date_fallback);
    assert_eq!(
        lenient_date,
        Timestamp::parse("2026-09-23T00:00:00Z").unwrap()
    );
}

proptest! {
    #[test]
    fn timestamp_unix_secs_round_trip(secs in -62_135_596_800i64..=253_402_300_799i64) {
        let ts = Timestamp::from_unix_secs(secs);
        let parsed = Timestamp::parse(ts.as_str()).expect("formatted UTC timestamp parses");
        prop_assert_eq!(parsed.unix_secs(), secs);
    }
}
