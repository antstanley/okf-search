//! Canonical accuracy evaluation query and report DTOs for `okf-eval`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::entity::VersionVector;
use crate::ids::{EntityId, RelativePath};
use crate::query::{LookupRequest, ReadRequest, RelationsRequest, SearchRequest};
use crate::span::LineSpan;

/// Evaluation query dataset split (`dev` for tuning, `held_out` frozen for final evaluation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalSplit {
    /// Development split (60%).
    Dev,
    /// Held-out split (40%, untouched during tuning).
    HeldOut,
}

/// Evaluation query family targeting distinct OKF retrieval behaviors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalFamily {
    /// Exact `concept_key`, title, resource, and duplicate-title disambiguation.
    ExactNav,
    /// Natural-language conceptual discovery queries.
    ParaphraseDiscovery,
    /// Multi-chunk section recall and per-claim footnote attribution.
    SectionAndEvidence,
    /// Exact phrase, proximity near, and raw byte literal verification.
    PositionalLiteral,
    /// Authored graph traversal and corpus-wide citation precision/recall.
    GraphAndAttribution,
    /// Absent topics, strict structured filters, and mismatch withholding.
    NegativeAndFiltered,
}

impl EvalFamily {
    /// Returns the canonical `snake_case` wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExactNav => "exact_nav",
            Self::ParaphraseDiscovery => "paraphrase_discovery",
            Self::SectionAndEvidence => "section_and_evidence",
            Self::PositionalLiteral => "positional_literal",
            Self::GraphAndAttribution => "graph_and_attribution",
            Self::NegativeAndFiltered => "negative_and_filtered",
        }
    }
}

/// Polymorphic request payload stored in an `AccuracyQuery`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AccuracyQueryRequest {
    /// Exact or prefix lookup request.
    Lookup(LookupRequest),
    /// Ranked, positional, or literal search request.
    Search(SearchRequest),
    /// Directed relationship traversal request.
    Relations(RelationsRequest),
    /// Hash-verified slice read request.
    Read(ReadRequest),
}

/// One versioned ground-truth evaluation query case (`fixtures/eval/inkling-queries.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccuracyQuery {
    /// Unique stable query identifier.
    pub query_id: String,
    /// Pinned corpus revision identifier (e.g. `c8541d9d3765`).
    pub corpus_revision: String,
    /// Evaluation family category.
    pub family: EvalFamily,
    /// Dataset split (`dev` or `held_out`).
    pub split: EvalSplit,
    /// Typed query request executed against `okf-search`.
    pub request: AccuracyQueryRequest,
    /// Expected matching document relative paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_paths: Vec<RelativePath>,
    /// Expected matching opaque entity IDs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_entity_ids: Vec<EntityId>,
    /// Required source line spans that delivered excerpts must cover.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_spans: Vec<LineSpan>,
    /// Expected joined `sources[].id` labels inside `context.sources_table`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_source_ids: Vec<String>,
}

/// Aggregate IR, evidence, attribution, and byte-efficiency metrics for a query set.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FamilyMetrics {
    /// Number of evaluated queries in this slice.
    pub query_count: u64,
    /// Fraction of queries with an expected hit at rank 1.
    pub hit_at_1: f64,
    /// Fraction of queries with an expected hit in top 3.
    pub hit_at_3: f64,
    /// Fraction of queries with an expected hit in top 8.
    pub hit_at_8: f64,
    /// Mean Reciprocal Rank at cutoff 10.
    pub mrr_at_10: f64,
    /// Normalized Discounted Cumulative Gain at cutoff 10.
    pub ndcg_at_10: f64,
    /// Fraction of required source spans covered by delivered excerpts.
    pub region_recall: f64,
    /// Precision of joined `sources_table` attribution entries.
    pub attribution_precision: f64,
    /// Recall of expected `sources[].id` attribution entries.
    pub attribution_recall: f64,
    /// Total overlapping/duplicate excerpt bytes delivered across the query slice.
    pub duplicate_excerpt_bytes: u64,
    /// Mean compact-JSON response bytes required to reach first relevant evidence.
    pub mean_bytes_to_evidence: f64,
}

/// Canonical accuracy evaluation report emitted by `okf-eval`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccuracyRunReport {
    /// Wire JSON schema version (`1`).
    pub schema_version: u32,
    /// Evaluated corpus name (e.g. `inkling-research-graph`).
    pub corpus_name: String,
    /// Evaluated corpus revision string.
    pub corpus_revision: String,
    /// Equal-budget ablation arm name (e.g. `auto`, `bm25f`, `no_nav_credit`).
    pub arm: String,
    /// Evaluated split (`dev` or `held_out`).
    pub split: EvalSplit,
    /// Engine version vector.
    pub versions: VersionVector,
    /// Overall metrics pooled across the evaluated split.
    pub overall: FamilyMetrics,
    /// Per-family breakdown keyed by `EvalFamily` string.
    pub by_family: BTreeMap<String, FamilyMetrics>,
    /// Total evaluation runtime in milliseconds.
    pub elapsed_ms: u64,
}
