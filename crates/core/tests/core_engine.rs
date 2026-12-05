//! Unit, integration, and property tests for `okf-search-core`.

#![cfg(test)]

use std::collections::BTreeSet;

use okf_search_core::analyzer::{analyze_query_split, tokenize_identifiers, tokenize_split};
use okf_search_core::id_gen::{concept_id, content_hash_bytes, document_id, shard_bucket};
use okf_search_core::payload::{fit_search_result, serialized_json_bytes};
use okf_search_core::positional::{
    find_literal_witnesses, find_near_witnesses, find_phrase_witnesses,
};
use okf_search_core::resolve::{
    AdmittedTarget, BundleTargetIndex, ResolveContext, classify_resource, normalize_bundle_path,
    percent_decode_once, resolve_reference,
};
use okf_search_core::{
    CoreError, DocumentParser, FixedClock, IndexStore, MemoryStore, NullSourceProvider, ParseError,
    ParseInput, ParseLimits, ParsedDocument, ParsedFootnoteRef, ParsedHeading, ParsedLink,
    ParsedSourceDecl, Projector, ProjectorConfig, QueryContext, QueryEngine, WorkBudget,
    WorkLimits, decode_snapshot, encode_snapshot, export_sharded_snapshot, load_shard_into_store,
    open_from_shard_manifest,
};
use okf_search_types::{
    BundleKey, BundleRegistration, CountPrecision, DocumentKind, EntityKind, ErrorCode,
    FreshnessMode, LifecycleSummary, LookupBy, LookupRequest, MutationOp, QueryFilters,
    QueryLimits, RankingStrategy, ReadRequest, ReadTarget, RelationContext, RelationKind,
    RelationsRequest, RelativePath, ResolutionMethod, ResourceKind, SearchGranularity,
    SearchIntent, SearchOptions, SearchRequest, ShardRole, ShardedSnapshotOptions,
    SnapshotCompression, SnapshotOptions, SourceSpan, TargetState, Timestamp, TraversalDirection,
    TrustSummary,
};
use proptest::prelude::*;

/// Minimal deterministic test parser for core-only tests.
struct StubOkfParser;

fn parse_stub_frontmatter(
    text: &str,
    default_title: &str,
) -> (
    String,
    Option<String>,
    Vec<String>,
    Vec<ParsedSourceDecl>,
    u64,
) {
    let mut title = default_title.to_owned();
    let mut concept_type = Some("Metric".to_owned());
    let mut tags = Vec::new();
    let mut source_decls = Vec::new();
    let mut body_start = 0u64;

    if let Some(rest) = text.strip_prefix("---\n")
        && let Some(end_idx) = rest.find("\n---\n")
    {
        let fm = &rest[..end_idx];
        body_start = u64::try_from(end_idx.saturating_add(9)).unwrap_or(0);
        for (i, line) in fm.lines().enumerate() {
            if let Some(v) = line.strip_prefix("title: ") {
                title = v.trim().to_owned();
            } else if let Some(v) = line.strip_prefix("type: ") {
                concept_type = Some(v.trim().to_owned());
            } else if let Some(v) = line.strip_prefix("tag: ") {
                tags.push(v.trim().to_owned());
            } else if let Some(v) = line.strip_prefix("source: ") {
                let (sid, res) = v.split_once('=').unwrap_or(("s", v));
                let ln = u32::try_from(i.saturating_add(2)).unwrap_or(1);
                source_decls.push(ParsedSourceDecl {
                    source_id: Some(sid.trim().to_owned()),
                    declaration_ordinal: u32::try_from(source_decls.len()).unwrap_or(0),
                    duplicate_id: false,
                    resource: res.trim().to_owned(),
                    title: Some(format!("Source {sid}")),
                    author: None,
                    usage_count: None,
                    usage_count_raw: None,
                    modified_at: None,
                    usage_window: None,
                    span: SourceSpan::new(0, 1, ln, ln).unwrap(),
                });
            }
        }
    }
    (title, concept_type, tags, source_decls, body_start)
}

fn parse_stub_body(
    text: &str,
    body_start: u64,
    line_count: u32,
) -> (Vec<ParsedHeading>, Vec<ParsedLink>, Vec<ParsedFootnoteRef>) {
    let mut headings = Vec::new();
    let mut links = Vec::new();
    let mut footnote_refs = Vec::new();
    let mut offset = 0usize;

    for (idx, line) in text.lines().enumerate() {
        let line_no = u32::try_from(idx.saturating_add(1)).unwrap_or(1);
        let line_start = offset;
        let line_end = offset.saturating_add(line.len());
        offset = line_end.saturating_add(1).min(text.len());
        if u64::try_from(line_start).unwrap_or(0) < body_start {
            continue;
        }
        if let Some(h) = line.strip_prefix("# ") {
            let hspan = SourceSpan::new(
                u64::try_from(line_start).unwrap_or(0),
                u64::try_from(line_end).unwrap_or(0),
                line_no,
                line_no,
            )
            .unwrap();
            let sspan = SourceSpan::new(
                u64::try_from(line_start).unwrap_or(0),
                u64::try_from(text.len()).unwrap_or(0),
                line_no,
                line_count.max(line_no),
            )
            .unwrap();
            headings.push(ParsedHeading {
                level: 1,
                text: h.trim().to_owned(),
                heading_span: hspan,
                section_span: sspan,
            });
        }
        if let Some(open) = line.find("](")
            && let Some(close) = line[open.saturating_add(2)..].find(')')
        {
            let dest_start = open.saturating_add(2);
            let dest_end = dest_start.saturating_add(close);
            let span = SourceSpan::new(
                u64::try_from(line_start.saturating_add(open)).unwrap_or(0),
                u64::try_from(line_start.saturating_add(dest_end).saturating_add(1)).unwrap_or(0),
                line_no,
                line_no,
            )
            .unwrap();
            links.push(ParsedLink {
                span,
                raw_destination: line[dest_start..dest_end].to_owned(),
                in_footnote_label: None,
            });
        }
        if let Some(open) = line.find("[^")
            && let Some(close) = line[open.saturating_add(2)..].find(']')
        {
            let lbl_start = open.saturating_add(2);
            let lbl_end = lbl_start.saturating_add(close);
            let span = SourceSpan::new(
                u64::try_from(line_start.saturating_add(open)).unwrap_or(0),
                u64::try_from(line_start.saturating_add(lbl_end).saturating_add(1)).unwrap_or(0),
                line_no,
                line_no,
            )
            .unwrap();
            footnote_refs.push(ParsedFootnoteRef {
                span,
                label: line[lbl_start..lbl_end].to_owned(),
            });
        }
    }
    (headings, links, footnote_refs)
}

impl DocumentParser for StubOkfParser {
    fn parser_version(&self) -> u32 {
        1
    }

    fn parse(
        &self,
        input: &ParseInput<'_>,
        _limits: &ParseLimits,
    ) -> Result<ParsedDocument, ParseError> {
        let line_count = u32::try_from(input.text.lines().count()).unwrap_or(0);
        let (title, concept_type, tags, source_decls, body_start) =
            parse_stub_frontmatter(input.text, input.relative_path.file_stem());
        let kind = match input.relative_path.file_name() {
            "index.md" => DocumentKind::Index,
            "log.md" => DocumentKind::Log,
            _ if body_start > 0 => DocumentKind::Concept,
            _ => DocumentKind::NonConformant,
        };
        let (headings, links, footnote_refs) = parse_stub_body(input.text, body_start, line_count);
        Ok(ParsedDocument {
            kind,
            byte_len: u64::try_from(input.text.len()).unwrap_or(0),
            line_count,
            body_byte_start: body_start,
            frontmatter: None,
            okf_version: None,
            title,
            concept_type,
            description: None,
            resource: None,
            tags,
            trust: TrustSummary::default(),
            lifecycle: LifecycleSummary::default(),
            computation: None,
            headings,
            links,
            footnote_refs,
            footnote_defs: Vec::new(),
            source_decls,
            field_refs: Vec::new(),
            tables: Vec::new(),
            code_blocks: Vec::new(),
            legacy_citations: None,
            diagnostics: Vec::new(),
        })
    }
}

fn fixed_clock() -> FixedClock {
    FixedClock::new(Timestamp::parse("2026-12-05T10:00:00Z").unwrap())
}

fn sample_target_index(bk: &BundleKey) -> (BundleTargetIndex, okf_search_types::EntityId) {
    let mut target_idx = BundleTargetIndex::default();
    let pol_path = RelativePath::parse("policies/margin.md").unwrap();
    let pol_cid = concept_id(bk, "policies/margin").to_entity_id();
    target_idx.insert_admitted(
        &pol_path,
        AdmittedTarget {
            entity_id: pol_cid.clone(),
            document_id: document_id(bk, &pol_path, DocumentKind::Concept),
            kind: DocumentKind::Concept,
            display: "Margin Policy".to_owned(),
        },
    );
    let dir_doc = RelativePath::parse("tables/orders.md").unwrap();
    target_idx.insert_admitted(
        &dir_doc,
        AdmittedTarget {
            entity_id: concept_id(bk, "tables/orders").to_entity_id(),
            document_id: document_id(bk, &dir_doc, DocumentKind::Concept),
            kind: DocumentKind::Concept,
            display: "Orders".to_owned(),
        },
    );
    target_idx
        .excluded_paths
        .insert("secret/hidden.md".to_owned());
    (target_idx, pol_cid)
}

#[test]
fn link_resolver_enforces_safety_precedence_and_fallback_rules() {
    let bk = BundleKey::parse("acme").unwrap();
    let src_path = RelativePath::parse("metrics/gross-margin.md").unwrap();
    let doc_id = document_id(&bk, &src_path, DocumentKind::Concept);
    let self_id = concept_id(&bk, "metrics/gross-margin").to_entity_id();
    let (target_idx, pol_cid) = sample_target_index(&bk);
    let ctx = ResolveContext {
        bundle_key: &bk,
        document_id: &doc_id,
        self_entity_id: &self_id,
        source_path: &src_path,
        span: SourceSpan::new(0, 10, 1, 1).unwrap(),
        is_frontmatter_path: false,
        compat_root_fallback: true,
    };

    let extless = resolve_reference(&ctx, "../policies/margin#sec-1", &target_idx);
    assert_eq!(extless.resolution.state, TargetState::Resolved);
    assert_eq!(
        extless.resolution.method,
        Some(ResolutionMethod::ExtensionlessMd)
    );
    assert_eq!(extless.resolution.target_id, Some(pol_cid));
    assert_eq!(extless.fragment.as_deref(), Some("sec-1"));

    assert_eq!(
        resolve_reference(&ctx, "../../../etc/passwd", &target_idx)
            .resolution
            .state,
        TargetState::OutsideBundle
    );
    assert_eq!(
        resolve_reference(&ctx, r"C:\Windows\win.ini", &target_idx)
            .resolution
            .state,
        TargetState::Unsupported
    );
    assert_eq!(
        resolve_reference(&ctx, "a\0b.md", &target_idx)
            .resolution
            .state,
        TargetState::Unsupported
    );
    assert_eq!(
        resolve_reference(&ctx, "/tables/", &target_idx)
            .resolution
            .state,
        TargetState::Directory
    );
    let excl = resolve_reference(&ctx, "/secret/hidden.md", &target_idx);
    assert_eq!(excl.resolution.state, TargetState::Excluded);
    assert!(excl.resolution.target_id.is_none());

    let frag = resolve_reference(&ctx, "#definition", &target_idx);
    assert_eq!(
        frag.resolution.method,
        Some(ResolutionMethod::SameDocumentFragment)
    );
    assert_eq!(frag.resolution.target_id, Some(self_id.clone()));

    assert_eq!(
        classify_resource("https://example.com/a.pdf#page=4"),
        ResourceKind::ExternalUri
    );
    assert_eq!(
        classify_resource("all queries in project X"),
        ResourceKind::ScopeDescriptor
    );
    assert_eq!(percent_decode_once("a%20b%ZZc"), "a b%ZZc");

    let fm_ctx = ResolveContext {
        is_frontmatter_path: true,
        ..ctx
    };
    assert_eq!(
        resolve_reference(&fm_ctx, "policies/margin.md", &target_idx)
            .resolution
            .method,
        Some(ResolutionMethod::BundleRootFallback)
    );
    let strict_ctx = ResolveContext {
        compat_root_fallback: false,
        ..fm_ctx
    };
    assert_eq!(
        resolve_reference(&strict_ctx, "policies/margin.md", &target_idx)
            .resolution
            .state,
        TargetState::Missing
    );
}

#[test]
fn analyzer_and_positional_verifiers_cover_camel_identifiers_phrase_near_literal() {
    let split: Vec<String> = tokenize_split("HTTPServer_v2 grossMargin")
        .into_iter()
        .map(|t| t.text)
        .collect();
    assert_eq!(split, vec!["http", "server", "v", "2", "gross", "margin"]);
    assert_eq!(analyze_query_split("the"), vec!["the"]);
    assert_eq!(
        analyze_query_split("the gross margin"),
        vec!["gross", "margin"]
    );

    let idents: Vec<String> = tokenize_identifiers("foo_bar, HTTPServer.")
        .into_iter()
        .map(|t| t.text)
        .collect();
    assert_eq!(idents, vec!["foo_bar", "HTTPServer"]);

    let text = "---\nsource_sha256: abc123\n---\nAchieves 28.4 BLEU on WMT14.\n";
    let mut budget = WorkBudget::new(WorkLimits::default());
    let mut wits = 0;
    let phrase = find_phrase_witnesses(
        text,
        &["28".to_owned(), "4".to_owned(), "BLEU".to_owned()],
        0,
        &mut wits,
        &mut budget,
    );
    assert_eq!(phrase.len(), 1);
    let near = find_near_witnesses(
        text,
        &["WMT14".to_owned(), "Achieves".to_owned()],
        6,
        &mut wits,
        &mut budget,
    );
    assert_eq!(near.len(), 1);
    let lit = find_literal_witnesses(text, "source_sha256: abc123", false, &mut wits, &mut budget);
    assert_eq!(lit.len(), 1);
    assert_eq!(lit[0].span.start_line, 2);
}

fn seed_two_doc_store() -> (MemoryStore, BundleKey) {
    let clock = fixed_clock();
    let parser = StubOkfParser;
    let mut projector = Projector::new(&parser, &clock, ProjectorConfig::default());
    let mut store = MemoryStore::new();
    let bk = BundleKey::parse("acme").unwrap();
    let report = projector
        .apply_mutations(
            &mut store,
            &[],
            &[
                MutationOp::RegisterBundle {
                    bundle: BundleRegistration::with_defaults(bk.clone()),
                },
                MutationOp::UpsertDocument {
                    bundle_key: bk.clone(),
                    relative_path: RelativePath::parse("metrics/gross-margin.md").unwrap(),
                    content: "---\ntype: Metric\ntitle: Gross Margin\nsource: std=policies/margin.md\n---\n# Definition\nRevenue minus full COGS.[^std]\nSee [Policy](../policies/margin.md).\n".to_owned(),
                },
                MutationOp::UpsertDocument {
                    bundle_key: bk.clone(),
                    relative_path: RelativePath::parse("policies/margin.md").unwrap(),
                    content: "---\ntype: Policy\ntitle: Margin Standard\n---\n# Rules\nInclude fulfillment and shipping.\n".to_owned(),
                },
            ],
        )
        .unwrap();
    assert_eq!(report.counts.concepts, 2);
    (store, bk)
}

#[test]
fn incremental_repair_and_compressed_osnp_snapshots() {
    let clock = fixed_clock();
    let parser = StubOkfParser;
    let mut projector = Projector::new(&parser, &clock, ProjectorConfig::default());
    let (mut store, bk) = seed_two_doc_store();

    // Body-only edit decodes 0 unrelated facts.
    let r2 = projector
        .apply_mutations(
            &mut store,
            &[],
            &[MutationOp::UpsertDocument {
                bundle_key: bk.clone(),
                relative_path: RelativePath::parse("policies/margin.md").unwrap(),
                content:
                    "---\ntype: Policy\ntitle: Margin Standard\n---\n# Rules\nUpdated prose.\n"
                        .to_owned(),
            }],
        )
        .unwrap();
    assert_eq!(r2.parsed_documents, 1);
    assert_eq!(r2.rebound_documents, 0);
    assert_eq!(r2.retained_documents, 1);

    // Retitle rebinds direct incoming dependent without reparsing it.
    let r3 = projector
        .apply_mutations(
            &mut store,
            &[],
            &[MutationOp::UpsertDocument {
                bundle_key: bk,
                relative_path: RelativePath::parse("policies/margin.md").unwrap(),
                content:
                    "---\ntype: Policy\ntitle: Margin Standard v2\n---\n# Rules\nUpdated prose.\n"
                        .to_owned(),
            }],
        )
        .unwrap();
    assert_eq!(r3.parsed_documents, 1);
    assert_eq!(r3.rebound_documents, 1);

    // OSNP round-trip across None/Deflate/Lz4 + tamper rejection.
    let snap_state = store.snapshot().unwrap().state().clone();
    for codec in [
        SnapshotCompression::None,
        SnapshotCompression::Deflate,
        SnapshotCompression::Lz4,
    ] {
        let bytes = encode_snapshot(
            &snap_state,
            SnapshotOptions {
                include_source_text: true,
                compression: codec,
            },
        )
        .unwrap();
        let decoded = decode_snapshot(&bytes).unwrap();
        assert_eq!(decoded.generation.counts, snap_state.generation.counts);
        let mut tampered = bytes.clone();
        tampered[25] ^= 0xFF;
        assert_eq!(
            decode_snapshot(&tampered).unwrap_err().code(),
            ErrorCode::CorruptSnapshot
        );
    }
}

#[test]
fn sharded_progressive_hydration_attribution_and_payload_fitting() {
    let clock = fixed_clock();
    let (store, bk) = seed_two_doc_store();
    let snap_state = store.snapshot().unwrap().state().clone();
    let sharded = export_sharded_snapshot(&snap_state, ShardedSnapshotOptions::default()).unwrap();
    let mut hydrated = open_from_shard_manifest(&sharded.manifest_bytes).unwrap();

    for sf in sharded
        .shards
        .iter()
        .filter(|s| s.descriptor.role == ShardRole::Meta)
    {
        load_shard_into_store(&mut hydrated, &sf.bytes).unwrap();
    }
    let qctx = QueryContext {
        clock: &clock,
        source: &NullSourceProvider,
        default_freshness: FreshnessMode::Unchecked,
        as_of_override: None,
        work_limits: WorkLimits::default(),
    };
    let lookup = QueryEngine::lookup(
        &hydrated,
        &LookupRequest {
            by: LookupBy::ConceptKey,
            value: "metrics/gross-margin".to_owned(),
            filters: None,
            limit: Some(10),
            as_of: None,
        },
        &qctx,
    )
    .unwrap();
    assert_eq!(lookup.items.len(), 1);
    assert!(lookup.context.shard_state.is_some());

    // Read before source shards are loaded fails honestly with SourceUnavailable.
    let read_err = QueryEngine::read(
        &hydrated,
        &ReadRequest {
            target: ReadTarget::Coordinates {
                bundle_key: bk.clone(),
                relative_path: RelativePath::parse("metrics/gross-margin.md").unwrap(),
                lines: None,
            },
            context_lines: None,
            max_bytes: None,
            as_of: None,
        },
        &qctx,
    )
    .unwrap_err();
    assert_eq!(read_err.code(), ErrorCode::SourceUnavailable);

    for sf in sharded
        .shards
        .iter()
        .filter(|s| s.descriptor.role != ShardRole::Meta)
    {
        load_shard_into_store(&mut hydrated, &sf.bytes).unwrap();
    }
    let mut search = QueryEngine::search(
        &hydrated,
        &SearchRequest {
            query: "full COGS".to_owned(),
            intent: Some(SearchIntent::Auto),
            granularity: None,
            detail: None,
            filters: None,
            options: Some(SearchOptions {
                explain: Some(true),
                ..SearchOptions::default()
            }),
            limits: Some(QueryLimits {
                max_bytes: Some(65_536),
                ..QueryLimits::default()
            }),
            as_of: None,
        },
        &qctx,
    )
    .unwrap();
    assert_eq!(search.items.len(), 1);
    assert_eq!(search.items[0].excerpts[0].source_refs, vec!["s1"]);
    assert!(search.items[0].excerpts[0].attribution_complete);
    assert!(search.context.sources_table.contains_key("s1"));
    assert!(serialized_json_bytes(&search).unwrap() <= 65_536);

    let err: CoreError = fit_search_result(&mut search, 512).unwrap_err();
    assert_eq!(err.code(), ErrorCode::ResultBudgetExceeded);

    let b = shard_bucket(
        &bk,
        &RelativePath::parse("metrics/gross-margin.md").unwrap(),
        16,
    );
    assert!(b < 16);
    let mut set = BTreeSet::new();
    set.insert(b);
    assert_eq!(set.len(), 1);
}

#[test]
fn sharded_stage2_body_search_out_of_order_shards_and_lazy_single_bucket_read() {
    let parser = StubOkfParser;
    let clock = FixedClock::new(Timestamp::parse("2026-07-02T00:00:00Z").unwrap());
    let mut store = MemoryStore::new();
    let bk = BundleKey::parse("kb").unwrap();
    let mut projector = Projector::new(&parser, &clock, ProjectorConfig::default());

    let mut ops = vec![MutationOp::RegisterBundle {
        bundle: BundleRegistration::with_defaults(bk.clone()),
    }];
    // Create enough documents across multiple buckets so single-bucket lazy loading leaves other buckets unloaded.
    for i in 0..32u32 {
        let extra = if i == 7 {
            "Unique quantum_telemetry_signal phrase inside body region.\n"
        } else {
            "Routine operational metric documentation.\n"
        };
        ops.push(MutationOp::UpsertDocument {
            bundle_key: bk.clone(),
            relative_path: RelativePath::parse(format!("docs/doc-{i:02}.md")).unwrap(),
            content: format!("---\ntype: Metric\ntitle: Doc {i}\n---\n# Overview\n\n{extra}"),
        });
    }
    projector.apply_mutations(&mut store, &[], &ops).unwrap();

    let state = store.snapshot().unwrap().state().clone();
    let bundle = export_sharded_snapshot(
        &state,
        ShardedSnapshotOptions {
            include_source_text: true,
            include_deps: false,
            compression: SnapshotCompression::Deflate,
            target_shard_raw_bytes: 65_536,
        },
    )
    .unwrap();

    // Load `Regions` shards BEFORE `Meta` shards (out-of-order parallel hydration) and NO `Source` shards.
    let mut hydrated = open_from_shard_manifest(&bundle.manifest_bytes).unwrap();
    assert!(hydrated.manifest_header().is_ok());
    for role in [ShardRole::Regions, ShardRole::Meta] {
        for sf in bundle.shards.iter().filter(|s| s.descriptor.role == role) {
            load_shard_into_store(&mut hydrated, &sf.bytes).unwrap();
        }
    }

    let qctx = QueryContext {
        clock: &clock,
        source: &NullSourceProvider,
        default_freshness: FreshnessMode::Unchecked,
        as_of_override: None,
        work_limits: WorkLimits::default(),
    };

    // Stage-2 body search MUST find `quantum_telemetry_signal` without any `source` shards loaded!
    let mut stage2_req = SearchRequest::new("quantum_telemetry_signal");
    stage2_req.intent = Some(SearchIntent::Terms);
    stage2_req.options = Some(SearchOptions {
        ranking: Some(RankingStrategy::Body),
        ..SearchOptions::default()
    });
    let stage2 = QueryEngine::search(&hydrated, &stage2_req, &qctx).unwrap();
    assert_eq!(stage2.items.len(), 1);
    assert_eq!(stage2.items[0].relative_path.as_str(), "docs/doc-07.md");
    assert_eq!(stage2.total_matches, CountPrecision::Exact { value: 1 });

    // Reading doc-07 BEFORE its source shard loads returns SourceUnavailable.
    let read_req = ReadRequest {
        target: ReadTarget::Coordinates {
            bundle_key: bk.clone(),
            relative_path: RelativePath::parse("docs/doc-07.md").unwrap(),
            lines: None,
        },
        context_lines: None,
        max_bytes: None,
        as_of: None,
    };
    let unavail = QueryEngine::read(&hydrated, &read_req, &qctx).unwrap_err();
    assert_eq!(unavail.code(), ErrorCode::SourceUnavailable);

    // Load ONLY doc-07's single `source` bucket -> `read()` MUST succeed!
    let target_bucket = shard_bucket(
        &bk,
        &RelativePath::parse("docs/doc-07.md").unwrap(),
        bundle.manifest.shard_count,
    );
    let src_shard = bundle
        .shards
        .iter()
        .find(|s| s.descriptor.role == ShardRole::Source && s.descriptor.bucket == target_bucket)
        .expect("target source shard");
    load_shard_into_store(&mut hydrated, &src_shard.bytes).unwrap();

    let read_ok = QueryEngine::read(&hydrated, &read_req, &qctx).unwrap();
    assert_eq!(read_ok.excerpts.len(), 1);
    assert!(
        read_ok.excerpts[0]
            .text
            .contains("quantum_telemetry_signal")
    );
}

#[test]
fn incremental_parity_trailing_dir_retitle_display_and_index_removal() {
    let parser = StubOkfParser;
    let clock = FixedClock::new(Timestamp::parse("2026-07-02T00:00:00Z").unwrap());
    let mut store = MemoryStore::new();
    let bk = BundleKey::parse("acme").unwrap();
    let mut projector = Projector::new(&parser, &clock, ProjectorConfig::default());

    projector
        .apply_mutations(
            &mut store,
            &[],
            &[
                MutationOp::RegisterBundle {
                    bundle: BundleRegistration::with_defaults(bk.clone()),
                },
                MutationOp::UpsertDocument {
                    bundle_key: bk.clone(),
                    relative_path: RelativePath::parse("a.md").unwrap(),
                    content: "---\ntype: Metric\ntitle: Doc A\n---\n# Links\nSee [Dir](sub/).\nSee [Target](target.md).\n".to_owned(),
                },
                MutationOp::UpsertDocument {
                    bundle_key: bk.clone(),
                    relative_path: RelativePath::parse("target.md").unwrap(),
                    content: "---\ntype: Metric\ntitle: Initial Title\n---\nBody.\n".to_owned(),
                },
            ],
        )
        .unwrap();

    // Edge display reflects target concept's title, and `sub/` is initially Missing.
    let snap1 = store.snapshot().unwrap();
    let doc_a1 = &snap1.state().documents
        [&okf_search_types::DocumentKey::new(bk.clone(), RelativePath::parse("a.md").unwrap())];
    let target_edge1 = doc_a1
        .edges
        .iter()
        .find(|e| e.kind == RelationKind::LinksTo && e.target_state == TargetState::Resolved)
        .expect("resolved edge to target");
    assert_eq!(target_edge1.to_display, "Initial Title");
    assert!(
        doc_a1
            .occurrences
            .iter()
            .any(|o| o.raw_destination == "sub/" && o.resolution.state == TargetState::Missing)
    );
    drop(snap1);

    // 1. Retitle target.md -> a.md rebinds and `to_display` updates to "Renamed Title".
    let rep_retitle = projector
        .apply_mutations(
            &mut store,
            &[],
            &[MutationOp::UpsertDocument {
                bundle_key: bk.clone(),
                relative_path: RelativePath::parse("target.md").unwrap(),
                content: "---\ntype: Metric\ntitle: Renamed Title\n---\nBody.\n".to_owned(),
            }],
        )
        .unwrap();
    assert_eq!(rep_retitle.rebound_documents, 1);
    let snap2 = store.snapshot().unwrap();
    let doc_a2 = &snap2.state().documents
        [&okf_search_types::DocumentKey::new(bk.clone(), RelativePath::parse("a.md").unwrap())];
    let target_edge2 = doc_a2
        .edges
        .iter()
        .find(|e| e.kind == RelationKind::LinksTo && e.target_state == TargetState::Resolved)
        .expect("resolved edge after retitle");
    assert_eq!(target_edge2.to_display, "Renamed Title");
    drop(snap2);

    // 2. Create `sub/leaf.md` -> `sub/` in a.md MUST rebind from Missing -> Directory!
    let rep_dir = projector
        .apply_mutations(
            &mut store,
            &[],
            &[MutationOp::UpsertDocument {
                bundle_key: bk.clone(),
                relative_path: RelativePath::parse("sub/leaf.md").unwrap(),
                content: "---\ntype: Metric\ntitle: Leaf\n---\nLeaf body.\n".to_owned(),
            }],
        )
        .unwrap();
    assert_eq!(rep_dir.rebound_documents, 1);
    let snap3 = store.snapshot().unwrap();
    let doc_a3 = &snap3.state().documents
        [&okf_search_types::DocumentKey::new(bk.clone(), RelativePath::parse("a.md").unwrap())];
    assert!(
        doc_a3
            .occurrences
            .iter()
            .any(|o| o.raw_destination == "sub/" && o.resolution.state == TargetState::Directory)
    );
    drop(snap3);

    // 3. Removing a non-existent path reports `removed_documents == 0`.
    let rep_noop = projector
        .apply_mutations(
            &mut store,
            &[],
            &[MutationOp::RemoveDocument {
                bundle_key: bk,
                relative_path: RelativePath::parse("does-not-exist.md").unwrap(),
            }],
        )
        .unwrap();
    assert_eq!(rep_noop.removed_documents, 0);
}

#[test]
fn planner_honors_auto_ranking_section_filter_and_section_owned_relation_context() {
    let parser = StubOkfParser;
    let clock = FixedClock::new(Timestamp::parse("2026-07-02T00:00:00Z").unwrap());
    let mut store = MemoryStore::new();
    let bk = BundleKey::parse("acme").unwrap();
    let mut projector = Projector::new(&parser, &clock, ProjectorConfig::default());

    projector
        .apply_mutations(
            &mut store,
            &[],
            &[
                MutationOp::RegisterBundle {
                    bundle: BundleRegistration::with_defaults(bk.clone()),
                },
                MutationOp::UpsertDocument {
                    bundle_key: bk.clone(),
                    relative_path: RelativePath::parse("metrics/margin.md").unwrap(),
                    content: "---\ntype: Metric\ntitle: Margin\n---\n# Definition\n\nMargin links to [Revenue](revenue.md) with body_only_token.\n".to_owned(),
                },
                MutationOp::UpsertDocument {
                    bundle_key: bk.clone(),
                    relative_path: RelativePath::parse("metrics/revenue.md").unwrap(),
                    content: "---\ntype: Metric\ntitle: Revenue\n---\nRecognized revenue.\n".to_owned(),
                },
            ],
        )
        .unwrap();

    let qctx = QueryContext {
        clock: &clock,
        source: &NullSourceProvider,
        default_freshness: FreshnessMode::Unchecked,
        as_of_override: None,
        work_limits: WorkLimits::default(),
    };

    // 1. Auto intent with explicit `ranking: Metadata` must NOT match `body_only_token`.
    let mut meta_req = SearchRequest::new("body_only_token");
    meta_req.intent = Some(SearchIntent::Auto);
    meta_req.options = Some(SearchOptions {
        ranking: Some(RankingStrategy::Metadata),
        ..SearchOptions::default()
    });
    let meta_only = QueryEngine::search(&store, &meta_req, &qctx).unwrap();
    assert_eq!(meta_only.items.len(), 0);

    // 2. Section granularity with `entity_kinds: [Section]` must return matching sections!
    let mut sec_req = SearchRequest::new("body_only_token");
    sec_req.intent = Some(SearchIntent::Auto);
    sec_req.granularity = Some(SearchGranularity::Section);
    sec_req.filters = Some(QueryFilters {
        entity_kinds: vec![EntityKind::Section],
        ..QueryFilters::default()
    });
    let section_hits = QueryEngine::search(&store, &sec_req, &qctx).unwrap();
    assert_eq!(section_hits.items.len(), 1);
    assert_eq!(section_hits.items[0].entity_kind, EntityKind::Section);
    assert!(section_hits.items[0].metadata_inherited);

    // 3. `relation_context: Links` on concept search must surface links authored inside `# Definition`!
    let mut enrich_req = SearchRequest::new("Margin");
    enrich_req.intent = Some(SearchIntent::Auto);
    enrich_req.granularity = Some(SearchGranularity::Concept);
    enrich_req.options = Some(SearchOptions {
        relation_context: Some(RelationContext::Links),
        ..SearchOptions::default()
    });
    let enriched = QueryEngine::search(&store, &enrich_req, &qctx).unwrap();
    assert_ne!(enriched.edges.len(), 0);
    assert!(
        enriched
            .items
            .iter()
            .any(|i| i.connected && i.title == "Revenue")
    );

    // 4. `relations` with `kinds: [LinksTo]` must match only exact LinksTo occurrences.
    let sec_id = section_hits.items[0].entity_id.clone();
    let rel = QueryEngine::relations(
        &store,
        &RelationsRequest {
            seed_id: sec_id,
            direction: Some(TraversalDirection::Out),
            kinds: vec![RelationKind::LinksTo],
            field_roles: Vec::new(),
            target_states: Vec::new(),
            depth: Some(1),
            filters: None,
            limits: None,
            as_of: None,
        },
        &qctx,
    )
    .unwrap();
    assert_eq!(rel.edges.len(), 1);
    assert_eq!(rel.occurrences.len(), 1);
    assert_eq!(rel.occurrences[0].raw_destination, "revenue.md");
}

#[test]
fn non_concept_index_body_edit_triggers_zero_rebinds() {
    let parser = StubOkfParser;
    let clock = FixedClock::new(Timestamp::parse("2026-07-02T00:00:00Z").unwrap());
    let mut store = MemoryStore::new();
    let bk = BundleKey::parse("acme").unwrap();
    let mut projector = Projector::new(&parser, &clock, ProjectorConfig::default());

    projector
        .apply_mutations(
            &mut store,
            &[],
            &[
                MutationOp::RegisterBundle {
                    bundle: BundleRegistration::with_defaults(bk.clone()),
                },
                MutationOp::UpsertDocument {
                    bundle_key: bk.clone(),
                    relative_path: RelativePath::parse("index.md").unwrap(),
                    content: "---\nokf_version: \"0.2\"\n---\n# Root Index\n".to_owned(),
                },
                MutationOp::UpsertDocument {
                    bundle_key: bk.clone(),
                    relative_path: RelativePath::parse("doc.md").unwrap(),
                    content: "---\ntype: Note\ntitle: Doc\n---\nBack to [Root](index.md).\n"
                        .to_owned(),
                },
            ],
        )
        .unwrap();

    let rep = projector
        .apply_mutations(
            &mut store,
            &[],
            &[MutationOp::UpsertDocument {
                bundle_key: bk,
                relative_path: RelativePath::parse("index.md").unwrap(),
                content: "---\nokf_version: \"0.2\"\n---\n# Root Index\nEdited body.\n".to_owned(),
            }],
        )
        .unwrap();
    assert_eq!(rep.parsed_documents, 1);
    assert_eq!(rep.rebound_documents, 0);
    assert_eq!(rep.retained_documents, 1);
}

proptest! {
    #[test]
    fn normalize_bundle_path_never_returns_leading_slash_or_dotdot(
        base in "[a-z0-9/_]{0,24}",
        rel in "[a-z0-9/._-]{0,32}",
    ) {
        if let Some(norm) = normalize_bundle_path(&base, &rel) {
            prop_assert!(!norm.starts_with('/'));
            prop_assert!(!norm.ends_with('/'));
            prop_assert!(!norm.split('/').any(|s| s == ".."));
        }
    }

    #[test]
    fn percent_decode_never_panics_or_expands(raw in ".*") {
        let decoded = percent_decode_once(&raw);
        prop_assert!(decoded.len() <= raw.len());
        let _ = content_hash_bytes(decoded.as_bytes());
    }
}
