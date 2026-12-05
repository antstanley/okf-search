//! Clap CLI argument structures and value-enum mappings for `okf-search`.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use okf_search::{
    AnalysisMode, ContentStaleness, DeclaredTrustTier, DetailLevel, DiagnosticSeverity, EntityKind,
    FieldNormalization, FieldRole, FreshnessMode, LookupBy, RankingStrategy, RelationContext,
    RelationKind, SearchGranularity, SearchIntent, SnapshotCompression, TargetState,
    TraversalDirection,
};

use crate::render::OutputFormat;

/// Local OKF v0.2 knowledge search CLI.
#[allow(clippy::struct_excessive_bools)] // Mirrors the global CLI boolean flags in 05-rust-library-and-cli.md.
#[derive(Debug, Parser)]
#[command(name = "okf-search", version, about = "OKF v0.2 knowledge search CLI")]
pub(crate) struct Cli {
    /// Register a named bundle root as `KEY=DIR` (repeatable).
    #[arg(long = "bundle", value_name = "KEY=DIR")]
    pub bundles: Vec<String>,

    /// Shorthand registering one bundle with key `default` when `--bundle` is absent.
    #[arg(long, value_name = "DIR", global = true)]
    pub root: Option<PathBuf>,

    /// Native generation store directory.
    #[arg(long, value_name = "DIR", global = true)]
    pub store: Option<PathBuf>,

    /// Operate directly on a portable `OSNP` snapshot file instead of a native store.
    #[arg(long, value_name = "FILE", global = true)]
    pub snapshot: Option<PathBuf>,

    /// Consumer-side bundle registration and admission config file.
    #[arg(long, value_name = "FILE", global = true)]
    pub config: Option<PathBuf>,

    /// Output format (`text` or `json`).
    #[arg(long, value_enum)]
    pub format: Option<CliFormat>,

    /// Shorthand for `--format json`.
    #[arg(long, global = true)]
    pub json: bool,

    /// Index freshness verification mode.
    #[arg(long, value_enum, global = true)]
    pub freshness: Option<CliFreshness>,

    /// Pin RFC 3339 evaluation instant for `stale_after` staleness checks.
    #[arg(long, value_name = "RFC3339", global = true)]
    pub as_of: Option<String>,

    /// Return exit code 3 if live freshness inspection detects drift.
    #[arg(long, global = true)]
    pub fail_if_stale: bool,

    /// Refuse any store creation, compaction, or mutation.
    #[arg(long, global = true)]
    pub read_only: bool,

    /// Include absolute host bundle roots instead of redacting them.
    #[arg(long, global = true)]
    pub show_host_paths: bool,

    /// Suppress informational diagnostics on stderr.
    #[arg(long, global = true)]
    pub quiet: bool,

    /// Enable verbose diagnostics on stderr.
    #[arg(short = 'v', long, global = true)]
    pub verbose: bool,

    /// Subcommand to execute.
    #[command(subcommand)]
    pub command: Command,
}

impl Cli {
    /// Resolves effective `OutputFormat` from `--json` and `--format`.
    #[must_use]
    pub(crate) const fn output_format(&self) -> OutputFormat {
        if self.json {
            return OutputFormat::Json;
        }
        match self.format {
            Some(CliFormat::Json) => OutputFormat::Json,
            Some(CliFormat::Text) | None => OutputFormat::Text,
        }
    }
}

/// Top-level CLI subcommands mirroring `okf-search`.
#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Bootstrap `.okf-search/config.toml` and store directory without modifying bundle files.
    Init,
    /// Full clean rebuild of all registered bundles.
    Index,
    /// Incremental proportional reconcile of all registered bundles.
    Sync,
    /// Insert or update one document directly in the store or `--snapshot`.
    Upsert(UpsertArgs),
    /// Remove one document directly from the store or `--snapshot`.
    Remove(RemoveArgs),
    /// Export compressed single-file `OSNP` or sharded `OSNM`/`OSNS` snapshot.
    Export(ExportArgs),
    /// Hydrate a native disk store from a single `.osnp` file or sharded `manifest.osnm` dir.
    Import(ImportArgs),
    /// Show generation ID, versions, counts, coverage, and live staleness.
    Status,
    /// List bounded conformance, metadata, and link/citation diagnostics.
    Diagnostics(DiagnosticsArgs),
    /// Exact or prefix entity navigation with zero conceptual fallback.
    Lookup(LookupArgs),
    /// Ranked, positional (`phrase`/`near`), or literal search.
    Search(SearchArgs),
    /// Directed authored graph traversal from an anchor entity.
    Relations(RelationsArgs),
    /// Hash-verified verbatim source slice by `EntityId`, `BUNDLE:PATH`, or explicit flags.
    Read(ReadArgs),
}

/// Arguments for `okf-search upsert`.
#[derive(Debug, Args)]
pub(crate) struct UpsertArgs {
    /// Target registered bundle key.
    #[arg(long = "bundle", alias = "bundle-key")]
    pub bundle_key: String,
    /// Normalized bundle-relative path.
    #[arg(long)]
    pub path: String,
    /// Read UTF-8 content from file path.
    #[arg(long, conflicts_with = "stdin")]
    pub file: Option<PathBuf>,
    /// Read UTF-8 content from standard input.
    #[arg(long, conflicts_with = "file")]
    pub stdin: bool,
}

/// Arguments for `okf-search remove`.
#[derive(Debug, Args)]
pub(crate) struct RemoveArgs {
    /// Target registered bundle key.
    #[arg(long = "bundle", alias = "bundle-key")]
    pub bundle_key: String,
    /// Normalized bundle-relative path to remove.
    #[arg(long)]
    pub path: String,
}

/// Arguments for `okf-search export`.
#[derive(Debug, Args)]
pub(crate) struct ExportArgs {
    /// Destination file (`single`) or directory (`sharded`).
    #[arg(long, short = 'o')]
    pub output: PathBuf,
    /// Export packaging format (`single` or `sharded`).
    #[arg(long = "format", alias = "export-format", value_enum, default_value_t = ExportFormat::Single)]
    pub export_format: ExportFormat,
    /// Pure-Rust compression codec (`deflate`, `lz4`, or `none`).
    #[arg(long, value_enum, default_value_t = CliCompression::Deflate)]
    pub compression: CliCompression,
    /// Include raw UTF-8 source text inside exported snapshot (default).
    #[arg(long, conflicts_with = "no_source")]
    pub include_source: bool,
    /// Omit raw UTF-8 source text from exported snapshot.
    #[arg(long, conflicts_with = "include_source")]
    pub no_source: bool,
    /// Target raw uncompressed bytes per shard (sharded exports only).
    #[arg(long)]
    pub target_shard_bytes: Option<u64>,
}

/// Arguments for `okf-search import`.
#[derive(Debug, Args)]
pub(crate) struct ImportArgs {
    /// Source `.osnp` snapshot file or sharded directory containing `manifest.osnm`.
    #[arg(long, short = 'i')]
    pub input: PathBuf,
}

/// Arguments for `okf-search diagnostics`.
#[derive(Debug, Args)]
pub(crate) struct DiagnosticsArgs {
    /// Restrict diagnostics to specific bundle keys.
    #[arg(long = "filter-bundle")]
    pub bundle_keys: Vec<String>,
    /// Restrict diagnostics to specific severities.
    #[arg(long = "severity", value_enum)]
    pub severities: Vec<CliSeverity>,
    /// Restrict diagnostics to specific diagnostic codes.
    #[arg(long = "code")]
    pub codes: Vec<String>,
    /// Maximum diagnostics returned (`1..=1000`).
    #[arg(long)]
    pub limit: Option<u32>,
}

/// Shared structured filter flags across `lookup`, `search`, and `relations`.
#[derive(Debug, Args, Default)]
pub(crate) struct FilterArgs {
    /// Restrict to specific bundle keys.
    #[arg(long = "filter-bundle")]
    pub bundle_keys: Vec<String>,
    /// Anchored POSIX glob over `relative_path`.
    #[arg(long)]
    pub path_glob: Option<String>,
    /// Restrict to specific entity kinds.
    #[arg(long = "entity-kind", value_enum)]
    pub entity_kinds: Vec<CliEntityKind>,
    /// Restrict to specific frontmatter `type` values.
    #[arg(long = "type")]
    pub concept_types: Vec<String>,
    /// Exact match on frontmatter `resource`.
    #[arg(long)]
    pub resource: Option<String>,
    /// Match concepts carrying at least one specified tag.
    #[arg(long = "tag")]
    pub tags_any: Vec<String>,
    /// Match concepts carrying every specified tag.
    #[arg(long = "tag-all")]
    pub tags_all: Vec<String>,
    /// Restrict to specific lifecycle statuses.
    #[arg(long = "status")]
    pub lifecycle_statuses: Vec<String>,
    /// Restrict to specific declared trust tiers.
    #[arg(long = "trust-tier", value_enum)]
    pub trust_tiers: Vec<CliTrustTier>,
    /// Restrict by `trust.verification_metadata_valid` (`true` or `false`).
    #[arg(long)]
    pub verification_valid: Option<bool>,
    /// Restrict to specific evaluated content staleness states.
    #[arg(long = "staleness", value_enum)]
    pub staleness: Vec<CliStaleness>,
}

/// Arguments for `okf-search lookup`.
#[derive(Debug, Args)]
pub(crate) struct LookupArgs {
    /// Exact or prefix value to look up.
    pub value: String,
    /// Lookup key strategy (`id`, `key`, `path`, `title`, `resource`, `prefix`).
    #[arg(long, value_enum, default_value_t = CliLookupBy::Title)]
    pub by: CliLookupBy,
    /// Maximum matches returned (`1..=500`).
    #[arg(long)]
    pub limit: Option<u32>,
    /// Structured eligibility filters.
    #[command(flatten)]
    pub filters: FilterArgs,
}

/// Arguments for `okf-search search`.
#[derive(Debug, Args)]
pub(crate) struct SearchArgs {
    /// Search query string.
    pub query: String,
    /// Execution intent (`auto`, `terms`, `phrase`, `near`, `literal`).
    #[arg(long, value_enum)]
    pub intent: Option<CliIntent>,
    /// Grouping granularity (`concept`, `section`).
    #[arg(long, value_enum)]
    pub granularity: Option<CliGranularity>,
    /// Evidence detail richness (`compact` default in CLI; `evidence` for multi-region).
    #[arg(long, value_enum, default_value_t = CliDetail::Compact)]
    pub detail: CliDetail,
    /// Analysis mode (`split` or `identifiers`).
    #[arg(long, value_enum)]
    pub analysis: Option<CliAnalysis>,
    /// Ranking strategy (`auto`, `fusion`, `metadata`, `body`).
    #[arg(long, value_enum)]
    pub ranking: Option<CliRanking>,
    /// Field normalization (`combined`, `bm25f`).
    #[arg(long, value_enum)]
    pub normalization: Option<CliNormalization>,
    /// Disable explicit `index.md` navigation credit.
    #[arg(long)]
    pub no_navigation_credit: bool,
    /// Optional relation neighbor enrichment (`none`, `links`, `citations`, `both`).
    #[arg(long, value_enum)]
    pub relation_context: Option<CliRelationContext>,
    /// Attach retrieval plan explanation.
    #[arg(long)]
    pub explain: bool,
    /// Case-insensitive `literal` matching.
    #[arg(long)]
    pub ignore_case: bool,
    /// Intervening token gap for `phrase`.
    #[arg(long)]
    pub phrase_gap: Option<u32>,
    /// Inclusive window for `near`.
    #[arg(long)]
    pub near_window: Option<u32>,
    /// Context lines around matched lines (`0..=10`).
    #[arg(long)]
    pub context_lines: Option<u32>,
    /// Result count limit (`1..=500`).
    #[arg(long)]
    pub limit: Option<u32>,
    /// Compact-JSON payload byte cap (`512..=65536`).
    #[arg(long)]
    pub max_bytes: Option<u64>,
    /// Structured eligibility filters.
    #[command(flatten)]
    pub filters: FilterArgs,
}

/// Arguments for `okf-search relations`.
#[derive(Debug, Args)]
pub(crate) struct RelationsArgs {
    /// Anchor opaque `EntityId`.
    pub entity_id: String,
    /// Traversal direction (`out`, `in`, `both`).
    #[arg(long, value_enum)]
    pub direction: Option<CliDirection>,
    /// Edge kinds to traverse (`links_to`, `cites`, `field_ref`, `contains`).
    #[arg(long = "kind", value_enum)]
    pub kinds: Vec<CliRelationKind>,
    /// Frontmatter `field_ref` roles (`computation`, `executor`, `attester`).
    #[arg(long = "field-role", value_enum)]
    pub field_roles: Vec<CliFieldRole>,
    /// Restrict edge target states.
    #[arg(long = "target-state", value_enum)]
    pub target_states: Vec<CliTargetState>,
    /// Traversal hop depth (`1..=4`).
    #[arg(long)]
    pub depth: Option<u32>,
    /// Structured filters on visited neighbor nodes.
    #[command(flatten)]
    pub filters: FilterArgs,
}

/// Arguments for `okf-search read`.
#[derive(Debug, Args)]
pub(crate) struct ReadArgs {
    /// Positional `EntityId` or `<bundle_key>:<relative_path>` shorthand.
    pub target: Option<String>,
    /// Explicit bundle key (handles paths containing `:`).
    #[arg(long = "bundle", alias = "bundle-key")]
    pub bundle_key: Option<String>,
    /// Explicit normalized bundle-relative path.
    #[arg(long)]
    pub path: Option<String>,
    /// Inclusive 1-based line range `START..END` (or single line `N`).
    #[arg(long)]
    pub lines: Option<String>,
    /// Surrounding context lines (`0..=50`).
    #[arg(long = "context")]
    pub context_lines: Option<u32>,
    /// Compact-JSON byte ceiling (`512..=65536`).
    #[arg(long)]
    pub max_bytes: Option<u64>,
}

/// CLI `--format` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliFormat {
    /// Human-readable text.
    Text,
    /// Compact JSON `CliEnvelope`.
    Json,
}

/// CLI `--freshness` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliFreshness {
    /// Stat/mtime/membership check.
    Metadata,
    /// Full BLAKE3 live content hash verification.
    Content,
    /// Skip live checks.
    Unchecked,
}

impl From<CliFreshness> for FreshnessMode {
    fn from(value: CliFreshness) -> Self {
        match value {
            CliFreshness::Metadata => Self::Metadata,
            CliFreshness::Content => Self::Content,
            CliFreshness::Unchecked => Self::Unchecked,
        }
    }
}

/// CLI export format values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ExportFormat {
    /// Single-file `OSNP` snapshot.
    Single,
    /// Sharded `OSNM`/`OSNS` directory.
    Sharded,
}

/// CLI compression codec values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliCompression {
    /// Pure-Rust RFC 1951 deflate.
    Deflate,
    /// Pure-Rust LZ4 block.
    Lz4,
    /// Uncompressed raw sections.
    None,
}

impl From<CliCompression> for SnapshotCompression {
    fn from(value: CliCompression) -> Self {
        match value {
            CliCompression::Deflate => Self::Deflate,
            CliCompression::Lz4 => Self::Lz4,
            CliCompression::None => Self::None,
        }
    }
}

/// CLI `--severity` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliSeverity {
    /// Error diagnostic.
    Error,
    /// Warning diagnostic.
    Warning,
    /// Info diagnostic.
    Info,
}

impl From<CliSeverity> for DiagnosticSeverity {
    fn from(value: CliSeverity) -> Self {
        match value {
            CliSeverity::Error => Self::Error,
            CliSeverity::Warning => Self::Warning,
            CliSeverity::Info => Self::Info,
        }
    }
}

/// CLI `lookup --by` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliLookupBy {
    /// Opaque `EntityId`.
    #[value(name = "id", alias = "entity_id")]
    Id,
    /// OKF `concept_key`.
    #[value(name = "key", alias = "concept_key")]
    Key,
    /// Normalized `relative_path`.
    Path,
    /// Exact title.
    Title,
    /// Exact frontmatter `resource`.
    Resource,
    /// Ordered title/key prefix.
    #[value(name = "prefix", alias = "title_prefix")]
    Prefix,
}

impl From<CliLookupBy> for LookupBy {
    fn from(value: CliLookupBy) -> Self {
        match value {
            CliLookupBy::Id => Self::EntityId,
            CliLookupBy::Key => Self::ConceptKey,
            CliLookupBy::Path => Self::Path,
            CliLookupBy::Title => Self::Title,
            CliLookupBy::Resource => Self::Resource,
            CliLookupBy::Prefix => Self::TitlePrefix,
        }
    }
}

/// CLI `search --intent` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliIntent {
    /// Automatic planner routing.
    Auto,
    /// Metadata/body inverted terms.
    Terms,
    /// Ordered whole-lexeme phrase.
    Phrase,
    /// Unordered token window proximity.
    Near,
    /// Exact raw substring scan.
    Literal,
}

impl From<CliIntent> for SearchIntent {
    fn from(value: CliIntent) -> Self {
        match value {
            CliIntent::Auto => Self::Auto,
            CliIntent::Terms => Self::Terms,
            CliIntent::Phrase => Self::Phrase,
            CliIntent::Near => Self::Near,
            CliIntent::Literal => Self::Literal,
        }
    }
}

/// CLI `search --granularity` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliGranularity {
    /// Concept grouping.
    Concept,
    /// Individual sections.
    Section,
}

impl From<CliGranularity> for SearchGranularity {
    fn from(value: CliGranularity) -> Self {
        match value {
            CliGranularity::Concept => Self::Concept,
            CliGranularity::Section => Self::Section,
        }
    }
}

/// CLI `search --detail` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliDetail {
    /// Compact primary excerpt (CLI default).
    Compact,
    /// Multi-region evidence.
    Evidence,
}

impl From<CliDetail> for DetailLevel {
    fn from(value: CliDetail) -> Self {
        match value {
            CliDetail::Compact => Self::Compact,
            CliDetail::Evidence => Self::Evidence,
        }
    }
}

/// CLI `search --relation-context` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliRelationContext {
    /// Disabled.
    None,
    /// Enrich with `links_to`.
    Links,
    /// Enrich with `cites`.
    Citations,
    /// Enrich with both.
    Both,
}

impl From<CliRelationContext> for RelationContext {
    fn from(value: CliRelationContext) -> Self {
        match value {
            CliRelationContext::None => Self::None,
            CliRelationContext::Links => Self::Links,
            CliRelationContext::Citations => Self::Citations,
            CliRelationContext::Both => Self::Both,
        }
    }
}

/// CLI `relations --direction` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliDirection {
    /// Outgoing edges.
    Out,
    /// Incoming edges.
    In,
    /// Both directions.
    Both,
}

impl From<CliDirection> for TraversalDirection {
    fn from(value: CliDirection) -> Self {
        match value {
            CliDirection::Out => Self::Out,
            CliDirection::In => Self::In,
            CliDirection::Both => Self::Both,
        }
    }
}

/// CLI `--kind` relation values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliRelationKind {
    /// Markdown links.
    #[value(name = "links_to")]
    LinksTo,
    /// Footnote citations.
    Cites,
    /// Frontmatter path references.
    #[value(name = "field_ref")]
    FieldRef,
    /// Section containment.
    Contains,
}

impl From<CliRelationKind> for RelationKind {
    fn from(value: CliRelationKind) -> Self {
        match value {
            CliRelationKind::LinksTo => Self::LinksTo,
            CliRelationKind::Cites => Self::Cites,
            CliRelationKind::FieldRef => Self::FieldRef,
            CliRelationKind::Contains => Self::Contains,
        }
    }
}

/// CLI `--field-role` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliFieldRole {
    /// `computation` field.
    Computation,
    /// `executor` field.
    Executor,
    /// `attester` field.
    Attester,
    /// `sources[].resource` field.
    #[value(name = "source_resource")]
    SourceResource,
}

impl From<CliFieldRole> for FieldRole {
    fn from(value: CliFieldRole) -> Self {
        match value {
            CliFieldRole::Computation => Self::Computation,
            CliFieldRole::Executor => Self::Executor,
            CliFieldRole::Attester => Self::Attester,
            CliFieldRole::SourceResource => Self::SourceResource,
        }
    }
}

/// CLI `search --analysis` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliAnalysis {
    /// Split identifiers and lowercase terms.
    Split,
    /// Preserve whole lexemes.
    Identifiers,
}

impl From<CliAnalysis> for AnalysisMode {
    fn from(value: CliAnalysis) -> Self {
        match value {
            CliAnalysis::Split => Self::Split,
            CliAnalysis::Identifiers => Self::Identifiers,
        }
    }
}

/// CLI `search --ranking` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliRanking {
    /// Automatic planner strategy.
    Auto,
    /// Metadata + body fusion.
    Fusion,
    /// Metadata channel only.
    Metadata,
    /// Body channel only.
    Body,
}

impl From<CliRanking> for RankingStrategy {
    fn from(value: CliRanking) -> Self {
        match value {
            CliRanking::Auto => Self::Auto,
            CliRanking::Fusion => Self::Fusion,
            CliRanking::Metadata => Self::Metadata,
            CliRanking::Body => Self::Body,
        }
    }
}

/// CLI `search --normalization` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliNormalization {
    /// Combined per-field scoring.
    Combined,
    /// Cross-field BM25F normalization.
    Bm25f,
}

impl From<CliNormalization> for FieldNormalization {
    fn from(value: CliNormalization) -> Self {
        match value {
            CliNormalization::Combined => Self::Combined,
            CliNormalization::Bm25f => Self::Bm25f,
        }
    }
}

/// CLI `--target-state` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliTargetState {
    /// Resolved local entity.
    Resolved,
    /// Directory listing.
    Directory,
    /// Missing local target.
    Missing,
    /// Excluded by admission policy.
    Excluded,
    /// Outside bundle root.
    #[value(name = "outside_bundle")]
    OutsideBundle,
    /// Ambiguous target collision.
    Ambiguous,
    /// External URI or non-local resource.
    External,
    /// Unsupported path syntax.
    Unsupported,
}

impl From<CliTargetState> for TargetState {
    fn from(value: CliTargetState) -> Self {
        match value {
            CliTargetState::Resolved => Self::Resolved,
            CliTargetState::Directory => Self::Directory,
            CliTargetState::Missing => Self::Missing,
            CliTargetState::Excluded => Self::Excluded,
            CliTargetState::OutsideBundle => Self::OutsideBundle,
            CliTargetState::Ambiguous => Self::Ambiguous,
            CliTargetState::External => Self::External,
            CliTargetState::Unsupported => Self::Unsupported,
        }
    }
}

/// CLI `--entity-kind` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliEntityKind {
    /// Concept.
    Concept,
    /// Section.
    Section,
    /// Index.
    Index,
    /// Log.
    Log,
    /// Non-conformant.
    #[value(name = "non_conformant")]
    NonConformant,
    /// Artifact.
    Artifact,
}

impl From<CliEntityKind> for EntityKind {
    fn from(value: CliEntityKind) -> Self {
        match value {
            CliEntityKind::Concept => Self::Concept,
            CliEntityKind::Section => Self::Section,
            CliEntityKind::Index => Self::Index,
            CliEntityKind::Log => Self::Log,
            CliEntityKind::NonConformant => Self::NonConformant,
            CliEntityKind::Artifact => Self::Artifact,
        }
    }
}

/// CLI `--trust-tier` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliTrustTier {
    /// Unverified.
    Unverified,
    /// Human reviewed.
    #[value(name = "human_reviewed")]
    HumanReviewed,
    /// Machine confirmed.
    #[value(name = "machine_confirmed")]
    MachineConfirmed,
    /// Invalid verification metadata.
    Invalid,
}

impl From<CliTrustTier> for DeclaredTrustTier {
    fn from(value: CliTrustTier) -> Self {
        match value {
            CliTrustTier::Unverified => Self::Unverified,
            CliTrustTier::HumanReviewed => Self::HumanReviewed,
            CliTrustTier::MachineConfirmed => Self::MachineConfirmed,
            CliTrustTier::Invalid => Self::Invalid,
        }
    }
}

/// CLI `--staleness` values.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliStaleness {
    /// No `stale_after`.
    None,
    /// Fresh.
    Fresh,
    /// Stale.
    Stale,
    /// Unknown/unparseable `stale_after`.
    Unknown,
}

impl From<CliStaleness> for ContentStaleness {
    fn from(value: CliStaleness) -> Self {
        match value {
            CliStaleness::None => Self::None,
            CliStaleness::Fresh => Self::Fresh,
            CliStaleness::Stale => Self::Stale,
            CliStaleness::Unknown => Self::Unknown,
        }
    }
}
