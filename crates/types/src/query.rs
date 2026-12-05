//! Query requests, structured filters, ranking options, evidence envelopes, and CLI wrappers.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::entity::{
    BundleRegistration, ContentStaleness, Coverage, DeclaredTrustTier, Diagnostic,
    DiagnosticSeverity, DocumentKind, FieldRole, IndexGeneration, LifecycleSummary,
    ReferenceOccurrence, RelationEdge, RelationKind, SourceDeclaration, TargetState, TrustSummary,
    VersionVector,
};
use crate::ids::{BundleKey, ContentHash, EntityId, GenerationId, RelativePath};
use crate::mutation::{ShardLoadState, SyncReport};
use crate::span::{LineSpan, SourceSpan};
use crate::timestamp::Timestamp;
use crate::truncation::{CountPrecision, Truncation};

/// Index freshness inspection mode for queries and `status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreshnessMode {
    /// Inspect bundle membership, file sizes, mtimes, and version headers.
    #[default]
    Metadata,
    /// Additionally verify live file bytes against BLAKE3 hashes.
    Content,
    /// Skip live filesystem checks (default for in-memory, WASM, and snapshot indexes).
    Unchecked,
}

/// Source verification status recorded for each file referenced by a response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceVerification {
    /// Source file bytes were not read for this response.
    NotRead,
    /// Captured bytes matched `DocumentRecord.source_hash` via BLAKE3.
    Verified,
    /// Live bytes did not match `DocumentRecord.source_hash`; excerpts withheld.
    Mismatch,
    /// Source bytes could not be read (deleted, missing provider, or unloaded shard).
    Unavailable,
    /// Live file contained NUL bytes indicating binary content.
    Binary,
    /// Live file contained invalid UTF-8 bytes.
    InvalidEncoding,
    /// Request source-read budget fired before reading this file.
    BudgetExceeded,
}

/// Per-document source verification record included in `ResultContext.source_identities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceIdentity {
    /// Owning bundle namespace key.
    pub bundle_key: BundleKey,
    /// Normalized bundle-relative path.
    pub relative_path: RelativePath,
    /// Indexed BLAKE3 hash when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indexed_hash: Option<ContentHash>,
    /// Observed live BLAKE3 hash when read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_hash: Option<ContentHash>,
    /// Verification outcome.
    pub verification: SourceVerification,
}

/// Live filesystem staleness summary attached to every `ResultContext`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StalenessReport {
    /// Total changed, added, or deleted files observed.
    pub changed_count: u64,
    /// Bounded list of changed `<bundle_key>:<relative_path>` entries.
    pub changed_paths: Vec<String>,
    /// Count of additional changed paths omitted from `changed_paths`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omitted_changed_paths: Option<u64>,
}

/// Provenance, version, freshness, and shared attribution tables returned by every query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultContext {
    /// Wire JSON schema version (`1`).
    pub schema_version: u32,
    /// Committed generation ID pinned by this query, if indexed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation_id: Option<GenerationId>,
    /// Request-pinned evaluation timestamp used for `stale_after` staleness.
    pub as_of: Timestamp,
    /// Freshness mode executed for this query.
    pub freshness: FreshnessMode,
    /// Component version vector of the queried generation.
    pub versions: VersionVector,
    /// Registered bundles visible in this generation.
    pub bundles: Vec<BundleRegistration>,
    /// Admission coverage report.
    pub coverage: Coverage,
    /// Live staleness report.
    pub staleness: StalenessReport,
    /// Per-document verification identities keyed by `<bundle_key>:<relative_path>`.
    pub source_identities: BTreeMap<String, SourceIdentity>,
    /// Response-local deduplicated `SourceDeclaration` map keyed by `s1`, `s2`, ...
    pub sources_table: BTreeMap<String, SourceDeclaration>,
    /// Progressive shard load status when operating on a sharded snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shard_state: Option<ShardLoadState>,
}

/// Entity kind discriminator shared by `QueryFilters.entity_kinds` and `SearchItem.entity_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    /// OKF `Concept`.
    Concept,
    /// Markdown `Section`.
    Section,
    /// Reserved `index.md` document.
    Index,
    /// Reserved `log.md` document.
    Log,
    /// Non-conformant Markdown document without frontmatter.
    NonConformant,
    /// Non-Markdown local artifact.
    Artifact,
}

impl From<DocumentKind> for EntityKind {
    fn from(kind: DocumentKind) -> Self {
        match kind {
            DocumentKind::Concept => Self::Concept,
            DocumentKind::Index => Self::Index,
            DocumentKind::Log => Self::Log,
            DocumentKind::NonConformant => Self::NonConformant,
            DocumentKind::Artifact => Self::Artifact,
        }
    }
}

/// Uniform structured predicates applied across `lookup`, `search`, and `relations`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryFilters {
    /// Restrict to specific bundle keys.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bundle_keys: Vec<BundleKey>,
    /// Anchored POSIX glob over `relative_path` (`*` does not cross `/`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_glob: Option<String>,
    /// Restrict to specific entity kinds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entity_kinds: Vec<EntityKind>,
    /// Case-sensitive match against frontmatter `type`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub concept_types: Vec<String>,
    /// Exact match against frontmatter `resource`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// Match concepts carrying at least one specified tag.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags_any: Vec<String>,
    /// Match concepts carrying every specified tag.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags_all: Vec<String>,
    /// Exact match against `lifecycle.status` (`stable` when absent).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lifecycle_statuses: Vec<String>,
    /// Match declared trust tiers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trust_tiers: Vec<DeclaredTrustTier>,
    /// Optional match against `trust.verification_metadata_valid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_valid: Option<bool>,
    /// Match evaluated content staleness at `as_of`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub staleness: Vec<ContentStaleness>,
}

/// Key selector for exact or prefix navigation via `lookup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LookupBy {
    /// Exact opaque `EntityId`.
    EntityId,
    /// Exact OKF `concept_key` (relative path without `.md`).
    ConceptKey,
    /// Exact normalized `relative_path`.
    Path,
    /// Exact concept title.
    Title,
    /// Exact frontmatter `resource` string.
    Resource,
    /// Ordered prefix match over titles and concept keys.
    TitlePrefix,
}

/// Request payload for `lookup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LookupRequest {
    /// Lookup key strategy.
    pub by: LookupBy,
    /// Non-empty lookup value (bounded by `QUERY_FIELD_BYTES_MAX`).
    pub value: String,
    /// Optional structured filters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filters: Option<QueryFilters>,
    /// Maximum results (`1..=LOOKUP_RESULTS_LIMIT_MAX`, default 50).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Optional request-pinned `as_of` timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<Timestamp>,
}

/// Query execution intent for `search`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchIntent {
    /// Exact priority lane + multiword/single-token discovery fusion.
    #[default]
    Auto,
    /// Explicit metadata/body inverted-index retrieval.
    Terms,
    /// Ordered whole-lexeme phrase verification over hash-verified source bytes.
    Phrase,
    /// Unordered whole-lexeme proximity window verification over hash-verified source bytes.
    Near,
    /// Exact raw substring scan over complete document bytes including frontmatter.
    Literal,
}

/// Grouping granularity for `search` results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchGranularity {
    /// Group matches by owning concept (counting each concept once).
    #[default]
    Concept,
    /// Return individual matching sections carrying owning concept metadata.
    Section,
}

/// Evidence richness level for `search` results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetailLevel {
    /// Identity, summary metadata, one primary excerpt, and joined sources.
    Compact,
    /// Full multi-region evidence, heading/table/fence context, and optional relations.
    #[default]
    Evidence,
}

/// Token analysis mode for `terms` / `auto` queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisMode {
    /// Split `camelCase`, `snake_case`, and separators into Unicode-lowercased terms.
    #[default]
    Split,
    /// Preserve whole lexemes (Unicode spelling + underscores).
    Identifiers,
}

/// Channel ranking strategy for `terms` queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RankingStrategy {
    /// Automatic fusion of metadata and body rankings.
    #[default]
    Auto,
    /// Explicit rank/score fusion across metadata and body channels.
    Fusion,
    /// Metadata channel only.
    Metadata,
    /// Body `SourceRegion` channel only.
    Body,
}

/// Field length normalization scheme for OKF metadata scoring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldNormalization {
    /// Per-field weighted BM25 combined across fields.
    #[default]
    Combined,
    /// Cross-field BM25F length normalization.
    Bm25f,
}

/// Term-matching quorum rule for `terms` queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TermMatch {
    /// Document matches if any query term matches.
    #[default]
    Any,
    /// Document matches only if every query term matches.
    All,
    /// Document matches if at least `n` distinct query terms match (`1..=QUERY_TERMS_MAX`).
    AtLeast(u32),
}

/// Optional graph neighbor enrichment mode on `search`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationContext {
    /// Disabled (default).
    #[default]
    None,
    /// Enrich with authored `links_to` neighbors.
    Links,
    /// Enrich with authored `cites` neighbors.
    Citations,
    /// Enrich with both `links_to` and `cites` neighbors.
    Both,
}

/// Tuning and explainability flags for `SearchRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchOptions {
    /// Tokenization mode (`split` default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<AnalysisMode>,
    /// Channel ranking strategy (`auto` default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ranking: Option<RankingStrategy>,
    /// Field length normalization (`combined` default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalization: Option<FieldNormalization>,
    /// Term matching quorum (`any` default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub term_match: Option<TermMatch>,
    /// Maximum intervening tokens allowed for `phrase` (`0..=4096`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phrase_gap: Option<u32>,
    /// Inclusive token window for `near` (`1..=4096`, default 8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub near_window: Option<u32>,
    /// Case-insensitive matching for `literal` intent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_case: Option<bool>,
    /// Whether single-link `index.md` / `log.md` lines may credit target concepts (`true` default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub navigation_credit: Option<bool>,
    /// Optional graph enrichment mode (`none` default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relation_context: Option<RelationContext>,
    /// Context lines included around matched lines (`0..=10`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_lines: Option<u32>,
    /// Whether to attach a `RetrievalPlan` explanation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explain: Option<bool>,
}

/// Per-request work and payload bounds validated against hard ceilings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryLimits {
    /// Result count limit (`1..=500`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Compact-JSON payload ceiling in bytes (`512..=65536`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    /// Graph visited-node cap (`1..=100000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_nodes: Option<u32>,
    /// Graph examined-edge cap (`1..=500000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_edges: Option<u32>,
    /// Returned edge cap (`0..=10000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_returned_edges: Option<u32>,
    /// Examined inverted postings cap (`1..=1000000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_postings: Option<u32>,
    /// Source file opens cap (`0..=200000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_source_files: Option<u32>,
    /// Source bytes read cap (`0..=1073741824`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_source_bytes: Option<u64>,
}

/// Request payload for `search`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchRequest {
    /// Non-empty query string (bounded by `QUERY_FIELD_BYTES_MAX`).
    pub query: String,
    /// Query intent (`auto` default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<SearchIntent>,
    /// Result granularity (`concept` default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granularity: Option<SearchGranularity>,
    /// Evidence richness (`evidence` default in library, `compact` in CLI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<DetailLevel>,
    /// Structured filters applied during eligibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filters: Option<QueryFilters>,
    /// Retrieval and explain options.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<SearchOptions>,
    /// Per-request resource caps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<QueryLimits>,
    /// Optional request-pinned `as_of` timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<Timestamp>,
}

impl SearchRequest {
    /// Constructs a minimal `SearchRequest` with all defaults.
    #[must_use]
    pub fn new(query: impl Into<String>) -> Self {
        let query = query.into();
        Self {
            query,
            intent: None,
            granularity: None,
            detail: None,
            filters: None,
            options: None,
            limits: None,
            as_of: None,
        }
    }
}

/// Direction of directed relationship traversal in `relations`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraversalDirection {
    /// Follow outgoing edges from `seed_id`.
    Out,
    /// Follow incoming edges into `seed_id`.
    In,
    /// Follow both outgoing and incoming edges while preserving authored direction on returned edges.
    #[default]
    Both,
}

/// Request payload for `relations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelationsRequest {
    /// Exact opaque `EntityId` to traverse from.
    pub seed_id: EntityId,
    /// Traversal direction (`both` default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<TraversalDirection>,
    /// Restrict edge kinds (`links_to`, `cites`, `field_ref`, `contains`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<RelationKind>,
    /// Restrict `field_ref` roles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub field_roles: Vec<FieldRole>,
    /// Restrict edge target states.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_states: Vec<TargetState>,
    /// Hop depth (`1..=4`, default 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u32>,
    /// Structured filters on visited neighbor nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filters: Option<QueryFilters>,
    /// Graph traversal work and payload caps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<QueryLimits>,
    /// Optional request-pinned `as_of` timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<Timestamp>,
}

/// Target address for a hash-verified `read` operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum ReadTarget {
    /// Exact opaque entity identifier (`con_`, `doc_`, `sec_`, `src_`, `fn_`, `occ_`).
    Entity {
        /// Exact entity ID to read.
        entity_id: EntityId,
    },
    /// Explicit bundle key, normalized relative path, and optional inclusive line range.
    Coordinates {
        /// Owning bundle namespace key.
        bundle_key: BundleKey,
        /// Normalized relative path within the bundle.
        relative_path: RelativePath,
        /// Optional one-based inclusive line span.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lines: Option<LineSpan>,
    },
}

/// Request payload for `read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRequest {
    /// Entity ID or file coordinate range to read.
    pub target: ReadTarget,
    /// Optional extra lines of surrounding context (`0..=50`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_lines: Option<u32>,
    /// Compact-JSON payload ceiling in bytes (`512..=65536`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    /// Optional request-pinned `as_of` timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<Timestamp>,
}

/// Request payload for `status`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusRequest {
    /// Optional freshness check override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freshness: Option<FreshnessMode>,
    /// Optional request-pinned `as_of` timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<Timestamp>,
}

/// Request payload for `diagnostics`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticsRequest {
    /// Restrict diagnostics to specific bundles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bundle_keys: Vec<BundleKey>,
    /// Restrict diagnostics to specific severities.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub severities: Vec<DiagnosticSeverity>,
    /// Restrict diagnostics to specific diagnostic codes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub codes: Vec<String>,
    /// Maximum diagnostics returned (`1..=1000`, default 100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// Retrieval route executed by the query planner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetrievalRoute {
    /// Exact `EntityId` lookup lane.
    ExactId,
    /// Exact `concept_key` lookup lane.
    ExactKey,
    /// Exact title lookup lane.
    ExactTitle,
    /// Title prefix dictionary scan.
    TitlePrefix,
    /// Fielded OKF metadata inverted index.
    Metadata,
    /// `SourceRegion` body inverted index.
    Body,
    /// Single-link `index.md` / `log.md` navigation credit.
    NavigationCredit,
    /// Ordered whole-lexeme phrase verifier.
    Phrase,
    /// Unordered whole-lexeme proximity verifier.
    Near,
    /// Raw byte substring literal scan.
    Literal,
}

/// Explainability summary attached when `SearchOptions.explain == Some(true)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetrievalPlan {
    /// Raw query string.
    pub query: String,
    /// Effective intent after planning.
    pub effective_intent: SearchIntent,
    /// Analyzed query terms or lexemes.
    pub analyzed_terms: Vec<String>,
    /// Ordered routes executed.
    pub routes: Vec<RetrievalRoute>,
    /// Whether navigation credit contributed to candidate scoring.
    pub navigation_credit_applied: bool,
}

/// Semantic role of one delivered source excerpt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExcerptRole {
    /// Highest-utility matched passage for the item.
    Primary,
    /// Additional distant non-overlapping matched passage.
    Complementary,
    /// Matched single-link line inside `index.md` or `log.md` crediting this concept.
    NavigationEntry,
    /// Direct slice returned by `read`.
    ReadSlice,
}

/// Hash-verified source excerpt with structural context and joined attribution keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Excerpt {
    /// Role of this excerpt.
    pub role: ExcerptRole,
    /// Owning bundle key.
    pub bundle_key: BundleKey,
    /// Normalized bundle-relative path.
    pub relative_path: RelativePath,
    /// Verified BLAKE3 hash of the captured source bytes.
    pub source_hash: ContentHash,
    /// Exact byte and one-based line span of `text`.
    pub span: SourceSpan,
    /// Verbatim UTF-8 slice from the captured document.
    pub text: String,
    /// Enclosing heading ancestry.
    pub heading_ancestry: Vec<String>,
    /// Optional GFM table header text when the excerpt falls inside a table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_header: Option<String>,
    /// Optional code fence info string when the excerpt falls inside a fenced code block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence_info: Option<String>,
    /// Local keys (`s1`, `s2`, ...) referencing `context.sources_table` for claims in `text`.
    pub source_refs: Vec<String>,
    /// `false` if any cited `[^label]` in `text` could not be attached to `sources_table`.
    pub attribution_complete: bool,
}

/// Ranked search hit, lookup result, or graph neighbor node summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchItem {
    /// Opaque entity ID.
    pub entity_id: EntityId,
    /// Entity kind discriminator.
    pub entity_kind: EntityKind,
    /// Owning bundle key.
    pub bundle_key: BundleKey,
    /// Normalized bundle-relative path.
    pub relative_path: RelativePath,
    /// Concept key when the entity is or belongs to a `Concept`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concept_key: Option<String>,
    /// Concept title, section heading, or filename stem.
    pub title: String,
    /// Concept `type` (inherited by sections).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concept_type: Option<String>,
    /// Concept `description` (inherited by sections).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Concept tags (inherited by sections).
    #[serde(default)]
    pub tags: Vec<String>,
    /// Orthogonal trust summary (inherited by sections).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust: Option<TrustSummary>,
    /// Orthogonal lifecycle summary with evaluated staleness (inherited by sections).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<LifecycleSummary>,
    /// `true` when concept-level metadata was inherited onto a `Section` item.
    pub metadata_inherited: bool,
    /// `true` when this item was added via relation enrichment rather than a direct match.
    pub connected: bool,
    /// Combined ranking score when ranked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    /// One-based rank within the metadata channel when matched there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_rank: Option<u32>,
    /// One-based rank within the body channel when matched there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_rank: Option<u32>,
    /// Delivered hash-verified excerpts.
    pub excerpts: Vec<Excerpt>,
    /// Number of additional matching regions omitted by region or byte caps.
    pub omitted_regions: u32,
}

/// Response payload for `lookup`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LookupResult {
    /// Provenance, freshness, and shared attribution context.
    pub context: ResultContext,
    /// `true` when multiple distinct entities matched an exact title/resource lookup.
    pub ambiguous: bool,
    /// Matched items ordered deterministically.
    pub items: Vec<SearchItem>,
    /// Honest total match count.
    pub total_matches: CountPrecision,
    /// Active truncation notices.
    pub truncations: Vec<Truncation>,
}

/// Response payload for `search`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchResult {
    /// Provenance, freshness, and shared attribution context.
    pub context: ResultContext,
    /// Optional explainability plan (`options.explain == Some(true)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<RetrievalPlan>,
    /// Ranked matches (plus optional `connected == true` relation-enriched neighbors).
    pub items: Vec<SearchItem>,
    /// Relation edges returned when `relation_context != none`.
    pub edges: Vec<RelationEdge>,
    /// Honest total match count.
    pub total_matches: CountPrecision,
    /// Active truncation notices.
    pub truncations: Vec<Truncation>,
}

/// Response payload for `relations`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelationsResult {
    /// Provenance, freshness, and shared attribution context.
    pub context: ResultContext,
    /// Seed entity ID from the request.
    pub seed_id: EntityId,
    /// Eligible neighbor nodes visited during traversal.
    pub nodes: Vec<SearchItem>,
    /// Returned authored directed edges.
    pub edges: Vec<RelationEdge>,
    /// Underlying reference occurrences for returned edges (bounded by `OCCURRENCES_WORK_MAX`).
    pub occurrences: Vec<ReferenceOccurrence>,
    /// Active truncation notices.
    pub truncations: Vec<Truncation>,
}

/// Response payload for `read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadResult {
    /// Provenance, freshness, and shared attribution context.
    pub context: ResultContext,
    /// Resolved entity ID when reading an entity or document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<EntityId>,
    /// Delivered hash-verified source slices.
    pub excerpts: Vec<Excerpt>,
    /// Active truncation notices.
    pub truncations: Vec<Truncation>,
}

/// Response payload for `status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusResult {
    /// `true` when at least one committed generation exists.
    pub indexed: bool,
    /// Active committed generation metadata when `indexed == true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<IndexGeneration>,
    /// Provenance, freshness, and staleness context.
    pub context: ResultContext,
}

/// Response payload for `diagnostics`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticsResult {
    /// Provenance, freshness, and shared attribution context.
    pub context: ResultContext,
    /// Filtered diagnostic records up to `limit`.
    pub diagnostics: Vec<Diagnostic>,
    /// Honest total matching diagnostic count.
    pub total_diagnostics: CountPrecision,
    /// Active truncation notices.
    pub truncations: Vec<Truncation>,
}

/// Polymorphic result payload wrapped inside `CliEnvelope`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CliResultPayload {
    /// `lookup` result.
    Lookup(Box<LookupResult>),
    /// `search` result.
    Search(Box<SearchResult>),
    /// `relations` result.
    Relations(Box<RelationsResult>),
    /// `read` result.
    Read(Box<ReadResult>),
    /// `status` result.
    Status(Box<StatusResult>),
    /// `diagnostics` result.
    Diagnostics(Box<DiagnosticsResult>),
    /// `index`, `sync`, `upsert`, `remove`, or `import` report.
    Sync(Box<SyncReport>),
}

/// Top-level compact JSON output emitted on stdout by `okf-search --json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CliEnvelope {
    /// Wire JSON schema version (`1`).
    pub schema_version: u32,
    /// Executed subcommand name (`search`, `lookup`, `status`, etc.).
    pub command: String,
    /// Structured representation of the normalized CLI request parameters.
    pub request: Map<String, Value>,
    /// Command result payload.
    pub result: CliResultPayload,
}
