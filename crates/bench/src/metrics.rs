//! Deterministic IR, multi-region evidence, footnote attribution, and byte-efficiency evaluation
//! metrics plus equal-budget ablation arms and per-family regression diffing.

use std::collections::{BTreeMap, BTreeSet};

use okf_search::{
    AccuracyQuery, AccuracyQueryRequest, AccuracyRunReport, AnalysisMode, EvalFamily, EvalSplit,
    Excerpt, FamilyMetrics, FieldNormalization, LineSpan, RankingStrategy, RelationContext,
    SearchIntent, SearchRequest, SearchService, VersionVector, limits::WIRE_SCHEMA_VERSION,
};

use crate::{BenchError, Result};

/// Equal-budget ablation arms specified in `08-benchmark-and-evaluation.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvalArm {
    /// Default OKF metadata + body + `navigation_credit = true`, `relation_context = none`.
    Auto,
    /// Metadata channel only (`ranking = metadata`).
    MetadataOnly,
    /// Body channel only (`ranking = body`).
    BodyOnly,
    /// Cross-field BM25F normalization (`normalization = bm25f`).
    Bm25f,
    /// Identifier-preserving analysis (`analysis = identifiers`).
    Identifiers,
    /// Navigation credit disabled (`navigation_credit = false`).
    NoNavCredit,
    /// Enriched with `links_to` neighbors.
    RelationLinks,
    /// Enriched with `cites` neighbors.
    RelationCitations,
    /// Enriched with both `links_to` and `cites` neighbors.
    RelationBoth,
    /// Lower-bound literal baseline (`intent = literal`).
    LiteralBaseline,
}

impl EvalArm {
    /// Complete ordered list of all 10 equal-budget Spec 08 ablation arms.
    pub const ALL: &'static [Self] = &[
        Self::Auto,
        Self::MetadataOnly,
        Self::BodyOnly,
        Self::Bm25f,
        Self::Identifiers,
        Self::NoNavCredit,
        Self::RelationLinks,
        Self::RelationCitations,
        Self::RelationBoth,
        Self::LiteralBaseline,
    ];

    /// Canonical arm identifier string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::MetadataOnly => "metadata_only",
            Self::BodyOnly => "body_only",
            Self::Bm25f => "bm25f",
            Self::Identifiers => "identifiers",
            Self::NoNavCredit => "no_nav_credit",
            Self::RelationLinks => "relation_links",
            Self::RelationCitations => "relation_citations",
            Self::RelationBoth => "relation_both",
            Self::LiteralBaseline => "literal_baseline",
        }
    }

    /// Parses an arm identifier string.
    ///
    /// # Errors
    ///
    /// Returns [`BenchError::Invalid`] if `name` is not a known arm.
    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "auto" => Ok(Self::Auto),
            "metadata_only" => Ok(Self::MetadataOnly),
            "body_only" => Ok(Self::BodyOnly),
            "bm25f" => Ok(Self::Bm25f),
            "identifiers" => Ok(Self::Identifiers),
            "no_nav_credit" => Ok(Self::NoNavCredit),
            "relation_links" => Ok(Self::RelationLinks),
            "relation_citations" => Ok(Self::RelationCitations),
            "relation_both" => Ok(Self::RelationBoth),
            "literal_baseline" => Ok(Self::LiteralBaseline),
            other => Err(BenchError::Invalid(format!("unknown eval arm '{other}'"))),
        }
    }

    /// Applies this ablation arm's overrides onto a `SearchRequest` while preserving the 64 KiB cap.
    #[must_use]
    pub fn apply_to_search(self, base: &SearchRequest) -> SearchRequest {
        let mut req = base.clone();
        let mut opts = req.options.clone().unwrap_or_default();
        match self {
            Self::Auto => {}
            Self::MetadataOnly => opts.ranking = Some(RankingStrategy::Metadata),
            Self::BodyOnly => opts.ranking = Some(RankingStrategy::Body),
            Self::Bm25f => opts.normalization = Some(FieldNormalization::Bm25f),
            Self::Identifiers => opts.analysis = Some(AnalysisMode::Identifiers),
            Self::NoNavCredit => opts.navigation_credit = Some(false),
            Self::RelationLinks => opts.relation_context = Some(RelationContext::Links),
            Self::RelationCitations => opts.relation_context = Some(RelationContext::Citations),
            Self::RelationBoth => opts.relation_context = Some(RelationContext::Both),
            Self::LiteralBaseline => req.intent = Some(SearchIntent::Literal),
        }
        req.options = Some(opts);
        req
    }
}

#[derive(Debug, Default)]
struct QueryOutcome {
    hit1: f64,
    hit3: f64,
    hit8: f64,
    rr10: f64,
    ndcg10: f64,
    region_recall: f64,
    attr_precision: f64,
    attr_recall: f64,
    duplicate_bytes: u64,
    bytes_to_evidence: f64,
}

/// Run metadata passed to [`evaluate_suite`].
#[derive(Debug, Clone, Copy)]
pub struct EvalRunConfig<'a> {
    /// Corpus name recorded in `AccuracyRunReport`.
    pub corpus_name: &'a str,
    /// Corpus revision string recorded in `AccuracyRunReport`.
    pub corpus_revision: &'a str,
    /// Active equal-budget ablation arm.
    pub arm: EvalArm,
    /// Active evaluation split (`dev` or `held_out`).
    pub split: EvalSplit,
    /// Total elapsed wall time in milliseconds.
    pub elapsed_ms: u64,
}

/// Evaluates all queries matching `cfg.split` under `cfg.arm` and returns a canonical `AccuracyRunReport`.
///
/// # Errors
///
/// Returns [`BenchError`] if any query fails unexpectedly.
pub fn evaluate_suite(
    service: &SearchService<'_>,
    queries: &[AccuracyQuery],
    cfg: EvalRunConfig<'_>,
) -> Result<AccuracyRunReport> {
    assert_ne!(cfg.corpus_name.trim(), "");
    assert_ne!(cfg.corpus_revision.trim(), "");

    let mut all_outcomes: Vec<QueryOutcome> = Vec::new();
    let mut by_family_outcomes: BTreeMap<EvalFamily, Vec<QueryOutcome>> = BTreeMap::new();

    for query in queries.iter().filter(|q| q.split == cfg.split) {
        let outcome = evaluate_single_query(service, query, cfg.arm)?;
        by_family_outcomes
            .entry(query.family)
            .or_default()
            .push(QueryOutcome {
                hit1: outcome.hit1,
                hit3: outcome.hit3,
                hit8: outcome.hit8,
                rr10: outcome.rr10,
                ndcg10: outcome.ndcg10,
                region_recall: outcome.region_recall,
                attr_precision: outcome.attr_precision,
                attr_recall: outcome.attr_recall,
                duplicate_bytes: outcome.duplicate_bytes,
                bytes_to_evidence: outcome.bytes_to_evidence,
            });
        all_outcomes.push(outcome);
    }

    let overall = aggregate_outcomes(&all_outcomes);
    let mut by_family = BTreeMap::new();
    for (fam, list) in by_family_outcomes {
        by_family.insert(fam.as_str().to_owned(), aggregate_outcomes(&list));
    }

    Ok(AccuracyRunReport {
        schema_version: WIRE_SCHEMA_VERSION,
        corpus_name: cfg.corpus_name.to_owned(),
        corpus_revision: cfg.corpus_revision.to_owned(),
        arm: cfg.arm.as_str().to_owned(),
        split: cfg.split,
        versions: VersionVector::current(),
        overall,
        by_family,
        elapsed_ms: cfg.elapsed_ms,
    })
}

/// Per-family regression finding returned by [`diff_reports`].
#[derive(Debug, Clone, PartialEq)]
pub struct RegressionFinding {
    /// Family name (or `"overall"`).
    pub scope: String,
    /// Metric name that regressed.
    pub metric: String,
    /// Baseline value.
    pub baseline: f64,
    /// Candidate value.
    pub candidate: f64,
}

/// Compares `baseline` and `candidate` reports overall and per family, flagging every regression
/// exceeding `tolerance`.
#[must_use]
pub fn diff_reports(
    baseline: &AccuracyRunReport,
    candidate: &AccuracyRunReport,
    tolerance: f64,
) -> Vec<RegressionFinding> {
    assert!(tolerance >= 0.0);
    let mut regressions = Vec::new();
    compare_metrics(
        "overall",
        &baseline.overall,
        &candidate.overall,
        tolerance,
        &mut regressions,
    );
    for (fam, base_m) in &baseline.by_family {
        if let Some(cand_m) = candidate.by_family.get(fam) {
            compare_metrics(fam, base_m, cand_m, tolerance, &mut regressions);
        }
    }
    regressions
}

fn compare_metrics(
    scope: &str,
    base: &FamilyMetrics,
    cand: &FamilyMetrics,
    tolerance: f64,
    out: &mut Vec<RegressionFinding>,
) {
    let higher_is_better: [(&str, f64, f64); 8] = [
        ("hit_at_1", base.hit_at_1, cand.hit_at_1),
        ("hit_at_3", base.hit_at_3, cand.hit_at_3),
        ("hit_at_8", base.hit_at_8, cand.hit_at_8),
        ("mrr_at_10", base.mrr_at_10, cand.mrr_at_10),
        ("ndcg_at_10", base.ndcg_at_10, cand.ndcg_at_10),
        ("region_recall", base.region_recall, cand.region_recall),
        (
            "attribution_precision",
            base.attribution_precision,
            cand.attribution_precision,
        ),
        (
            "attribution_recall",
            base.attribution_recall,
            cand.attribution_recall,
        ),
    ];
    for (name, b, c) in higher_is_better {
        if c + tolerance < b {
            out.push(RegressionFinding {
                scope: scope.to_owned(),
                metric: name.to_owned(),
                baseline: b,
                candidate: c,
            });
        }
    }
}

fn evaluate_single_query(
    service: &SearchService<'_>,
    query: &AccuracyQuery,
    arm: EvalArm,
) -> Result<QueryOutcome> {
    let expected_paths: BTreeSet<String> = query
        .expected_paths
        .iter()
        .map(|p| p.as_str().to_owned())
        .collect();
    let expected_ids: BTreeSet<String> = query
        .expected_entity_ids
        .iter()
        .map(|id| id.as_str().to_owned())
        .collect();
    let is_negative = expected_paths.is_empty() && expected_ids.is_empty();

    let exec = execute_eval_request(service, &query.request, arm)?;

    if is_negative {
        let clean = exec.returned_paths.is_empty() && exec.returned_ids.is_empty();
        let score = if clean { 1.0 } else { 0.0 };
        return Ok(QueryOutcome {
            hit1: score,
            hit3: score,
            hit8: score,
            rr10: score,
            ndcg10: score,
            region_recall: 1.0,
            attr_precision: 1.0,
            attr_recall: 1.0,
            duplicate_bytes: count_duplicate_excerpt_bytes(&exec.excerpts),
            bytes_to_evidence: exec.response_bytes,
        });
    }

    let (hit1, hit3, hit8, rr10, ndcg10) = score_ranking(
        &exec.returned_paths,
        &exec.returned_ids,
        &expected_paths,
        &expected_ids,
    );
    let region_recall = score_region_recall(&exec.excerpts, &query.required_spans);
    let (attr_precision, attr_recall) =
        score_attribution(&exec.source_ids, &query.expected_source_ids);

    Ok(QueryOutcome {
        hit1,
        hit3,
        hit8,
        rr10,
        ndcg10,
        region_recall,
        attr_precision,
        attr_recall,
        duplicate_bytes: count_duplicate_excerpt_bytes(&exec.excerpts),
        bytes_to_evidence: exec.response_bytes,
    })
}

struct EvalExecution {
    returned_paths: Vec<String>,
    returned_ids: Vec<String>,
    excerpts: Vec<Excerpt>,
    source_ids: BTreeSet<String>,
    response_bytes: f64,
}

fn execute_eval_request(
    service: &SearchService<'_>,
    req: &AccuracyQueryRequest,
    arm: EvalArm,
) -> Result<EvalExecution> {
    match req {
        AccuracyQueryRequest::Lookup(r) => {
            let res = service.lookup(r)?;
            let response_bytes = serialized_len_f64(&res)?;
            let returned_paths = res
                .items
                .iter()
                .map(|i| i.relative_path.as_str().to_owned())
                .collect();
            let returned_ids = res
                .items
                .iter()
                .map(|i| i.entity_id.as_str().to_owned())
                .collect();
            let excerpts = collect_item_excerpts(&res.items);
            let source_ids = collect_source_ids(&res.context.sources_table);
            Ok(EvalExecution {
                returned_paths,
                returned_ids,
                excerpts,
                source_ids,
                response_bytes,
            })
        }
        AccuracyQueryRequest::Search(r) => {
            let adjusted = arm.apply_to_search(r);
            let res = service.search(&adjusted)?;
            let response_bytes = serialized_len_f64(&res)?;
            let returned_paths = res
                .items
                .iter()
                .map(|i| i.relative_path.as_str().to_owned())
                .collect();
            let returned_ids = res
                .items
                .iter()
                .map(|i| i.entity_id.as_str().to_owned())
                .collect();
            let excerpts = collect_item_excerpts(&res.items);
            let source_ids = collect_source_ids(&res.context.sources_table);
            Ok(EvalExecution {
                returned_paths,
                returned_ids,
                excerpts,
                source_ids,
                response_bytes,
            })
        }
        AccuracyQueryRequest::Relations(r) => {
            let res = service.relations(r)?;
            let response_bytes = serialized_len_f64(&res)?;
            let returned_paths = res
                .nodes
                .iter()
                .map(|i| i.relative_path.as_str().to_owned())
                .collect();
            let returned_ids = res
                .nodes
                .iter()
                .map(|i| i.entity_id.as_str().to_owned())
                .collect();
            let excerpts = collect_item_excerpts(&res.nodes);
            let source_ids = collect_source_ids(&res.context.sources_table);
            Ok(EvalExecution {
                returned_paths,
                returned_ids,
                excerpts,
                source_ids,
                response_bytes,
            })
        }
        AccuracyQueryRequest::Read(r) => {
            let res = service.read(r)?;
            let response_bytes = serialized_len_f64(&res)?;
            let returned_paths = res
                .excerpts
                .iter()
                .map(|e| e.relative_path.as_str().to_owned())
                .collect();
            let returned_ids = res
                .entity_id
                .iter()
                .map(|id| id.as_str().to_owned())
                .collect();
            let source_ids = collect_source_ids(&res.context.sources_table);
            Ok(EvalExecution {
                returned_paths,
                returned_ids,
                excerpts: res.excerpts,
                source_ids,
                response_bytes,
            })
        }
    }
}

fn score_ranking(
    returned_paths: &[String],
    returned_ids: &[String],
    expected_paths: &BTreeSet<String>,
    expected_ids: &BTreeSet<String>,
) -> (f64, f64, f64, f64, f64) {
    let mut first_hit_rank: Option<usize> = None;
    let mut dcg = 0.0_f64;
    let mut matched_unique: BTreeSet<String> = BTreeSet::new();

    for (idx, path) in returned_paths.iter().take(10).enumerate() {
        let id = returned_ids.get(idx).map_or("", String::as_str);
        let matched_by_id = expected_ids.contains(id);
        let matched_by_path = expected_paths.contains(path);
        let dedup_key = if matched_by_id {
            id.to_owned()
        } else {
            path.clone()
        };
        if (matched_by_id || matched_by_path) && matched_unique.insert(dedup_key) {
            let rank = idx.saturating_add(1);
            if first_hit_rank.is_none() {
                first_hit_rank = Some(rank);
            }
            let denom = (usize_to_f64(rank) + 1.0).log2();
            dcg += 1.0 / denom;
        }
    }

    let ideal_count = expected_paths.len().max(expected_ids.len()).min(10);
    let mut idcg = 0.0_f64;
    for r in 1..=ideal_count {
        idcg += 1.0 / (usize_to_f64(r) + 1.0).log2();
    }
    let ndcg10 = if idcg > 0.0 {
        (dcg / idcg).clamp(0.0, 1.0)
    } else {
        1.0
    };

    let (hit1, hit3, hit8, rr10) = match first_hit_rank {
        Some(r) => (
            if r <= 1 { 1.0 } else { 0.0 },
            if r <= 3 { 1.0 } else { 0.0 },
            if r <= 8 { 1.0 } else { 0.0 },
            1.0 / usize_to_f64(r),
        ),
        None => (0.0, 0.0, 0.0, 0.0),
    };
    (hit1, hit3, hit8, rr10, ndcg10)
}

fn score_region_recall(excerpts: &[Excerpt], required: &[LineSpan]) -> f64 {
    if required.is_empty() {
        return 1.0;
    }
    let mut covered = 0usize;
    for req in required {
        let ok = excerpts
            .iter()
            .any(|ex| ex.span.start_line <= req.end_line && ex.span.end_line >= req.start_line);
        if ok {
            covered = covered.saturating_add(1);
        }
    }
    (usize_to_f64(covered) / usize_to_f64(required.len())).clamp(0.0, 1.0)
}

fn score_attribution(actual: &BTreeSet<String>, expected: &[String]) -> (f64, f64) {
    if expected.is_empty() {
        return (1.0, 1.0);
    }
    let exp_set: BTreeSet<&str> = expected.iter().map(String::as_str).collect();
    let matched = actual
        .iter()
        .filter(|id| exp_set.contains(id.as_str()))
        .count();
    let precision = if actual.is_empty() {
        0.0
    } else {
        (usize_to_f64(matched) / usize_to_f64(actual.len())).clamp(0.0, 1.0)
    };
    let recall = (usize_to_f64(matched) / usize_to_f64(exp_set.len())).clamp(0.0, 1.0);
    (precision, recall)
}

fn count_duplicate_excerpt_bytes(excerpts: &[Excerpt]) -> u64 {
    let mut by_doc: BTreeMap<String, Vec<(u64, u64)>> = BTreeMap::new();
    for ex in excerpts {
        let key = format!("{}:{}", ex.bundle_key, ex.relative_path);
        by_doc
            .entry(key)
            .or_default()
            .push((ex.span.byte_start, ex.span.byte_end));
    }
    let mut dup_bytes: u64 = 0;
    for spans in by_doc.values_mut() {
        spans.sort_unstable();
        let mut max_end: u64 = 0;
        for &(s, e) in spans.iter() {
            if s < max_end {
                let overlap_end = e.min(max_end);
                dup_bytes = dup_bytes.saturating_add(overlap_end.saturating_sub(s));
            }
            max_end = max_end.max(e);
        }
    }
    dup_bytes
}

fn aggregate_outcomes(outcomes: &[QueryOutcome]) -> FamilyMetrics {
    let n = outcomes.len();
    if n == 0 {
        return FamilyMetrics::default();
    }
    let denom = usize_to_f64(n);
    let mut sum_h1 = 0.0;
    let mut sum_h3 = 0.0;
    let mut sum_h8 = 0.0;
    let mut sum_mrr = 0.0;
    let mut sum_ndcg = 0.0;
    let mut sum_reg = 0.0;
    let mut precision_total = 0.0;
    let mut recall_total = 0.0;
    let mut sum_dup: u64 = 0;
    let mut sum_bytes = 0.0;

    for o in outcomes {
        sum_h1 += o.hit1;
        sum_h3 += o.hit3;
        sum_h8 += o.hit8;
        sum_mrr += o.rr10;
        sum_ndcg += o.ndcg10;
        sum_reg += o.region_recall;
        precision_total += o.attr_precision;
        recall_total += o.attr_recall;
        sum_dup = sum_dup.saturating_add(o.duplicate_bytes);
        sum_bytes += o.bytes_to_evidence;
    }

    FamilyMetrics {
        query_count: u64::try_from(n).unwrap_or(u64::MAX),
        hit_at_1: (sum_h1 / denom).clamp(0.0, 1.0),
        hit_at_3: (sum_h3 / denom).clamp(0.0, 1.0),
        hit_at_8: (sum_h8 / denom).clamp(0.0, 1.0),
        mrr_at_10: (sum_mrr / denom).clamp(0.0, 1.0),
        ndcg_at_10: (sum_ndcg / denom).clamp(0.0, 1.0),
        region_recall: (sum_reg / denom).clamp(0.0, 1.0),
        attribution_precision: (precision_total / denom).clamp(0.0, 1.0),
        attribution_recall: (recall_total / denom).clamp(0.0, 1.0),
        duplicate_excerpt_bytes: sum_dup,
        mean_bytes_to_evidence: (sum_bytes / denom).max(0.0),
    }
}

fn collect_item_excerpts(items: &[okf_search::SearchItem]) -> Vec<Excerpt> {
    let mut out = Vec::new();
    for item in items {
        out.extend(item.excerpts.iter().cloned());
    }
    out
}

fn collect_source_ids(table: &BTreeMap<String, okf_search::SourceDeclaration>) -> BTreeSet<String> {
    table
        .values()
        .filter_map(|decl| decl.source_id.clone())
        .collect()
}

fn serialized_len_f64<T: serde::Serialize>(val: &T) -> Result<f64> {
    let bytes = serde_json::to_vec(val)?;
    Ok(usize_to_f64(bytes.len()))
}

fn usize_to_f64(v: usize) -> f64 {
    f64::from(u32::try_from(v).unwrap_or(u32::MAX))
}
