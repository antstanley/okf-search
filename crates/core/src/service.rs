//! Core `QueryEngine` executing `lookup`, `search`, `relations`, `read`, `status`, and
//! `diagnostics` over one pinned `IndexSnapshot` with request revalidation and freshness policy.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use okf_search_types::{
    CountPrecision, DiagnosticsRequest, DiagnosticsResult, DocumentKey, DocumentKind, EntityId,
    ExcerptRole, FreshnessMode, LineSpan, LookupBy, LookupRequest, LookupResult, QueryLimits,
    ReadRequest, ReadResult, ReadTarget, ReferenceOccurrence, RelationEdge, RelationsRequest,
    RelationsResult, ResultContext, SearchIntent, SearchItem, SearchRequest, SearchResult,
    ShardRole, StalenessReport, StatusRequest, StatusResult, Timestamp, TraversalDirection,
    Truncation, TruncationKind, VersionVector, limits,
};

use crate::error::CoreError;
use crate::evidence::{EvidenceContext, identity_map_key, merge_changed_paths};
use crate::filters::CompiledFilters;
use crate::id_gen::{content_hash_bytes, edge_id};
use crate::metadata_index::MetadataIndex;
use crate::payload::{
    fit_diagnostics_result, fit_lookup_result, fit_read_result, fit_relations_result,
};
use crate::planner::{execute_search, make_document_search_item, make_section_search_item};
use crate::ports::{
    Clock, IndexManifestHeader, IndexSnapshot, IndexStore, SourceProvider, SourceRead, WorkBudget,
    WorkLimits,
};

/// Execution parameters shared across `QueryEngine` operations.
#[derive(Clone)]
pub struct QueryContext<'a> {
    /// Driven clock providing default `as_of` when omitted on a request.
    pub clock: &'a dyn Clock,
    /// Driven source provider for freshness checks and external excerpt reads.
    pub source: &'a dyn SourceProvider,
    /// Default freshness verification mode.
    pub default_freshness: FreshnessMode,
    /// Optional request-level override for `as_of`.
    pub as_of_override: Option<Timestamp>,
    /// Base work limits applied before per-request `QueryLimits` overrides.
    pub work_limits: WorkLimits,
}

/// Pure-Rust query execution engine over `IndexStore` and `IndexSnapshot`.
pub struct QueryEngine;

impl QueryEngine {
    /// Executes exact or prefix navigation (`lookup`) with zero conceptual fallback.
    pub fn lookup(
        store: &dyn IndexStore,
        request: &LookupRequest,
        qctx: &QueryContext<'_>,
    ) -> Result<LookupResult, CoreError> {
        validate_query_field(&request.value, "lookup.value")?;
        let limit = validate_range_u32(
            request
                .limit
                .unwrap_or(limits::LOOKUP_RESULTS_LIMIT_DEFAULT),
            1,
            limits::LOOKUP_RESULTS_LIMIT_MAX,
            "lookup.limit",
        )?;
        let snapshot = store.snapshot()?;
        let as_of = resolve_as_of(request.as_of.as_ref(), qctx);
        let filters = CompiledFilters::compile(request.filters.as_ref())?;
        let mut budget = WorkBudget::new(qctx.work_limits);
        let context = build_result_context(
            snapshot.as_ref(),
            qctx.source,
            qctx.default_freshness,
            &as_of,
            &mut budget,
            false,
        )?;
        let meta = snapshot.metadata_index();
        let state = snapshot.state();

        let matched_items = match request.by {
            LookupBy::EntityId => {
                lookup_by_entity_id(&request.value, state, meta, &filters, &as_of)?
            }
            LookupBy::ConceptKey => collect_doc_items(
                meta.docs_by_concept_key(&request.value),
                state,
                &filters,
                &as_of,
            ),
            LookupBy::Path => {
                collect_doc_items(meta.docs_by_path(&request.value), state, &filters, &as_of)
            }
            LookupBy::Title => {
                collect_doc_items(meta.docs_by_title(&request.value), state, &filters, &as_of)
            }
            LookupBy::Resource => collect_doc_items(
                meta.docs_by_resource(&request.value),
                state,
                &filters,
                &as_of,
            ),
            LookupBy::TitlePrefix => {
                let keys = meta.docs_by_prefix(&request.value, &mut budget);
                collect_doc_items(&keys, state, &filters, &as_of)
            }
        };

        let ambiguous =
            matches!(request.by, LookupBy::Title | LookupBy::Resource) && matched_items.len() > 1;
        let total = u64::try_from(matched_items.len()).unwrap_or(u64::MAX);
        let limit_usize = usize::try_from(limit).unwrap_or(usize::MAX);
        let mut items = matched_items;
        let mut truncations = budget.truncations();
        append_unloaded_shard_truncation(&context, &[ShardRole::Meta], &mut truncations);

        if items.len() > limit_usize {
            let omitted = u64::try_from(items.len().saturating_sub(limit_usize)).unwrap_or(1);
            items.truncate(limit_usize);
            truncations.push(Truncation::new(
                TruncationKind::Results,
                u64::from(limit),
                Some(omitted),
                "lookup results capped at limit",
            ));
        }

        let meta_unloaded = context
            .shard_state
            .as_ref()
            .is_some_and(|ss| ss.unloaded_roles.contains(&ShardRole::Meta));
        let total_matches = if budget.is_truncated() || meta_unloaded {
            if total == 0 {
                CountPrecision::Unknown
            } else {
                CountPrecision::AtLeast { value: total }
            }
        } else {
            CountPrecision::Exact { value: total }
        };
        let mut result = LookupResult {
            context,
            ambiguous,
            items,
            total_matches,
            truncations,
        };
        fit_lookup_result(&mut result, limits::RESPONSE_BYTES_MAX)?;
        Ok(result)
    }

    /// Executes ranked, positional, or literal search (`search`).
    pub fn search(
        store: &dyn IndexStore,
        request: &SearchRequest,
        qctx: &QueryContext<'_>,
    ) -> Result<SearchResult, CoreError> {
        validate_search_request(request)?;
        let snapshot = store.snapshot()?;
        let as_of = resolve_as_of(request.as_of.as_ref(), qctx);
        let filters = CompiledFilters::compile(request.filters.as_ref())?;
        let (work_limits, limit, max_bytes) = apply_query_limits(
            qctx.work_limits,
            request.limits.as_ref(),
            limits::SEARCH_RESULTS_LIMIT_DEFAULT,
        )?;
        let mut budget = WorkBudget::new(work_limits);
        let context = build_result_context(
            snapshot.as_ref(),
            qctx.source,
            qctx.default_freshness,
            &as_of,
            &mut budget,
            false,
        )?;

        let intent = request.intent.unwrap_or(SearchIntent::Auto);
        let needs_source = matches!(
            intent,
            SearchIntent::Phrase | SearchIntent::Near | SearchIntent::Literal
        );
        if needs_source {
            ensure_sharded_source_available(&context, snapshot.state(), qctx.source)?;
        }

        let required_roles = if needs_source {
            &[ShardRole::Meta, ShardRole::Regions, ShardRole::Source][..]
        } else {
            &[ShardRole::Meta, ShardRole::Regions][..]
        };
        let mut extra_truncations = Vec::new();
        append_unloaded_shard_truncation(&context, required_roles, &mut extra_truncations);

        let meta = snapshot.metadata_index();
        let body = snapshot.body_index();
        let evidence = EvidenceContext::new(snapshot.as_ref(), qctx.source);
        execute_search(
            request,
            snapshot.as_ref(),
            meta,
            body,
            &filters,
            &as_of,
            context,
            evidence,
            &mut budget,
            limit,
            max_bytes,
            extra_truncations,
        )
    }

    /// Executes bounded authored graph traversal (`relations`) from an exact `EntityId`.
    pub fn relations(
        store: &dyn IndexStore,
        request: &RelationsRequest,
        qctx: &QueryContext<'_>,
    ) -> Result<RelationsResult, CoreError> {
        let depth = validate_range_u32(
            request.depth.unwrap_or(limits::TRAVERSAL_DEPTH_DEFAULT),
            1,
            limits::TRAVERSAL_DEPTH_MAX,
            "relations.depth",
        )?;
        let snapshot = store.snapshot()?;
        let as_of = resolve_as_of(request.as_of.as_ref(), qctx);
        let filters = CompiledFilters::compile(request.filters.as_ref())?;
        let (work_limits, _, max_bytes) = apply_query_limits(
            qctx.work_limits,
            request.limits.as_ref(),
            limits::SEARCH_RESULTS_LIMIT_DEFAULT,
        )?;
        let mut budget = WorkBudget::new(work_limits);
        let context = build_result_context(
            snapshot.as_ref(),
            qctx.source,
            qctx.default_freshness,
            &as_of,
            &mut budget,
            false,
        )?;
        let meta = snapshot.metadata_index();
        if meta.doc_by_entity_id(&request.seed_id).is_none() {
            return Err(CoreError::NotFound {
                message: format!("seed entity '{}' not found", request.seed_id),
            });
        }

        let direction = request.direction.unwrap_or(TraversalDirection::Both);
        let (nodes, edges, occurrences) = traverse_graph(
            snapshot.state(),
            meta,
            request,
            direction,
            depth,
            &filters,
            &as_of,
            &mut budget,
        );
        let mut truncations = budget.truncations();
        append_unloaded_shard_truncation(&context, &[ShardRole::Meta], &mut truncations);

        let mut result = RelationsResult {
            context,
            seed_id: request.seed_id.clone(),
            nodes,
            edges,
            occurrences,
            truncations,
        };
        fit_relations_result(&mut result, max_bytes)?;
        Ok(result)
    }

    /// Reads hash-verified original source slices for an exact entity or file coordinate range.
    pub fn read(
        store: &dyn IndexStore,
        request: &ReadRequest,
        qctx: &QueryContext<'_>,
    ) -> Result<ReadResult, CoreError> {
        let context_lines = validate_range_u32(
            request.context_lines.unwrap_or(0),
            0,
            limits::READ_CONTEXT_LINES_MAX,
            "read.context_lines",
        )?;
        let max_bytes = validate_range_u64(
            request.max_bytes.unwrap_or(limits::RESPONSE_BYTES_MAX),
            limits::RESPONSE_BYTES_MIN,
            limits::RESPONSE_BYTES_MAX,
            "read.max_bytes",
        )?;
        let snapshot = store.snapshot()?;
        let as_of = resolve_as_of(request.as_of.as_ref(), qctx);
        let mut budget = WorkBudget::new(qctx.work_limits);
        let mut context = build_result_context(
            snapshot.as_ref(),
            qctx.source,
            qctx.default_freshness,
            &as_of,
            &mut budget,
            false,
        )?;
        // Per-document source availability is checked below so lazy single-bucket source shards work.

        let meta = snapshot.metadata_index();
        let state = snapshot.state();
        let (doc_key, resolved_entity_id, line_span, ancestry) =
            resolve_read_target(&request.target, state, meta)?;
        let doc = state
            .documents
            .get(&doc_key)
            .ok_or_else(|| CoreError::NotFound {
                message: format!(
                    "document '{}:{}' not found",
                    doc_key.bundle_key, doc_key.relative_path
                ),
            })?;
        if doc.record.kind == DocumentKind::Artifact {
            return Err(CoreError::SourceUnavailable {
                message: format!(
                    "artifact '{}' is a non-Markdown file and has no indexed text slice",
                    doc_key.relative_path
                ),
            });
        }

        let mut evidence = EvidenceContext::new(snapshot.as_ref(), qctx.source);
        let mut excerpts = Vec::new();
        if let Some(ex) = evidence.build_excerpt(
            &doc_key,
            doc,
            ExcerptRole::ReadSlice,
            line_span,
            context_lines,
            ancestry,
            None,
            None,
            &mut budget,
        )? {
            excerpts.push(ex);
        }

        let (identities, sources_table, extra_changed) = evidence.into_tables();
        let id_key = identity_map_key(&doc_key);
        let was_unavailable = identities
            .get(&id_key)
            .is_some_and(|i| i.verification == okf_search_types::SourceVerification::Unavailable);
        if excerpts.is_empty() && was_unavailable {
            return Err(CoreError::SourceUnavailable {
                message: format!(
                    "source text unavailable for '{}:{}'",
                    doc_key.bundle_key, doc_key.relative_path
                ),
            });
        }

        context.source_identities = identities;
        context.sources_table = sources_table;
        merge_changed_paths(&mut context.staleness, &extra_changed);

        let mut result = ReadResult {
            context,
            entity_id: resolved_entity_id,
            excerpts,
            truncations: budget.truncations(),
        };
        fit_read_result(&mut result, max_bytes)?;
        Ok(result)
    }

    /// Returns index generation identity, versions, counts, coverage, and freshness (`status`).
    pub fn status(
        store: &dyn IndexStore,
        request: &StatusRequest,
        qctx: &QueryContext<'_>,
    ) -> Result<StatusResult, CoreError> {
        let as_of = resolve_as_of(request.as_of.as_ref(), qctx);
        let freshness = request.freshness.unwrap_or(qctx.default_freshness);
        let Some((generation, shard_state)) = store.summary()? else {
            return Ok(StatusResult {
                indexed: false,
                generation: None,
                context: ResultContext {
                    schema_version: limits::WIRE_SCHEMA_VERSION,
                    generation_id: None,
                    as_of,
                    freshness,
                    versions: VersionVector::current(),
                    bundles: Vec::new(),
                    coverage: okf_search_types::Coverage::default(),
                    staleness: StalenessReport::default(),
                    source_identities: BTreeMap::new(),
                    sources_table: BTreeMap::new(),
                    shard_state: None,
                },
            });
        };
        let mut budget = WorkBudget::new(qctx.work_limits);
        let staleness = if freshness == FreshnessMode::Unchecked {
            StalenessReport::default()
        } else if let Some(header) = store.manifest_header()? {
            inspect_freshness_from_header(&header, qctx.source, freshness, &mut budget, true)?
        } else {
            let snapshot = store.snapshot()?;
            inspect_freshness(snapshot.as_ref(), qctx.source, freshness, &mut budget, true)?
        };
        let context = ResultContext {
            schema_version: limits::WIRE_SCHEMA_VERSION,
            generation_id: Some(generation.generation_id.clone()),
            as_of,
            freshness,
            versions: generation.versions.clone(),
            bundles: generation.bundles.clone(),
            coverage: generation.coverage.clone(),
            staleness,
            source_identities: BTreeMap::new(),
            sources_table: BTreeMap::new(),
            shard_state,
        };
        Ok(StatusResult {
            indexed: true,
            generation: Some(generation),
            context,
        })
    }

    /// Returns bounded conformance, metadata, and link/citation findings (`diagnostics`).
    pub fn diagnostics(
        store: &dyn IndexStore,
        request: &DiagnosticsRequest,
        qctx: &QueryContext<'_>,
    ) -> Result<DiagnosticsResult, CoreError> {
        let limit = validate_range_u32(
            request
                .limit
                .unwrap_or(limits::DIAGNOSTICS_RESULTS_LIMIT_DEFAULT),
            1,
            limits::DIAGNOSTICS_RESULTS_LIMIT_MAX,
            "diagnostics.limit",
        )?;
        let snapshot = store.snapshot()?;
        let as_of = resolve_as_of(None, qctx);
        let mut budget = WorkBudget::new(qctx.work_limits);
        let context = build_result_context(
            snapshot.as_ref(),
            qctx.source,
            qctx.default_freshness,
            &as_of,
            &mut budget,
            false,
        )?;

        let mut matched = Vec::new();
        for doc in snapshot.state().documents.values() {
            if !request.bundle_keys.is_empty()
                && !request.bundle_keys.contains(&doc.record.bundle_key)
            {
                continue;
            }
            for diag in &doc.record.diagnostics {
                if !request.severities.is_empty() && !request.severities.contains(&diag.severity) {
                    continue;
                }
                if !request.codes.is_empty() && !request.codes.contains(&diag.code) {
                    continue;
                }
                matched.push(diag.clone());
            }
        }

        let total = u64::try_from(matched.len()).unwrap_or(u64::MAX);
        let limit_usize = usize::try_from(limit).unwrap_or(usize::MAX);
        let mut truncations = budget.truncations();
        append_unloaded_shard_truncation(&context, &[ShardRole::Meta], &mut truncations);
        if matched.len() > limit_usize {
            let omitted = u64::try_from(matched.len().saturating_sub(limit_usize)).unwrap_or(1);
            matched.truncate(limit_usize);
            truncations.push(Truncation::new(
                TruncationKind::Diagnostics,
                u64::from(limit),
                Some(omitted),
                "diagnostics capped at requested limit",
            ));
        }

        let meta_unloaded = context
            .shard_state
            .as_ref()
            .is_some_and(|ss| ss.unloaded_roles.contains(&ShardRole::Meta));
        let total_diagnostics = if meta_unloaded || budget.is_truncated() {
            if total == 0 {
                CountPrecision::Unknown
            } else {
                CountPrecision::AtLeast { value: total }
            }
        } else {
            CountPrecision::Exact { value: total }
        };
        let mut result = DiagnosticsResult {
            context,
            diagnostics: matched,
            total_diagnostics,
            truncations,
        };
        fit_diagnostics_result(&mut result, limits::RESPONSE_BYTES_MAX)?;
        Ok(result)
    }
}

fn validate_search_request(request: &SearchRequest) -> Result<(), CoreError> {
    validate_query_field(&request.query, "search.query")?;
    if let Some(ref opts) = request.options {
        if let Some(gap) = opts.phrase_gap {
            validate_range_u32(gap, 0, limits::PHRASE_GAP_MAX, "options.phrase_gap")?;
        }
        if let Some(win) = opts.near_window {
            validate_range_u32(win, 1, limits::NEAR_WINDOW_MAX, "options.near_window")?;
        }
        if let Some(ctx_lines) = opts.context_lines {
            validate_range_u32(
                ctx_lines,
                0,
                limits::SEARCH_CONTEXT_LINES_MAX,
                "options.context_lines",
            )?;
        }
        if let Some(okf_search_types::TermMatch::AtLeast(n)) = opts.term_match {
            let max_terms = u32::try_from(limits::QUERY_TERMS_MAX).unwrap_or(128);
            validate_range_u32(n, 1, max_terms, "options.term_match.at_least")?;
        }
    }
    Ok(())
}

fn validate_query_field(value: &str, name: &str) -> Result<(), CoreError> {
    if value.trim().is_empty() {
        return Err(CoreError::invalid_request(format!(
            "{name} must not be empty or whitespace-only"
        )));
    }
    if value.len() > limits::QUERY_FIELD_BYTES_MAX {
        return Err(CoreError::invalid_request(format!(
            "{name} byte length {} exceeds QUERY_FIELD_BYTES_MAX ({})",
            value.len(),
            limits::QUERY_FIELD_BYTES_MAX
        )));
    }
    assert!(value.len() <= limits::QUERY_FIELD_BYTES_MAX);
    Ok(())
}

fn validate_range_u32(val: u32, min: u32, max: u32, name: &str) -> Result<u32, CoreError> {
    assert!(min <= max);
    if val < min || val > max {
        return Err(CoreError::invalid_request(format!(
            "{name} value {val} outside allowed range {min}..={max}"
        )));
    }
    Ok(val)
}

fn validate_range_u64(val: u64, min: u64, max: u64, name: &str) -> Result<u64, CoreError> {
    assert!(min <= max);
    if val < min || val > max {
        return Err(CoreError::invalid_request(format!(
            "{name} value {val} outside allowed range {min}..={max}"
        )));
    }
    Ok(val)
}

fn apply_query_limits(
    mut base: WorkLimits,
    req_limits: Option<&QueryLimits>,
    default_limit: u32,
) -> Result<(WorkLimits, u32, u64), CoreError> {
    let mut limit = default_limit;
    let mut max_bytes = limits::RESPONSE_BYTES_MAX;
    if let Some(l) = req_limits {
        if let Some(v) = l.limit {
            limit = validate_range_u32(v, 1, limits::SEARCH_RESULTS_LIMIT_MAX, "limits.limit")?;
        }
        if let Some(v) = l.max_bytes {
            max_bytes = validate_range_u64(
                v,
                limits::RESPONSE_BYTES_MIN,
                limits::RESPONSE_BYTES_MAX,
                "limits.max_bytes",
            )?;
        }
        if let Some(v) = l.max_nodes {
            base.nodes_max =
                validate_range_u32(v, 1, limits::GRAPH_WORK_NODES_HARD_MAX, "limits.max_nodes")?;
        }
        if let Some(v) = l.max_edges {
            base.edges_max =
                validate_range_u32(v, 1, limits::GRAPH_WORK_EDGES_HARD_MAX, "limits.max_edges")?;
        }
        if let Some(v) = l.max_returned_edges {
            base.returned_edges_max = validate_range_u32(
                v,
                0,
                limits::RETURNED_EDGES_HARD_MAX,
                "limits.max_returned_edges",
            )?;
        }
        if let Some(v) = l.max_postings {
            base.postings_max = validate_range_u32(
                v,
                1,
                limits::LEXICAL_POSTINGS_HARD_MAX,
                "limits.max_postings",
            )?;
        }
        if let Some(v) = l.max_source_files {
            base.source_files_max = validate_range_u32(
                v,
                0,
                limits::SOURCE_FILES_READ_HARD_MAX,
                "limits.max_source_files",
            )?;
        }
        if let Some(v) = l.max_source_bytes {
            base.source_bytes_max = validate_range_u64(
                v,
                0,
                limits::SOURCE_BYTES_READ_HARD_MAX,
                "limits.max_source_bytes",
            )?;
        }
    }
    Ok((base, limit, max_bytes))
}

fn resolve_as_of(req_as_of: Option<&Timestamp>, qctx: &QueryContext<'_>) -> Timestamp {
    if let Some(ts) = req_as_of {
        return ts.clone();
    }
    if let Some(ref ts) = qctx.as_of_override {
        return ts.clone();
    }
    qctx.clock.now_utc()
}

fn build_result_context(
    snapshot: &dyn IndexSnapshot,
    source: &dyn SourceProvider,
    freshness: FreshnessMode,
    as_of: &Timestamp,
    budget: &mut WorkBudget,
    check_membership: bool,
) -> Result<ResultContext, CoreError> {
    let generation = snapshot.generation();
    let staleness = inspect_freshness(snapshot, source, freshness, budget, check_membership)?;
    Ok(ResultContext {
        schema_version: limits::WIRE_SCHEMA_VERSION,
        generation_id: Some(generation.generation_id.clone()),
        as_of: as_of.clone(),
        freshness,
        versions: generation.versions.clone(),
        bundles: generation.bundles.clone(),
        coverage: generation.coverage.clone(),
        staleness,
        source_identities: BTreeMap::new(),
        sources_table: BTreeMap::new(),
        shard_state: snapshot.shard_state().cloned(),
    })
}

fn inspect_freshness_from_header(
    header: &IndexManifestHeader,
    source: &dyn SourceProvider,
    mode: FreshnessMode,
    budget: &mut WorkBudget,
    check_membership: bool,
) -> Result<StalenessReport, CoreError> {
    if mode == FreshnessMode::Unchecked {
        return Ok(StalenessReport::default());
    }
    let mut changed = BTreeSet::new();
    if check_membership {
        for bundle in &header.bundles {
            if let Ok(enumerated) =
                source.enumerate_bundle(&bundle.bundle_key, &bundle.policy, budget)
            {
                for file in enumerated.files {
                    let key = DocumentKey::new(bundle.bundle_key.clone(), file.relative_path);
                    if !header.files.contains_key(&key) {
                        changed.insert(identity_map_key(&key));
                    }
                }
            }
        }
    }
    for (key, entry) in &header.files {
        let Some(stat) = source.stat_file(&key.bundle_key, &key.relative_path)? else {
            if source.has_bundle(&key.bundle_key) || entry.modified_at.is_some() {
                changed.insert(identity_map_key(key));
            }
            continue;
        };
        if stat.byte_len != entry.byte_len || stat.modified_at != entry.modified_at {
            changed.insert(identity_map_key(key));
            continue;
        }
        if mode == FreshnessMode::Content && entry.kind != DocumentKind::Artifact {
            let read = source.read_bytes_bounded(
                &key.bundle_key,
                &key.relative_path,
                limits::DOCUMENT_BYTES_HARD_MAX,
                budget,
            )?;
            match read {
                SourceRead::BudgetExceeded => break,
                SourceRead::Bytes { bytes, .. } => {
                    if content_hash_bytes(&bytes) != entry.source_hash {
                        changed.insert(identity_map_key(key));
                    }
                }
                SourceRead::NotFound | SourceRead::Oversized { .. } => {
                    changed.insert(identity_map_key(key));
                }
            }
        }
    }
    let mut report = StalenessReport::default();
    merge_changed_paths(&mut report, &changed);
    Ok(report)
}

fn inspect_freshness(
    snapshot: &dyn IndexSnapshot,
    source: &dyn SourceProvider,
    mode: FreshnessMode,
    budget: &mut WorkBudget,
    check_membership: bool,
) -> Result<StalenessReport, CoreError> {
    if mode == FreshnessMode::Unchecked {
        return Ok(StalenessReport::default());
    }
    let state = snapshot.state();
    let mut changed = BTreeSet::new();

    if check_membership {
        for bundle in &state.generation.bundles {
            if let Ok(enumerated) =
                source.enumerate_bundle(&bundle.bundle_key, &bundle.policy, budget)
            {
                for file in enumerated.files {
                    let key = DocumentKey::new(bundle.bundle_key.clone(), file.relative_path);
                    if !state.documents.contains_key(&key) {
                        changed.insert(identity_map_key(&key));
                    }
                }
            }
        }
    }

    for (key, doc) in &state.documents {
        let Some(stat) = source.stat_file(&key.bundle_key, &key.relative_path)? else {
            // If this bundle has a live filesystem root (or recorded mtime), absence means deletion.
            if source.has_bundle(&key.bundle_key) || doc.modified_at.is_some() {
                changed.insert(identity_map_key(key));
            }
            continue;
        };
        let meta_changed =
            stat.byte_len != doc.record.byte_len || stat.modified_at != doc.modified_at;
        if meta_changed {
            changed.insert(identity_map_key(key));
            continue;
        }
        if mode == FreshnessMode::Content && doc.record.kind != DocumentKind::Artifact {
            let read = source.read_bytes_bounded(
                &key.bundle_key,
                &key.relative_path,
                limits::DOCUMENT_BYTES_HARD_MAX,
                budget,
            )?;
            match read {
                SourceRead::BudgetExceeded => break,
                SourceRead::Bytes { bytes, .. } => {
                    if content_hash_bytes(&bytes) != doc.record.source_hash {
                        changed.insert(identity_map_key(key));
                    }
                }
                SourceRead::NotFound | SourceRead::Oversized { .. } => {
                    changed.insert(identity_map_key(key));
                }
            }
        }
    }

    let mut report = StalenessReport::default();
    merge_changed_paths(&mut report, &changed);
    Ok(report)
}

fn ensure_sharded_source_available(
    context: &ResultContext,
    state: &crate::ports::GenerationState,
    source: &dyn SourceProvider,
) -> Result<(), CoreError> {
    if let Some(ref ss) = context.shard_state
        && ss.unloaded_roles.contains(&ShardRole::Source)
    {
        return Err(CoreError::SourceUnavailable {
            message: "required source shards are not loaded in sharded snapshot".to_owned(),
        });
    }
    let missing_source = state.documents.iter().any(|(key, doc)| {
        doc.record.kind != DocumentKind::Artifact
            && doc.source_text.is_none()
            && !source.has_bundle(&key.bundle_key)
    });
    if missing_source {
        return Err(CoreError::SourceUnavailable {
            message:
                "positional/literal query requires source text that is absent from this snapshot"
                    .to_owned(),
        });
    }
    Ok(())
}

fn append_unloaded_shard_truncation(
    context: &ResultContext,
    required_roles: &[ShardRole],
    truncations: &mut Vec<Truncation>,
) {
    let Some(ref ss) = context.shard_state else {
        return;
    };
    let unloaded: Vec<&str> = required_roles
        .iter()
        .filter(|r| ss.unloaded_roles.contains(r))
        .map(|r| r.as_str())
        .collect();
    if !unloaded.is_empty() {
        let missing = u64::try_from(ss.missing_shard_ids.len())
            .unwrap_or(1)
            .max(1);
        truncations.push(Truncation::new(
            TruncationKind::UnloadedShards,
            u64::from(ss.total_shards),
            Some(missing),
            format!("unloaded shard roles: {}", unloaded.join(", ")),
        ));
    }
}

fn lookup_by_entity_id(
    raw: &str,
    state: &crate::ports::GenerationState,
    meta: &MetadataIndex,
    filters: &CompiledFilters,
    as_of: &Timestamp,
) -> Result<Vec<SearchItem>, CoreError> {
    let eid = EntityId::parse(raw).map_err(|err| CoreError::invalid_request(err.to_string()))?;
    let Some(doc_key) = meta.doc_by_entity_id(&eid) else {
        return Ok(Vec::new());
    };
    let Some(doc) = state.documents.get(doc_key) else {
        return Ok(Vec::new());
    };
    if let Some(sec) = doc.sections.iter().find(|s| s.id.as_str() == eid.as_str()) {
        return Ok(filters
            .matches_section(doc, sec, as_of)
            .then(|| make_section_search_item(doc, sec, as_of, false))
            .into_iter()
            .collect());
    }
    Ok(filters
        .matches_document(doc, as_of)
        .then(|| make_document_search_item(doc, as_of, false))
        .into_iter()
        .collect())
}

fn collect_doc_items(
    keys: &[DocumentKey],
    state: &crate::ports::GenerationState,
    filters: &CompiledFilters,
    as_of: &Timestamp,
) -> Vec<SearchItem> {
    let mut seen = BTreeSet::new();
    let mut items = Vec::new();
    for dk in keys {
        if !seen.insert(dk) {
            continue;
        }
        if let Some(doc) = state.documents.get(dk)
            && filters.matches_document(doc, as_of)
        {
            items.push(make_document_search_item(doc, as_of, false));
        }
    }
    items.sort_by(|a, b| {
        a.bundle_key
            .cmp(&b.bundle_key)
            .then_with(|| a.relative_path.cmp(&b.relative_path))
            .then_with(|| a.entity_id.cmp(&b.entity_id))
    });
    items
}

type AdjacencyMap<'a> = BTreeMap<&'a str, Vec<&'a RelationEdge>>;

fn build_adjacency_maps(
    state: &crate::ports::GenerationState,
) -> (AdjacencyMap<'_>, AdjacencyMap<'_>) {
    let mut out_adj: AdjacencyMap<'_> = BTreeMap::new();
    let mut in_adj: AdjacencyMap<'_> = BTreeMap::new();
    for doc in state.documents.values() {
        for edge in &doc.edges {
            out_adj.entry(edge.from_id.as_str()).or_default().push(edge);
            if let Some(ref to_id) = edge.to_id {
                in_adj.entry(to_id.as_str()).or_default().push(edge);
            }
        }
    }
    (out_adj, in_adj)
}

fn edge_matches_request_filters(edge: &RelationEdge, request: &RelationsRequest) -> bool {
    if !request.kinds.is_empty() && !request.kinds.contains(&edge.kind) {
        return false;
    }
    if !request.field_roles.is_empty()
        && edge
            .field_role
            .is_none_or(|r| !request.field_roles.contains(&r))
    {
        return false;
    }
    request.target_states.is_empty() || request.target_states.contains(&edge.target_state)
}

#[allow(clippy::too_many_arguments)] // Bounded BFS traversal respecting node, examined-edge, returned-edge, and occurrence caps.
fn traverse_graph(
    state: &crate::ports::GenerationState,
    meta: &MetadataIndex,
    request: &RelationsRequest,
    direction: TraversalDirection,
    max_depth: u32,
    filters: &CompiledFilters,
    as_of: &Timestamp,
    budget: &mut WorkBudget,
) -> (Vec<SearchItem>, Vec<RelationEdge>, Vec<ReferenceOccurrence>) {
    let (out_adj, in_adj) = build_adjacency_maps(state);
    let mut visited: BTreeSet<EntityId> = BTreeSet::new();
    let mut frontier: VecDeque<(EntityId, u32)> = VecDeque::new();
    visited.insert(request.seed_id.clone());
    frontier.push_back((request.seed_id.clone(), 0));

    let mut returned_edges: Vec<RelationEdge> = Vec::new();
    let mut seen_edge_ids: BTreeSet<String> = BTreeSet::new();

    while let Some((current_id, hop)) = frontier.pop_front() {
        if hop >= max_depth {
            continue;
        }
        let mut incident: Vec<(&RelationEdge, bool)> = Vec::new();
        if matches!(
            direction,
            TraversalDirection::Out | TraversalDirection::Both
        ) && let Some(edges) = out_adj.get(current_id.as_str())
        {
            incident.extend(edges.iter().map(|&e| (e, true)));
        }
        if matches!(direction, TraversalDirection::In | TraversalDirection::Both)
            && let Some(edges) = in_adj.get(current_id.as_str())
        {
            incident.extend(edges.iter().map(|&e| (e, false)));
        }

        for (edge, touches_out) in incident {
            if budget.edges >= budget.limits.edges_max {
                budget.record_truncation(
                    TruncationKind::Edges,
                    u64::from(budget.limits.edges_max),
                    Some(1),
                    "graph examined edge budget reached",
                );
                break;
            }
            budget.edges = budget.edges.saturating_add(1);
            if !edge_matches_request_filters(edge, request) {
                continue;
            }
            let next_id = if touches_out {
                edge.to_id.clone()
            } else {
                Some(edge.from_id.clone())
            };
            if let Some(ref nid) = next_id
                && nid != &request.seed_id
                && !entity_matches_filters(nid, state, meta, filters, as_of)
            {
                continue;
            }
            if seen_edge_ids.insert(edge.id.as_str().to_owned()) {
                if u32::try_from(returned_edges.len()).unwrap_or(u32::MAX)
                    >= budget.limits.returned_edges_max
                {
                    budget.record_truncation(
                        TruncationKind::ReturnedEdges,
                        u64::from(budget.limits.returned_edges_max),
                        Some(1),
                        "returned edge cap reached",
                    );
                } else {
                    returned_edges.push(edge.clone());
                }
            }
            if let Some(nid) = next_id
                && !visited.contains(&nid)
            {
                if budget.nodes >= budget.limits.nodes_max {
                    budget.record_truncation(
                        TruncationKind::Nodes,
                        u64::from(budget.limits.nodes_max),
                        Some(1),
                        "visited graph node cap reached",
                    );
                    continue;
                }
                budget.nodes = budget.nodes.saturating_add(1);
                visited.insert(nid.clone());
                frontier.push_back((nid, hop.saturating_add(1)));
            }
        }
    }

    let nodes = materialize_visited_nodes(&visited, state, meta, filters, as_of);
    let occurrences = collect_edge_occurrences(state, meta, &returned_edges, budget);
    (nodes, returned_edges, occurrences)
}

fn entity_matches_filters(
    eid: &EntityId,
    state: &crate::ports::GenerationState,
    meta: &MetadataIndex,
    filters: &CompiledFilters,
    as_of: &Timestamp,
) -> bool {
    let Some(doc_key) = meta.doc_by_entity_id(eid) else {
        // Non-document entities such as `src_...` declarations have no independent node filters;
        // check their owning document's filter eligibility instead.
        return true;
    };
    let Some(doc) = state.documents.get(doc_key) else {
        return false;
    };
    if let Some(sec) = doc.sections.iter().find(|s| s.id.as_str() == eid.as_str()) {
        filters.matches_section(doc, sec, as_of)
    } else {
        filters.matches_document(doc, as_of)
    }
}

fn materialize_visited_nodes(
    visited: &BTreeSet<EntityId>,
    state: &crate::ports::GenerationState,
    meta: &MetadataIndex,
    filters: &CompiledFilters,
    as_of: &Timestamp,
) -> Vec<SearchItem> {
    let mut nodes = Vec::new();
    for eid in visited {
        if let Ok(mut items) = lookup_by_entity_id(eid.as_str(), state, meta, filters, as_of) {
            nodes.append(&mut items);
        }
    }
    nodes
}

fn collect_edge_occurrences(
    state: &crate::ports::GenerationState,
    meta: &MetadataIndex,
    returned_edges: &[RelationEdge],
    budget: &mut WorkBudget,
) -> Vec<ReferenceOccurrence> {
    let mut occurrences = Vec::new();
    let returned_edge_ids: BTreeSet<&str> = returned_edges.iter().map(|e| e.id.as_str()).collect();
    let mut owner_docs: BTreeSet<&DocumentKey> = BTreeSet::new();
    for edge in returned_edges {
        if let Some(dk) = meta.doc_by_entity_id(&edge.from_id) {
            owner_docs.insert(dk);
        }
    }

    for dk in owner_docs {
        let Some(doc) = state.documents.get(dk) else {
            continue;
        };
        for occ in &doc.occurrences {
            if budget.occurrences >= budget.limits.occurrences_max {
                budget.record_truncation(
                    TruncationKind::Occurrences,
                    u64::from(budget.limits.occurrences_max),
                    Some(1),
                    "occurrence scan cap reached",
                );
                return occurrences;
            }
            let rel_kind = crate::ports::relation_kind_for_occurrence(occ.kind);
            let target_key = occ.resolution.target_id.as_ref().map_or_else(
                || format!("{:?}:{}", occ.resolution.state, occ.raw_destination),
                |id| id.as_str().to_owned(),
            );
            let occ_edge_id = edge_id(&occ.owner_id, rel_kind, occ.field_role, &target_key);
            if returned_edge_ids.contains(occ_edge_id.as_str()) {
                budget.occurrences = budget.occurrences.saturating_add(1);
                occurrences.push(occ.clone());
            }
        }
    }
    occurrences
}

fn resolve_read_target(
    target: &ReadTarget,
    state: &crate::ports::GenerationState,
    meta: &MetadataIndex,
) -> Result<(DocumentKey, Option<EntityId>, LineSpan, Vec<String>), CoreError> {
    match target {
        ReadTarget::Coordinates {
            bundle_key,
            relative_path,
            lines,
        } => {
            let dk = DocumentKey::new(bundle_key.clone(), relative_path.clone());
            let doc = state
                .documents
                .get(&dk)
                .ok_or_else(|| CoreError::NotFound {
                    message: format!("document '{bundle_key}:{relative_path}' not found"),
                })?;
            let span = match lines {
                Some(ls) => *ls,
                None => LineSpan::new(1, doc.record.line_count.max(1))?,
            };
            let eid = doc
                .concept
                .as_ref()
                .map_or_else(|| doc.record.id.to_entity_id(), |c| c.id.to_entity_id());
            Ok((dk, Some(eid), span, Vec::new()))
        }
        ReadTarget::Entity { entity_id } => {
            let dk = meta
                .doc_by_entity_id(entity_id)
                .ok_or_else(|| CoreError::NotFound {
                    message: format!("entity '{entity_id}' not found"),
                })?
                .clone();
            let doc = state
                .documents
                .get(&dk)
                .ok_or_else(|| CoreError::NotFound {
                    message: format!("document for entity '{entity_id}' not found"),
                })?;
            if let Some(sec) = doc
                .sections
                .iter()
                .find(|s| s.id.as_str() == entity_id.as_str())
            {
                return Ok((
                    dk,
                    Some(entity_id.clone()),
                    sec.span.line_span(),
                    sec.heading_ancestry.clone(),
                ));
            }
            if let Some(src) = doc
                .sources
                .iter()
                .find(|s| s.id.as_str() == entity_id.as_str())
            {
                return Ok((
                    dk,
                    Some(entity_id.clone()),
                    src.span.line_span(),
                    Vec::new(),
                ));
            }
            if let Some(fnd) = doc
                .footnotes
                .iter()
                .find(|f| f.id.as_str() == entity_id.as_str())
            {
                return Ok((
                    dk,
                    Some(entity_id.clone()),
                    fnd.span.line_span(),
                    Vec::new(),
                ));
            }
            if let Some(occ) = doc
                .occurrences
                .iter()
                .find(|o| o.id.as_str() == entity_id.as_str())
            {
                return Ok((
                    dk,
                    Some(entity_id.clone()),
                    occ.span.line_span(),
                    Vec::new(),
                ));
            }
            Ok((
                dk,
                Some(entity_id.clone()),
                LineSpan::new(1, doc.record.line_count.max(1))?,
                Vec::new(),
            ))
        }
    }
}
