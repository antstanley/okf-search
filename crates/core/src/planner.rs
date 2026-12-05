//! Query planner, exact priority lane, metadata/body score fusion, explicit navigation credit,
//! optional relation enrichment, and `RetrievalPlan` explainability.

use std::collections::{BTreeMap, BTreeSet};

use okf_search_types::{
    AnalysisMode, CountPrecision, DetailLevel, DocumentKey, DocumentKind, EntityId, EntityKind,
    ExcerptRole, FieldNormalization, LineSpan, OccurrenceKind, RankingStrategy, RelationContext,
    RelationEdge, RelationKind, RetrievalPlan, RetrievalRoute, SearchGranularity, SearchIntent,
    SearchItem, SearchRequest, SearchResult, ShardRole, SourceRegion, TargetState, TermMatch,
    Timestamp, Truncation, TruncationKind, limits,
};

use crate::analyzer::{analyze_query_split, tokenize_identifiers, tokenize_split};
use crate::body_index::{BodyIndex, BodyRegionHit};
use crate::evidence::{EvidenceContext, merge_changed_paths};
use crate::filters::CompiledFilters;
use crate::metadata_index::{MetadataIndex, required_term_count};
use crate::payload::fit_search_result;
use crate::ports::{IndexSnapshot, IndexedDocument, WorkBudget};
use crate::positional::{
    PositionalWitness, find_literal_witnesses, find_near_witnesses, find_phrase_witnesses,
};

const EXACT_LANE_BOOST: f64 = 1_000.0;
const NAV_CREDIT_BONUS: f64 = 4.0;

#[derive(Debug, Clone)]
struct CandidateScore {
    doc_key: DocumentKey,
    score: f64,
    metadata_rank: Option<u32>,
    body_rank: Option<u32>,
    regions: Vec<SourceRegion>,
    omitted_regions: u32,
    witnesses: Vec<PositionalWitness>,
    nav_entries: Vec<(DocumentKey, LineSpan)>,
}

/// Executes a validated `SearchRequest` over `snapshot` with `metadata_index` and `body_index`.
#[allow(clippy::too_many_arguments)] // Coordinates planner state, indices, evidence assembly, and payload fitting.
pub fn execute_search(
    request: &SearchRequest,
    snapshot: &dyn IndexSnapshot,
    metadata_index: &MetadataIndex,
    body_index: &BodyIndex,
    filters: &CompiledFilters,
    as_of: &Timestamp,
    mut context: okf_search_types::ResultContext,
    mut evidence: EvidenceContext<'_>,
    budget: &mut WorkBudget,
    limit: u32,
    max_bytes: u64,
    extra_truncations: Vec<Truncation>,
) -> Result<SearchResult, crate::error::CoreError> {
    let intent = request.intent.unwrap_or(SearchIntent::Auto);
    let granularity = request.granularity.unwrap_or(SearchGranularity::Concept);
    let detail = request.detail.unwrap_or(DetailLevel::Evidence);
    let opts = request.options.clone().unwrap_or_default();
    let analysis = opts.analysis.unwrap_or(AnalysisMode::Split);
    let relation_ctx = opts.relation_context.unwrap_or(RelationContext::None);
    let context_lines = opts
        .context_lines
        .unwrap_or(limits::SEARCH_CONTEXT_LINES_DEFAULT);

    let analyzed_terms = analyze_terms_for_request(&request.query, intent, analysis)?;
    let mut routes = Vec::new();
    let mut nav_credit_applied = false;
    let state = snapshot.state();

    let candidates = dispatch_intent_candidates(
        request,
        intent,
        granularity,
        &opts,
        &analyzed_terms,
        state,
        metadata_index,
        body_index,
        filters,
        as_of,
        &mut evidence,
        budget,
        &mut routes,
        &mut nav_credit_applied,
    )?;

    let limit_usize = usize::try_from(limit).unwrap_or(usize::MAX);
    let (mut ranked, total_found) = build_ranked_items(
        &candidates,
        granularity,
        detail,
        context_lines,
        limit_usize,
        state,
        filters,
        as_of,
        &mut evidence,
        budget,
    )?;

    let mut truncations = budget.truncations();
    truncations.extend(extra_truncations);
    let delivered_u64 = u64::try_from(ranked.len()).unwrap_or(u64::MAX);
    if total_found > delivered_u64 {
        let omitted = total_found.saturating_sub(delivered_u64).max(1);
        truncations.push(Truncation::new(
            TruncationKind::Results,
            u64::from(limit),
            Some(omitted),
            "search results capped at requested limit",
        ));
    }

    let mut edges = Vec::new();
    if relation_ctx != RelationContext::None {
        enrich_with_relations(
            &mut ranked,
            &mut edges,
            relation_ctx,
            state,
            metadata_index,
            filters,
            as_of,
            budget,
        );
    }

    let total_matches = compute_search_count_precision(total_found, intent, budget, &context);
    let plan = opts.explain.unwrap_or(false).then(|| RetrievalPlan {
        query: request.query.clone(),
        effective_intent: intent,
        analyzed_terms,
        routes,
        navigation_credit_applied: nav_credit_applied,
    });

    // Attach collected source identities, shared sources_table, and mismatch paths.
    let (identities, sources_table, extra_changed) = evidence.into_tables();
    context.source_identities = identities;
    context.sources_table = sources_table;
    merge_changed_paths(&mut context.staleness, &extra_changed);

    let mut result = SearchResult {
        context,
        plan,
        items: ranked,
        edges,
        total_matches,
        truncations,
    };
    fit_search_result(&mut result, max_bytes)?;
    Ok(result)
}

#[allow(clippy::too_many_arguments)] // Dispatches search execution to the requested intent planner.
fn dispatch_intent_candidates(
    request: &SearchRequest,
    intent: SearchIntent,
    granularity: SearchGranularity,
    opts: &okf_search_types::SearchOptions,
    analyzed_terms: &[String],
    state: &crate::ports::GenerationState,
    metadata_index: &MetadataIndex,
    body_index: &BodyIndex,
    filters: &CompiledFilters,
    as_of: &Timestamp,
    evidence: &mut EvidenceContext<'_>,
    budget: &mut WorkBudget,
    routes: &mut Vec<RetrievalRoute>,
    nav_credit_applied: &mut bool,
) -> Result<Vec<CandidateScore>, crate::error::CoreError> {
    let analysis = opts.analysis.unwrap_or(AnalysisMode::Split);
    let ranking = opts.ranking.unwrap_or(RankingStrategy::Auto);
    let normalization = opts.normalization.unwrap_or(FieldNormalization::Combined);
    let term_match = opts.term_match.unwrap_or(TermMatch::Any);
    let nav_credit_enabled = opts.navigation_credit.unwrap_or(true);
    match intent {
        SearchIntent::Auto => Ok(plan_auto(
            &request.query,
            analyzed_terms,
            analysis,
            ranking,
            granularity,
            normalization,
            term_match,
            nav_credit_enabled,
            state,
            metadata_index,
            body_index,
            filters,
            as_of,
            budget,
            routes,
            nav_credit_applied,
        )),
        SearchIntent::Terms => Ok(plan_terms(
            analyzed_terms,
            analysis,
            ranking,
            granularity,
            normalization,
            term_match,
            nav_credit_enabled,
            state,
            metadata_index,
            body_index,
            filters,
            as_of,
            budget,
            routes,
            nav_credit_applied,
        )),
        SearchIntent::Phrase => {
            routes.push(RetrievalRoute::Phrase);
            plan_positional_phrase(
                analyzed_terms,
                opts.phrase_gap.unwrap_or(limits::PHRASE_GAP_DEFAULT),
                granularity,
                state,
                body_index,
                filters,
                as_of,
                evidence,
                budget,
            )
        }
        SearchIntent::Near => {
            routes.push(RetrievalRoute::Near);
            plan_positional_near(
                analyzed_terms,
                opts.near_window.unwrap_or(limits::NEAR_WINDOW_DEFAULT),
                granularity,
                state,
                body_index,
                filters,
                as_of,
                evidence,
                budget,
            )
        }
        SearchIntent::Literal => {
            routes.push(RetrievalRoute::Literal);
            plan_literal(
                &request.query,
                opts.ignore_case.unwrap_or(false),
                granularity,
                state,
                filters,
                as_of,
                evidence,
                budget,
            )
        }
    }
}

fn doc_eligible_for_granularity(
    doc: &IndexedDocument,
    granularity: SearchGranularity,
    filters: &CompiledFilters,
    as_of: &Timestamp,
) -> bool {
    match granularity {
        SearchGranularity::Concept => filters.matches_document(doc, as_of),
        SearchGranularity::Section => {
            if doc.sections.is_empty() {
                filters.matches_document(doc, as_of)
            } else {
                doc.sections
                    .iter()
                    .any(|s| filters.matches_section(doc, s, as_of))
            }
        }
    }
}

fn compute_search_count_precision(
    total_found: u64,
    intent: SearchIntent,
    budget: &WorkBudget,
    context: &okf_search_types::ResultContext,
) -> CountPrecision {
    let required_roles: &[ShardRole] = match intent {
        SearchIntent::Phrase | SearchIntent::Near | SearchIntent::Literal => {
            &[ShardRole::Meta, ShardRole::Regions, ShardRole::Source]
        }
        SearchIntent::Auto | SearchIntent::Terms => &[ShardRole::Meta, ShardRole::Regions],
    };
    let partial_shards = context
        .shard_state
        .as_ref()
        .is_some_and(|s| required_roles.iter().any(|r| s.unloaded_roles.contains(r)));
    if budget.is_truncated() || partial_shards {
        if total_found == 0 {
            CountPrecision::Unknown
        } else {
            CountPrecision::AtLeast { value: total_found }
        }
    } else {
        CountPrecision::Exact { value: total_found }
    }
}

fn analyze_terms_for_request(
    query: &str,
    intent: SearchIntent,
    analysis: AnalysisMode,
) -> Result<Vec<String>, crate::error::CoreError> {
    let terms = match intent {
        SearchIntent::Literal => vec![query.to_owned()],
        SearchIntent::Phrase | SearchIntent::Near => tokenize_identifiers(query)
            .into_iter()
            .map(|t| t.text)
            .collect(),
        SearchIntent::Auto | SearchIntent::Terms => match analysis {
            AnalysisMode::Split => analyze_query_split(query),
            AnalysisMode::Identifiers => tokenize_identifiers(query)
                .into_iter()
                .map(|t| t.text)
                .collect(),
        },
    };
    let distinct: BTreeSet<&str> = terms.iter().map(String::as_str).collect();
    if distinct.len() > limits::QUERY_TERMS_MAX {
        return Err(crate::error::CoreError::invalid_request(format!(
            "query contains {} distinct terms, exceeding QUERY_TERMS_MAX ({})",
            distinct.len(),
            limits::QUERY_TERMS_MAX
        )));
    }
    Ok(terms)
}

#[allow(clippy::too_many_arguments)] // Plans exact priority lane plus metadata/body fusion and navigation credit.
fn plan_auto(
    raw_query: &str,
    terms: &[String],
    analysis: AnalysisMode,
    ranking: RankingStrategy,
    granularity: SearchGranularity,
    normalization: FieldNormalization,
    term_match: TermMatch,
    nav_credit_enabled: bool,
    state: &crate::ports::GenerationState,
    metadata_index: &MetadataIndex,
    body_index: &BodyIndex,
    filters: &CompiledFilters,
    as_of: &Timestamp,
    budget: &mut WorkBudget,
    routes: &mut Vec<RetrievalRoute>,
    nav_credit_applied: &mut bool,
) -> Vec<CandidateScore> {
    let mut map: BTreeMap<DocumentKey, CandidateScore> = BTreeMap::new();
    let trimmed = raw_query.trim();

    // Exact priority lane: EntityId -> concept_key -> exact title (only when metadata lane active).
    if !matches!(ranking, RankingStrategy::Body) {
        if let Ok(eid) = EntityId::parse(trimmed)
            && let Some(dk) = metadata_index.doc_by_entity_id(&eid)
            && state
                .documents
                .get(dk)
                .is_some_and(|d| doc_eligible_for_granularity(d, granularity, filters, as_of))
        {
            routes.push(RetrievalRoute::ExactId);
            insert_exact_hit(&mut map, dk, EXACT_LANE_BOOST + 30.0);
        }
        for dk in metadata_index.docs_by_concept_key(trimmed) {
            if state
                .documents
                .get(dk)
                .is_some_and(|d| doc_eligible_for_granularity(d, granularity, filters, as_of))
            {
                if !routes.contains(&RetrievalRoute::ExactKey) {
                    routes.push(RetrievalRoute::ExactKey);
                }
                insert_exact_hit(&mut map, dk, EXACT_LANE_BOOST + 20.0);
            }
        }
        for dk in metadata_index.docs_by_title(trimmed) {
            if state
                .documents
                .get(dk)
                .is_some_and(|d| doc_eligible_for_granularity(d, granularity, filters, as_of))
            {
                if !routes.contains(&RetrievalRoute::ExactTitle) {
                    routes.push(RetrievalRoute::ExactTitle);
                }
                insert_exact_hit(&mut map, dk, EXACT_LANE_BOOST + 10.0);
            }
        }
    }

    let effective_ranking = match ranking {
        RankingStrategy::Auto => RankingStrategy::Fusion,
        explicit => explicit,
    };
    let fused = plan_terms(
        terms,
        analysis,
        effective_ranking,
        granularity,
        normalization,
        term_match,
        nav_credit_enabled,
        state,
        metadata_index,
        body_index,
        filters,
        as_of,
        budget,
        routes,
        nav_credit_applied,
    );
    for cand in fused {
        if let Some(existing) = map.get_mut(&cand.doc_key) {
            existing.score += cand.score;
            existing.metadata_rank = cand.metadata_rank;
            existing.body_rank = cand.body_rank;
            existing.regions = cand.regions;
            existing.omitted_regions = cand.omitted_regions;
            existing.nav_entries.extend(cand.nav_entries);
        } else {
            map.insert(cand.doc_key.clone(), cand);
        }
    }
    sort_candidates(map.into_values().collect())
}

#[allow(clippy::too_many_arguments)] // Runs metadata and/or body channels and optional navigation credit.
fn plan_terms(
    terms: &[String],
    analysis: AnalysisMode,
    ranking: RankingStrategy,
    granularity: SearchGranularity,
    normalization: FieldNormalization,
    term_match: TermMatch,
    nav_credit_enabled: bool,
    state: &crate::ports::GenerationState,
    metadata_index: &MetadataIndex,
    body_index: &BodyIndex,
    filters: &CompiledFilters,
    as_of: &Timestamp,
    budget: &mut WorkBudget,
    routes: &mut Vec<RetrievalRoute>,
    nav_credit_applied: &mut bool,
) -> Vec<CandidateScore> {
    let mut map: BTreeMap<DocumentKey, CandidateScore> = BTreeMap::new();
    let run_meta = !matches!(ranking, RankingStrategy::Body);
    let run_body = !matches!(ranking, RankingStrategy::Metadata);

    if run_meta {
        routes.push(RetrievalRoute::Metadata);
        let meta_hits =
            metadata_index.score_terms(terms, analysis, normalization, term_match, budget);
        let mut rank: u32 = 1;
        for hit in meta_hits {
            if !state
                .documents
                .get(&hit.doc_key)
                .is_some_and(|d| doc_eligible_for_granularity(d, granularity, filters, as_of))
            {
                continue;
            }
            let entry = map
                .entry(hit.doc_key.clone())
                .or_insert_with(|| empty_candidate(hit.doc_key.clone()));
            entry.score += hit.score;
            entry.metadata_rank = Some(rank);
            rank = rank.saturating_add(1);
        }
    }

    if run_body {
        routes.push(RetrievalRoute::Body);
        let region_hits = body_index.score_regions(terms, analysis, term_match, budget);
        let mut grouped: BTreeMap<DocumentKey, Vec<BodyRegionHit>> = BTreeMap::new();
        for hit in region_hits {
            grouped.entry(hit.doc_key.clone()).or_default().push(hit);
        }
        let mut body_ranked: Vec<(DocumentKey, f64, Vec<SourceRegion>, u32)> = Vec::new();
        for (doc_key, hits) in grouped {
            let Some(doc) = state.documents.get(&doc_key) else {
                continue;
            };
            // Spec 04: navigation credit transfers bounded credit from `index.md` entries only.
            if nav_credit_enabled
                && doc.record.kind == DocumentKind::Index
                && apply_navigation_credit(
                    &doc_key,
                    doc,
                    terms,
                    analysis,
                    term_match,
                    granularity,
                    state,
                    metadata_index,
                    filters,
                    as_of,
                    &mut map,
                )
            {
                *nav_credit_applied = true;
            }
            if !doc_eligible_for_granularity(doc, granularity, filters, as_of) {
                continue;
            }
            let (selected, omitted) = BodyIndex::select_complementary_regions(&hits);
            let best_score = selected.first().map_or(0.0, |h| h.score);
            let bonus_extra = selected.iter().skip(1).map(|h| h.score * 0.15).sum::<f64>();
            let regions = selected.into_iter().map(|h| h.region).collect();
            body_ranked.push((doc_key, best_score + bonus_extra, regions, omitted));
        }
        body_ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (idx, (doc_key, score, regions, omitted)) in body_ranked.into_iter().enumerate() {
            let entry = map
                .entry(doc_key.clone())
                .or_insert_with(|| empty_candidate(doc_key));
            entry.score += score;
            entry.body_rank = Some(u32::try_from(idx.saturating_add(1)).unwrap_or(u32::MAX));
            entry.regions = regions;
            entry.omitted_regions = omitted;
        }
        if *nav_credit_applied && !routes.contains(&RetrievalRoute::NavigationCredit) {
            routes.push(RetrievalRoute::NavigationCredit);
        }
    }

    sort_candidates(map.into_values().collect())
}

#[allow(clippy::too_many_arguments)] // Evaluates single-link navigation lines in index.md for eligible targets.
fn apply_navigation_credit(
    nav_key: &DocumentKey,
    nav_doc: &IndexedDocument,
    query_terms: &[String],
    analysis: AnalysisMode,
    term_match: TermMatch,
    granularity: SearchGranularity,
    state: &crate::ports::GenerationState,
    metadata_index: &MetadataIndex,
    filters: &CompiledFilters,
    as_of: &Timestamp,
    candidates: &mut BTreeMap<DocumentKey, CandidateScore>,
) -> bool {
    let Some(ref text) = nav_doc.source_text else {
        return false;
    };
    let query_set: BTreeSet<&str> = query_terms.iter().map(String::as_str).collect();
    if query_set.is_empty() {
        return false;
    }
    let min_required = required_term_count(term_match, query_set.len());

    // Group resolved links_to occurrences by one-based line number; require EXACTLY one link on the line.
    let mut links_per_line: BTreeMap<u32, Vec<&okf_search_types::ReferenceOccurrence>> =
        BTreeMap::new();
    for occ in &nav_doc.occurrences {
        if occ.kind == OccurrenceKind::LinksTo {
            links_per_line
                .entry(occ.span.start_line)
                .or_default()
                .push(occ);
        }
    }

    let lines: Vec<&str> = text.lines().collect();
    let mut applied = false;
    for (line_no, occs) in links_per_line {
        if occs.len() != 1 {
            continue;
        }
        let occ = occs[0];
        if occ.resolution.state != TargetState::Resolved {
            continue;
        }
        let Some(ref target_id) = occ.resolution.target_id else {
            continue;
        };
        let Some(target_key) = metadata_index.doc_by_entity_id(target_id) else {
            continue;
        };
        let Some(target_doc) = state.documents.get(target_key) else {
            continue;
        };
        if target_doc.record.kind != DocumentKind::Concept
            || !doc_eligible_for_granularity(target_doc, granularity, filters, as_of)
        {
            continue;
        }
        let line_idx = usize::try_from(line_no.saturating_sub(1)).unwrap_or(usize::MAX);
        let Some(line_text) = lines.get(line_idx) else {
            continue;
        };
        let line_terms: BTreeSet<String> = match analysis {
            AnalysisMode::Split => tokenize_split(line_text)
                .into_iter()
                .map(|t| t.text)
                .collect(),
            AnalysisMode::Identifiers => tokenize_identifiers(line_text)
                .into_iter()
                .map(|t| t.text)
                .collect(),
        };
        let hits = u32::try_from(
            query_set
                .iter()
                .filter(|q| line_terms.contains(**q))
                .count(),
        )
        .unwrap_or(u32::MAX);
        if hits < min_required {
            continue;
        }
        let bonus = NAV_CREDIT_BONUS * f64::from(hits.max(1));
        let entry = candidates
            .entry(target_key.clone())
            .or_insert_with(|| empty_candidate(target_key.clone()));
        entry.score += bonus;
        if let Ok(ls) = LineSpan::new(line_no, line_no) {
            entry.nav_entries.push((nav_key.clone(), ls));
        }
        applied = true;
    }
    applied
}

#[allow(clippy::too_many_arguments)] // Prefilters via lexeme postings then verifies phrase against captured bytes.
fn plan_positional_phrase(
    lexemes: &[String],
    phrase_gap: u32,
    granularity: SearchGranularity,
    state: &crate::ports::GenerationState,
    body_index: &BodyIndex,
    filters: &CompiledFilters,
    as_of: &Timestamp,
    evidence: &mut EvidenceContext<'_>,
    budget: &mut WorkBudget,
) -> Result<Vec<CandidateScore>, crate::error::CoreError> {
    let prefiltered = body_index.prefilter_documents_all_lexemes(lexemes, budget);
    let mut witnesses_so_far: u32 = 0;
    let mut out = Vec::new();
    for doc_key in prefiltered {
        let Some(doc) = state.documents.get(&doc_key) else {
            continue;
        };
        if !doc_eligible_for_granularity(doc, granularity, filters, as_of) {
            continue;
        }
        let Some(text) = evidence.capture_verified_text(&doc_key, doc, budget)? else {
            continue;
        };
        let hits = find_phrase_witnesses(&text, lexemes, phrase_gap, &mut witnesses_so_far, budget);
        if !hits.is_empty() {
            let score = f64::from(u32::try_from(hits.len()).unwrap_or(u32::MAX));
            out.push(CandidateScore {
                doc_key,
                score,
                metadata_rank: None,
                body_rank: None,
                regions: Vec::new(),
                omitted_regions: 0,
                witnesses: hits,
                nav_entries: Vec::new(),
            });
        }
    }
    Ok(sort_candidates(out))
}

#[allow(clippy::too_many_arguments)] // Prefilters via lexeme postings then verifies near window against captured bytes.
fn plan_positional_near(
    lexemes: &[String],
    near_window: u32,
    granularity: SearchGranularity,
    state: &crate::ports::GenerationState,
    body_index: &BodyIndex,
    filters: &CompiledFilters,
    as_of: &Timestamp,
    evidence: &mut EvidenceContext<'_>,
    budget: &mut WorkBudget,
) -> Result<Vec<CandidateScore>, crate::error::CoreError> {
    let prefiltered = body_index.prefilter_documents_all_lexemes(lexemes, budget);
    let mut witnesses_so_far: u32 = 0;
    let mut out = Vec::new();
    for doc_key in prefiltered {
        let Some(doc) = state.documents.get(&doc_key) else {
            continue;
        };
        if !doc_eligible_for_granularity(doc, granularity, filters, as_of) {
            continue;
        }
        let Some(text) = evidence.capture_verified_text(&doc_key, doc, budget)? else {
            continue;
        };
        let hits = find_near_witnesses(&text, lexemes, near_window, &mut witnesses_so_far, budget);
        if !hits.is_empty() {
            let score = f64::from(u32::try_from(hits.len()).unwrap_or(u32::MAX));
            out.push(CandidateScore {
                doc_key,
                score,
                metadata_rank: None,
                body_rank: None,
                regions: Vec::new(),
                omitted_regions: 0,
                witnesses: hits,
                nav_entries: Vec::new(),
            });
        }
    }
    Ok(sort_candidates(out))
}

#[allow(clippy::too_many_arguments)] // Scans raw UTF-8 document bytes against filters and work budget.
fn plan_literal(
    needle: &str,
    ignore_case: bool,
    granularity: SearchGranularity,
    state: &crate::ports::GenerationState,
    filters: &CompiledFilters,
    as_of: &Timestamp,
    evidence: &mut EvidenceContext<'_>,
    budget: &mut WorkBudget,
) -> Result<Vec<CandidateScore>, crate::error::CoreError> {
    let mut witnesses_so_far: u32 = 0;
    let mut out = Vec::new();
    for (doc_key, doc) in &state.documents {
        if doc.record.kind == DocumentKind::Artifact
            || !doc_eligible_for_granularity(doc, granularity, filters, as_of)
        {
            continue;
        }
        let Some(text) = evidence.capture_verified_text(doc_key, doc, budget)? else {
            continue;
        };
        let hits =
            find_literal_witnesses(&text, needle, ignore_case, &mut witnesses_so_far, budget);
        if !hits.is_empty() {
            let score = f64::from(u32::try_from(hits.len()).unwrap_or(u32::MAX));
            out.push(CandidateScore {
                doc_key: doc_key.clone(),
                score,
                metadata_rank: None,
                body_rank: None,
                regions: Vec::new(),
                omitted_regions: 0,
                witnesses: hits,
                nav_entries: Vec::new(),
            });
        }
    }
    Ok(sort_candidates(out))
}

#[allow(clippy::too_many_arguments)] // Materializes top-k ranked items while counting total matches without reading discarded files.
fn build_ranked_items(
    candidates: &[CandidateScore],
    granularity: SearchGranularity,
    detail: DetailLevel,
    context_lines: u32,
    limit: usize,
    state: &crate::ports::GenerationState,
    filters: &CompiledFilters,
    as_of: &Timestamp,
    evidence: &mut EvidenceContext<'_>,
    budget: &mut WorkBudget,
) -> Result<(Vec<SearchItem>, u64), crate::error::CoreError> {
    let mut items = Vec::with_capacity(candidates.len().min(limit));
    let mut total_found: u64 = 0;

    for cand in candidates {
        let Some(doc) = state.documents.get(&cand.doc_key) else {
            continue;
        };
        let remaining = limit.saturating_sub(items.len());
        if granularity == SearchGranularity::Section && !doc.sections.is_empty() {
            let (sec_items, sec_matched) = build_section_items(
                cand,
                doc,
                detail,
                context_lines,
                remaining,
                filters,
                as_of,
                evidence,
                budget,
            )?;
            if sec_matched > 0 {
                total_found = total_found.saturating_add(sec_matched);
                items.extend(sec_items);
                continue;
            }
            if !filters.matches_document(doc, as_of) {
                continue;
            }
        }
        total_found = total_found.saturating_add(1);
        if remaining == 0 {
            continue;
        }
        let excerpts =
            collect_candidate_excerpts(cand, doc, detail, context_lines, state, evidence, budget)?;
        let mut item = make_document_search_item(doc, as_of, false);
        item.score = Some(cand.score);
        item.metadata_rank = cand.metadata_rank;
        item.body_rank = cand.body_rank;
        item.excerpts = excerpts;
        item.omitted_regions = cand.omitted_regions;
        items.push(item);
    }
    Ok((items, total_found))
}

#[allow(clippy::too_many_arguments)] // Collects witness, region, fallback, and navigation excerpts for one candidate.
fn collect_candidate_excerpts(
    cand: &CandidateScore,
    doc: &IndexedDocument,
    detail: DetailLevel,
    context_lines: u32,
    state: &crate::ports::GenerationState,
    evidence: &mut EvidenceContext<'_>,
    budget: &mut WorkBudget,
) -> Result<Vec<okf_search_types::Excerpt>, crate::error::CoreError> {
    let mut excerpts = Vec::new();
    let max_excerpts: usize = if detail == DetailLevel::Compact {
        1
    } else {
        limits::REGIONS_PER_OWNER_MAX
    };

    for (idx, witness) in cand.witnesses.iter().take(max_excerpts).enumerate() {
        let role = if idx == 0 {
            ExcerptRole::Primary
        } else {
            ExcerptRole::Complementary
        };
        let ancestry = heading_ancestry_at(doc, witness.span.byte_start);
        if let Some(ex) = evidence.build_excerpt(
            &cand.doc_key,
            doc,
            role,
            witness.span.line_span(),
            context_lines,
            ancestry,
            None,
            None,
            budget,
        )? {
            excerpts.push(ex);
        }
    }

    for (idx, region) in cand.regions.iter().take(max_excerpts).enumerate() {
        if excerpts.len() >= max_excerpts {
            break;
        }
        let role = if excerpts.is_empty() && idx == 0 {
            ExcerptRole::Primary
        } else {
            ExcerptRole::Complementary
        };
        if let Some(ex) = evidence.build_excerpt(
            &cand.doc_key,
            doc,
            role,
            region.span.line_span(),
            0,
            region.heading_ancestry.clone(),
            region.table_header_span,
            region.fence_info.clone(),
            budget,
        )? {
            excerpts.push(ex);
        }
    }

    if excerpts.is_empty() && doc.record.line_count > 0 {
        let first_end = doc.record.line_count.clamp(1, 20);
        if let Ok(ls) = LineSpan::new(1, first_end)
            && let Some(ex) = evidence.build_excerpt(
                &cand.doc_key,
                doc,
                ExcerptRole::Primary,
                ls,
                0,
                Vec::new(),
                None,
                None,
                budget,
            )?
        {
            excerpts.push(ex);
        }
    }

    if detail == DetailLevel::Evidence {
        for (nav_key, nav_span) in cand.nav_entries.iter().take(limits::REGIONS_PER_OWNER_MAX) {
            if let Some(nav_doc) = state.documents.get(nav_key)
                && let Some(ex) = evidence.build_excerpt(
                    nav_key,
                    nav_doc,
                    ExcerptRole::NavigationEntry,
                    *nav_span,
                    0,
                    Vec::new(),
                    None,
                    None,
                    budget,
                )?
            {
                excerpts.push(ex);
            }
        }
    }
    Ok(excerpts)
}

struct SectionSliceTarget<'a> {
    section: &'a okf_search_types::Section,
    lines: Option<LineSpan>,
    table_header_span: Option<okf_search_types::SourceSpan>,
    fence_info: Option<String>,
}

#[allow(clippy::too_many_arguments)] // Builds section-granularity SearchItems inheriting concept metadata.
fn build_section_items(
    cand: &CandidateScore,
    doc: &IndexedDocument,
    detail: DetailLevel,
    context_lines: u32,
    remaining_limit: usize,
    filters: &CompiledFilters,
    as_of: &Timestamp,
    evidence: &mut EvidenceContext<'_>,
    budget: &mut WorkBudget,
) -> Result<(Vec<SearchItem>, u64), crate::error::CoreError> {
    let mut target_sections: Vec<SectionSliceTarget<'_>> = Vec::new();
    let mut seen_sec_ids = BTreeSet::new();

    for w in &cand.witnesses {
        if let Some(sec) = section_covering(doc, w.span.byte_start)
            && seen_sec_ids.insert(sec.id.as_str())
        {
            target_sections.push(SectionSliceTarget {
                section: sec,
                lines: Some(w.span.line_span()),
                table_header_span: None,
                fence_info: None,
            });
        }
    }
    for reg in &cand.regions {
        if let Some(sec) = doc
            .sections
            .iter()
            .find(|s| s.id.as_str() == reg.owner_id.as_str())
            && seen_sec_ids.insert(sec.id.as_str())
        {
            target_sections.push(SectionSliceTarget {
                section: sec,
                lines: Some(reg.span.line_span()),
                table_header_span: reg.table_header_span,
                fence_info: reg.fence_info.clone(),
            });
        }
    }
    if target_sections.is_empty()
        && let Some(first) = doc.sections.first()
    {
        target_sections.push(SectionSliceTarget {
            section: first,
            lines: None,
            table_header_span: None,
            fence_info: None,
        });
    }

    let mut out = Vec::new();
    let mut matched_count: u64 = 0;
    for target in target_sections {
        let sec = target.section;
        if !filters.matches_section(doc, sec, as_of) {
            continue;
        }
        matched_count = matched_count.saturating_add(1);
        if out.len() >= remaining_limit {
            continue;
        }
        let slice_lines = target.lines.unwrap_or_else(|| sec.span.line_span());
        let ctx = if detail == DetailLevel::Compact {
            0
        } else {
            context_lines
        };
        let mut excerpts = Vec::new();
        if let Some(ex) = evidence.build_excerpt(
            &cand.doc_key,
            doc,
            ExcerptRole::Primary,
            slice_lines,
            ctx,
            sec.heading_ancestry.clone(),
            target.table_header_span,
            target.fence_info,
            budget,
        )? {
            excerpts.push(ex);
        }
        let mut item = make_section_search_item(doc, sec, as_of, false);
        item.score = Some(cand.score);
        item.metadata_rank = cand.metadata_rank;
        item.body_rank = cand.body_rank;
        item.excerpts = excerpts;
        out.push(item);
    }
    Ok((out, matched_count))
}

#[allow(clippy::too_many_arguments)] // Appends optional 1-hop relation neighbors without altering match scores.
fn enrich_with_relations(
    items: &mut Vec<SearchItem>,
    edges_out: &mut Vec<RelationEdge>,
    relation_ctx: RelationContext,
    state: &crate::ports::GenerationState,
    metadata_index: &MetadataIndex,
    filters: &CompiledFilters,
    as_of: &Timestamp,
    budget: &mut WorkBudget,
) {
    let mut existing_ids: BTreeSet<EntityId> = items.iter().map(|i| i.entity_id.clone()).collect();
    let mut seed_doc_keys: BTreeSet<DocumentKey> = BTreeSet::new();
    let mut seed_owners: BTreeSet<EntityId> = BTreeSet::new();
    for item in items.iter() {
        seed_owners.insert(item.entity_id.clone());
        let dk = DocumentKey::new(item.bundle_key.clone(), item.relative_path.clone());
        seed_doc_keys.insert(dk.clone());
        // Include section/footnote owners belonging to concept/document seeds so links and
        // citations authored under Markdown headings are surfaced in `relation_context`.
        if item.entity_kind != EntityKind::Section
            && let Some(doc) = state.documents.get(&dk)
        {
            seed_owners.insert(doc.record.id.to_entity_id());
            for sec in &doc.sections {
                seed_owners.insert(sec.id.to_entity_id());
            }
            for fdef in &doc.footnotes {
                seed_owners.insert(fdef.id.to_entity_id());
            }
        }
    }
    let mut added_items = Vec::new();
    let mut capped = false;

    for dk in &seed_doc_keys {
        if capped {
            break;
        }
        let Some(doc) = state.documents.get(dk) else {
            continue;
        };
        for edge in &doc.edges {
            let kind_ok = match relation_ctx {
                RelationContext::None => false,
                RelationContext::Links => edge.kind == RelationKind::LinksTo,
                RelationContext::Citations => edge.kind == RelationKind::Cites,
                RelationContext::Both => {
                    matches!(edge.kind, RelationKind::LinksTo | RelationKind::Cites)
                }
            };
            if !kind_ok || !seed_owners.contains(&edge.from_id) {
                continue;
            }
            if u32::try_from(edges_out.len()).unwrap_or(u32::MAX)
                >= budget.limits.returned_edges_max
            {
                budget.record_truncation(
                    TruncationKind::ReturnedEdges,
                    u64::from(budget.limits.returned_edges_max),
                    Some(1),
                    "relation enrichment edge cap reached",
                );
                capped = true;
                break;
            }
            edges_out.push(edge.clone());
            if let Some(ref tid) = edge.to_id
                && !existing_ids.contains(tid)
                && let Some(neighbor_dk) = metadata_index.doc_by_entity_id(tid)
                && let Some(neighbor_doc) = state.documents.get(neighbor_dk)
                && filters.matches_document(neighbor_doc, as_of)
            {
                existing_ids.insert(tid.clone());
                added_items.push(make_document_search_item(neighbor_doc, as_of, true));
            }
        }
    }
    items.extend(added_items);
}

/// Constructs a `SearchItem` representing a document or concept with `as_of`-evaluated staleness.
#[must_use]
pub fn make_document_search_item(
    doc: &IndexedDocument,
    as_of: &Timestamp,
    connected: bool,
) -> SearchItem {
    if let Some(ref c) = doc.concept {
        let mut lifecycle = c.lifecycle.clone();
        lifecycle.staleness = Some(lifecycle.evaluate_staleness(as_of));
        SearchItem {
            entity_id: c.id.to_entity_id(),
            entity_kind: EntityKind::Concept,
            bundle_key: c.bundle_key.clone(),
            relative_path: c.relative_path.clone(),
            concept_key: Some(c.concept_key.clone()),
            title: c.title.clone(),
            concept_type: c.concept_type.clone(),
            description: c.description.clone(),
            tags: c.tags.clone(),
            trust: Some(c.trust.clone()),
            lifecycle: Some(lifecycle),
            metadata_inherited: false,
            connected,
            score: None,
            metadata_rank: None,
            body_rank: None,
            excerpts: Vec::new(),
            omitted_regions: 0,
        }
    } else {
        SearchItem {
            entity_id: doc.record.id.to_entity_id(),
            entity_kind: EntityKind::from(doc.record.kind),
            bundle_key: doc.record.bundle_key.clone(),
            relative_path: doc.record.relative_path.clone(),
            concept_key: None,
            title: doc.record.relative_path.file_stem().to_owned(),
            concept_type: None,
            description: None,
            tags: Vec::new(),
            trust: None,
            lifecycle: None,
            metadata_inherited: false,
            connected,
            score: None,
            metadata_rank: None,
            body_rank: None,
            excerpts: Vec::new(),
            omitted_regions: 0,
        }
    }
}

/// Constructs a `SearchItem` representing a `Section` inheriting owning concept metadata.
#[must_use]
pub fn make_section_search_item(
    doc: &IndexedDocument,
    sec: &okf_search_types::Section,
    as_of: &Timestamp,
    connected: bool,
) -> SearchItem {
    let (concept_key, concept_type, description, tags, trust, lifecycle) =
        if let Some(ref c) = doc.concept {
            let mut lc = c.lifecycle.clone();
            lc.staleness = Some(lc.evaluate_staleness(as_of));
            (
                Some(c.concept_key.clone()),
                c.concept_type.clone(),
                c.description.clone(),
                c.tags.clone(),
                Some(c.trust.clone()),
                Some(lc),
            )
        } else {
            (None, None, None, Vec::new(), None, None)
        };
    SearchItem {
        entity_id: sec.id.to_entity_id(),
        entity_kind: EntityKind::Section,
        bundle_key: sec.bundle_key.clone(),
        relative_path: sec.relative_path.clone(),
        concept_key,
        title: sec.heading_text.clone(),
        concept_type,
        description,
        tags,
        trust,
        lifecycle,
        metadata_inherited: doc.concept.is_some(),
        connected,
        score: None,
        metadata_rank: None,
        body_rank: None,
        excerpts: Vec::new(),
        omitted_regions: 0,
    }
}

fn insert_exact_hit(map: &mut BTreeMap<DocumentKey, CandidateScore>, dk: &DocumentKey, boost: f64) {
    let entry = map
        .entry(dk.clone())
        .or_insert_with(|| empty_candidate(dk.clone()));
    entry.score += boost;
}

fn empty_candidate(doc_key: DocumentKey) -> CandidateScore {
    CandidateScore {
        doc_key,
        score: 0.0,
        metadata_rank: None,
        body_rank: None,
        regions: Vec::new(),
        omitted_regions: 0,
        witnesses: Vec::new(),
        nav_entries: Vec::new(),
    }
}

fn sort_candidates(mut cands: Vec<CandidateScore>) -> Vec<CandidateScore> {
    cands.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.doc_key.cmp(&b.doc_key))
    });
    cands
}

fn section_covering(doc: &IndexedDocument, byte_pos: u64) -> Option<&okf_search_types::Section> {
    doc.sections
        .iter()
        .filter(|s| s.span.byte_start <= byte_pos && byte_pos < s.span.byte_end)
        .max_by_key(|s| (s.heading_level, s.span.byte_start))
}

fn heading_ancestry_at(doc: &IndexedDocument, byte_pos: u64) -> Vec<String> {
    section_covering(doc, byte_pos).map_or_else(Vec::new, |s| s.heading_ancestry.clone())
}
