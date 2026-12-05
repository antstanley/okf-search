//! Driven port traits (`DocumentParser`, `SourceProvider`, `IndexStore`, `IndexSnapshot`, `Clock`)
//! and shared domain transfer records inside `okf-search-core`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use okf_search_types::{
    AdmissionPolicy, BundleKey, BundleRegistration, ComputationMetadata, Concept, ContentHash,
    Coverage, Diagnostic, DocumentId, DocumentKey, DocumentKind, DocumentRecord, EntityId,
    FieldRole, FootnoteDefinition, Frontmatter, GenerationId, IndexGeneration, LifecycleSummary,
    OccurrenceKind, ReferenceOccurrence, RelationEdge, RelativePath, Section, ShardLoadState,
    SourceDeclaration, SourceRegion, SourceSpan, StoreCounts, Timestamp, Truncation,
    TruncationKind, TrustSummary, VersionVector, limits,
};
use serde::{Deserialize, Serialize};

use crate::body_index::BodyIndex;
use crate::dependencies::{DependencyRecord, ReverseDependencyIndex};
use crate::error::{CoreError, ParseError};
use crate::metadata_index::MetadataIndex;

/// Input passed across the `DocumentParser` port boundary.
#[derive(Debug, Clone, Copy)]
pub struct ParseInput<'a> {
    /// Owning bundle namespace key.
    pub bundle_key: &'a BundleKey,
    /// Normalized bundle-relative path.
    pub relative_path: &'a RelativePath,
    /// Valid UTF-8 document text.
    pub text: &'a str,
    /// BLAKE3 hash of the exact bytes of `text`.
    pub source_hash: &'a ContentHash,
    /// `true` iff this document is `<bundle_root>/index.md`.
    pub is_bundle_root: bool,
    /// Whether `stale_after` accepts date-only / naive UTC timestamps with a diagnostic.
    pub lenient_dates: bool,
}

/// Hard parser safety limits enforced by `DocumentParser` implementations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseLimits {
    /// Maximum OKF-YAML nesting depth.
    pub frontmatter_depth_max: usize,
    /// Maximum `MetadataValue` nodes retained per frontmatter block.
    pub frontmatter_values_max: usize,
    /// Maximum YAML alias expansions permitted per document.
    pub frontmatter_alias_expansions_max: usize,
    /// Maximum authored links extracted from this document.
    pub links_per_document_max: u32,
    /// Maximum diagnostics retained per document.
    pub diagnostics_per_document_max: usize,
}

impl Default for ParseLimits {
    fn default() -> Self {
        Self {
            frontmatter_depth_max: limits::FRONTMATTER_DEPTH_MAX,
            frontmatter_values_max: limits::FRONTMATTER_VALUES_MAX,
            frontmatter_alias_expansions_max: limits::FRONTMATTER_ALIAS_EXPANSIONS_MAX,
            links_per_document_max: limits::LINKS_PER_DOCUMENT_DEFAULT_MAX,
            diagnostics_per_document_max: limits::DIAGNOSTICS_PER_DOCUMENT_MAX,
        }
    }
}

/// Raw Markdown heading parsed before section ID generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedHeading {
    /// Heading depth (`1..=6`).
    pub level: u8,
    /// Rendered inline heading text.
    pub text: String,
    /// Heading line(s) span.
    pub heading_span: SourceSpan,
    /// Full section span through last owned child.
    pub section_span: SourceSpan,
}

/// Raw Markdown link or image extracted from body or footnote definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedLink {
    /// Exact span of the link/image syntax.
    pub span: SourceSpan,
    /// Raw destination text decoded once from Markdown escapes/entities.
    pub raw_destination: String,
    /// Optional owning footnote label when authored inside a footnote definition.
    pub in_footnote_label: Option<String>,
}

/// Raw `[^label]` footnote citation reference extracted from the body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedFootnoteRef {
    /// Exact span of the footnote reference.
    pub span: SourceSpan,
    /// Authored case-sensitive label without `[^` and `]`.
    pub label: String,
}

/// Raw `[^label]: ...` footnote definition extracted from the body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedFootnoteDef {
    /// Exact span covering the footnote definition.
    pub span: SourceSpan,
    /// Authored label.
    pub label: String,
    /// Zero-based duplicate ordinal for repeated labels in the same document.
    pub duplicate_ordinal: u32,
}

/// Raw frontmatter `sources[]` declaration extracted by the parser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedSourceDecl {
    /// Authored `sources[].id` if present.
    pub source_id: Option<String>,
    /// Zero-based position in `sources[]`.
    pub declaration_ordinal: u32,
    /// `true` if another entry in the same document shares `source_id`.
    pub duplicate_id: bool,
    /// Raw authored `resource` string.
    pub resource: String,
    /// Optional title.
    pub title: Option<String>,
    /// Optional author.
    pub author: Option<String>,
    /// Parsed non-negative usage count.
    pub usage_count: Option<u64>,
    /// Raw string when `usage_count` was non-integer.
    pub usage_count_raw: Option<String>,
    /// Optional `modified_at` / `last_modified`.
    pub modified_at: Option<String>,
    /// Optional `usage_window`.
    pub usage_window: Option<String>,
    /// Exact source span of the entry.
    pub span: SourceSpan,
}

/// Path-valued frontmatter field reference (`computation`, `executor`, `attester`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedFieldRef {
    /// Frontmatter field role.
    pub field_role: FieldRole,
    /// Raw authored path/value string.
    pub raw_value: String,
    /// Exact span of the field value.
    pub span: SourceSpan,
}

/// GFM table structural region detected by the Markdown parser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedTable {
    /// Full span of the table block.
    pub span: SourceSpan,
    /// Span of the table header row(s).
    pub header_span: SourceSpan,
}

/// Fenced or indented code block structural region detected by the Markdown parser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedCodeBlock {
    /// Full span of the code block.
    pub span: SourceSpan,
    /// Fence info string (e.g. `sql`, `rust`), if fenced and non-empty.
    pub fence_info: Option<String>,
}

/// Single-pass parsed representation returned across the `DocumentParser` port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedDocument {
    /// OKF §3.1 document classification.
    pub kind: DocumentKind,
    /// Total UTF-8 byte length of the parsed input.
    pub byte_len: u64,
    /// Total display line count (one-based, 0 for empty input).
    pub line_count: u32,
    /// Byte offset where the Markdown body begins (after closing `---` line).
    pub body_byte_start: u64,
    /// Parsed frontmatter block when present.
    pub frontmatter: Option<Frontmatter>,
    /// `okf_version` declared on root `index.md`, if present.
    pub okf_version: Option<String>,
    /// Concept title (authored non-empty `title`, or filename stem fallback).
    pub title: String,
    /// Optional frontmatter `type`.
    pub concept_type: Option<String>,
    /// Optional frontmatter `description`.
    pub description: Option<String>,
    /// Optional frontmatter `resource`.
    pub resource: Option<String>,
    /// Ordered deduplicated tags.
    pub tags: Vec<String>,
    /// Interpreted trust summary.
    pub trust: TrustSummary,
    /// Interpreted lifecycle summary.
    pub lifecycle: LifecycleSummary,
    /// Optional passive computation contract metadata.
    pub computation: Option<ComputationMetadata>,
    /// Parsed headings in source order.
    pub headings: Vec<ParsedHeading>,
    /// Parsed Markdown links and images.
    pub links: Vec<ParsedLink>,
    /// Parsed body `[^label]` footnote citation references.
    pub footnote_refs: Vec<ParsedFootnoteRef>,
    /// Parsed Markdown footnote definitions.
    pub footnote_defs: Vec<ParsedFootnoteDef>,
    /// Parsed `sources[]` declarations.
    pub source_decls: Vec<ParsedSourceDecl>,
    /// Parsed path-valued frontmatter field references.
    pub field_refs: Vec<ParsedFieldRef>,
    /// Parsed GFM tables for region context.
    pub tables: Vec<ParsedTable>,
    /// Parsed code blocks for region context.
    pub code_blocks: Vec<ParsedCodeBlock>,
    /// Legacy `# Citations` bullet items (OKF §13.1), if present.
    pub legacy_citations: Option<Vec<String>>,
    /// Conformance and syntax diagnostics emitted during parsing.
    pub diagnostics: Vec<Diagnostic>,
}

/// Driven parser port implemented by `okf-search-parser`.
pub trait DocumentParser: Send + Sync {
    /// Returns the parser extraction version recorded in `VersionVector`.
    fn parser_version(&self) -> u32;

    /// Parses one UTF-8 OKF Markdown document into a bounded `ParsedDocument`.
    fn parse(
        &self,
        input: &ParseInput<'_>,
        limits: &ParseLimits,
    ) -> Result<ParsedDocument, ParseError>;
}

/// File metadata snapshot returned by `SourceProvider::stat_file` and bundle enumeration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStat {
    /// File byte size.
    pub byte_len: u64,
    /// Optional last-modified UTC timestamp (`mtime`).
    pub modified_at: Option<Timestamp>,
    /// Whether this entry is a Markdown candidate vs non-Markdown artifact.
    pub is_markdown: bool,
}

/// One admitted entry discovered by `SourceProvider::enumerate_bundle`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumeratedFile {
    /// Normalized bundle-relative path.
    pub relative_path: RelativePath,
    /// Observed file metadata.
    pub stat: FileStat,
}

/// Complete result of enumerating one registered bundle.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EnumeratedBundle {
    /// Admitted Markdown and non-Markdown artifact entries sorted deterministically.
    pub files: Vec<EnumeratedFile>,
    /// Bundle-relative paths explicitly excluded by admission policy (for `TargetState::Excluded`).
    pub excluded_paths: BTreeSet<String>,
    /// Admission coverage counters observed during enumeration.
    pub coverage: Coverage,
    /// Explicit truncation notices if `CORPUS_FILES_MAX` or `CORPUS_WALK_ENTRIES_MAX` fired.
    pub truncations: Vec<Truncation>,
    /// Whether the directory walk itself was cut short by `CORPUS_WALK_ENTRIES_MAX` or `CORPUS_FILES_MAX`.
    pub walk_truncated: bool,
}

/// Bounded read result from `SourceProvider::read_bytes_bounded`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceRead {
    /// File was read cleanly within `max_bytes`.
    Bytes {
        /// Raw bytes of the file.
        bytes: Vec<u8>,
        /// Stat snapshot observed when reading.
        stat: FileStat,
    },
    /// File exceeded `max_bytes`.
    Oversized {
        /// Observed byte length.
        byte_len: u64,
    },
    /// File does not exist.
    NotFound,
    /// Per-operation source file or byte work budget was exhausted before reading this file.
    BudgetExceeded,
}

/// Configurable per-operation work ceilings passed into `WorkBudget`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkLimits {
    /// Maximum visible walk entries inspected.
    pub walk_entries_max: u64,
    /// Maximum admitted corpus files.
    pub corpus_files_max: u64,
    /// Maximum live source file opens.
    pub source_files_max: u32,
    /// Maximum live source bytes read.
    pub source_bytes_max: u64,
    /// Maximum inverted postings scanned.
    pub postings_max: u32,
    /// Maximum metadata candidates admitted.
    pub candidates_max: u32,
    /// Maximum graph nodes visited.
    pub nodes_max: u32,
    /// Maximum graph edges examined.
    pub edges_max: u32,
    /// Maximum graph edges returned.
    pub returned_edges_max: u32,
    /// Maximum occurrences scanned.
    pub occurrences_max: u32,
    /// Maximum positional bytes scanned.
    pub positional_bytes_max: u64,
    /// Maximum positional token comparisons.
    pub positional_tokens_max: u64,
    /// Maximum positional witnesses collected.
    pub positional_witnesses_max: u32,
    /// Maximum context window packing evaluations.
    pub context_windows_max: u32,
    /// Maximum prefix dictionary entries expanded.
    pub dictionary_entries_max: u32,
}

impl Default for WorkLimits {
    fn default() -> Self {
        Self {
            walk_entries_max: limits::CORPUS_WALK_ENTRIES_MAX,
            corpus_files_max: limits::CORPUS_FILES_MAX,
            source_files_max: limits::SOURCE_FILES_READ_DEFAULT_MAX,
            source_bytes_max: limits::SOURCE_BYTES_READ_DEFAULT_MAX,
            postings_max: limits::LEXICAL_POSTINGS_DEFAULT_MAX,
            candidates_max: limits::METADATA_CANDIDATES_DEFAULT_MAX,
            nodes_max: limits::GRAPH_WORK_NODES_DEFAULT_MAX,
            edges_max: limits::GRAPH_WORK_EDGES_DEFAULT_MAX,
            returned_edges_max: limits::RETURNED_EDGES_DEFAULT_MAX,
            occurrences_max: limits::OCCURRENCES_WORK_DEFAULT_MAX,
            positional_bytes_max: limits::POSITIONAL_BYTES_DEFAULT_MAX,
            positional_tokens_max: limits::POSITIONAL_TOKENS_DEFAULT_MAX,
            positional_witnesses_max: limits::POSITIONAL_WITNESSES_DEFAULT_MAX,
            context_windows_max: limits::CONTEXT_WINDOWS_DEFAULT_MAX,
            dictionary_entries_max: limits::DICTIONARY_ENTRIES_DEFAULT_MAX,
        }
    }
}

/// Mutable work-accounting budget shared across source reads, traversal, and retrieval.
#[derive(Debug, Clone)]
pub struct WorkBudget {
    /// Active work ceilings.
    pub limits: WorkLimits,
    /// Visible walk entries consumed.
    pub walk_entries: u64,
    /// Source file opens consumed.
    pub source_files: u32,
    /// Source bytes read consumed.
    pub source_bytes: u64,
    /// Postings scanned.
    pub postings: u32,
    /// Graph nodes visited.
    pub nodes: u32,
    /// Graph edges examined.
    pub edges: u32,
    /// Occurrences scanned.
    pub occurrences: u32,
    /// Positional bytes scanned.
    pub positional_bytes: u64,
    /// Positional tokens compared.
    pub positional_tokens: u64,
    /// Context windows evaluated.
    pub context_windows: u32,
    /// Recorded truncation notices (deduplicated by `TruncationKind`).
    truncations: BTreeMap<TruncationKind, Truncation>,
}

impl WorkBudget {
    /// Creates a new empty `WorkBudget` enforcing `limits`.
    #[must_use]
    pub fn new(limits: WorkLimits) -> Self {
        assert!(limits.walk_entries_max <= limits::CORPUS_WALK_ENTRIES_MAX);
        assert!(limits.source_bytes_max <= limits::SOURCE_BYTES_READ_HARD_MAX);
        Self {
            limits,
            walk_entries: 0,
            source_files: 0,
            source_bytes: 0,
            postings: 0,
            nodes: 0,
            edges: 0,
            occurrences: 0,
            positional_bytes: 0,
            positional_tokens: 0,
            context_windows: 0,
            truncations: BTreeMap::new(),
        }
    }

    /// Charges one source file open; returns `false` and records truncation if capped.
    pub fn try_consume_source_file(&mut self) -> bool {
        assert!(self.limits.source_files_max <= limits::SOURCE_FILES_READ_HARD_MAX);
        if self.source_files >= self.limits.source_files_max {
            self.record_truncation(
                TruncationKind::SourceFiles,
                u64::from(self.limits.source_files_max),
                Some(1),
                "source file open budget exceeded",
            );
            return false;
        }
        self.source_files = self.source_files.saturating_add(1);
        assert!(self.source_files <= self.limits.source_files_max);
        true
    }

    /// Charges `bytes` of source reads; returns `false` and records truncation if capped.
    pub fn try_consume_source_bytes(&mut self, bytes: u64) -> bool {
        assert!(self.limits.source_bytes_max <= limits::SOURCE_BYTES_READ_HARD_MAX);
        let next = self.source_bytes.saturating_add(bytes);
        if next > self.limits.source_bytes_max {
            self.record_truncation(
                TruncationKind::SourceBytes,
                self.limits.source_bytes_max,
                Some(1),
                "source byte read budget exceeded",
            );
            return false;
        }
        self.source_bytes = next;
        assert!(self.source_bytes <= self.limits.source_bytes_max);
        true
    }

    /// Records a truncation notice, accumulating `omitted` counts for the same `TruncationKind`.
    pub fn record_truncation(
        &mut self,
        kind: TruncationKind,
        limit: u64,
        omitted: Option<u64>,
        message: &str,
    ) {
        assert_ne!(message.trim(), "");
        if let Some(existing) = self.truncations.get_mut(&kind) {
            if let Some(add) = omitted {
                existing.omitted = Some(existing.omitted.unwrap_or(0).saturating_add(add));
            }
            return;
        }
        self.truncations
            .insert(kind, Truncation::new(kind, limit, omitted, message));
        assert!(self.truncations.contains_key(&kind));
    }

    /// Returns `true` if any work truncation fired during this operation.
    #[must_use]
    pub fn is_truncated(&self) -> bool {
        !self.truncations.is_empty()
    }

    /// Returns all recorded truncation notices in deterministic `TruncationKind` order.
    #[must_use]
    pub fn truncations(&self) -> Vec<Truncation> {
        self.truncations.values().cloned().collect()
    }
}

/// Driven filesystem/source provider port implemented by `FsSourceProvider` in `okf-search-store`.
pub trait SourceProvider: Send + Sync {
    /// Returns `true` if `bundle` is backed by a live external source (such as a local filesystem root).
    fn has_bundle(&self, _bundle: &BundleKey) -> bool {
        false
    }

    /// Enumerates admitted entries inside one registered bundle.
    fn enumerate_bundle(
        &self,
        bundle: &BundleKey,
        policy: &AdmissionPolicy,
        budget: &mut WorkBudget,
    ) -> Result<EnumeratedBundle, CoreError>;

    /// Reads raw bytes for one bundle-relative path bounded by `max_bytes`.
    fn read_bytes_bounded(
        &self,
        bundle: &BundleKey,
        path: &RelativePath,
        max_bytes: u64,
        budget: &mut WorkBudget,
    ) -> Result<SourceRead, CoreError>;

    /// Stats one bundle-relative path without reading file contents.
    fn stat_file(
        &self,
        bundle: &BundleKey,
        path: &RelativePath,
    ) -> Result<Option<FileStat>, CoreError>;
}

/// No-op `SourceProvider` used for pure in-memory and WASM indexes with no attached filesystem.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullSourceProvider;

impl SourceProvider for NullSourceProvider {
    fn enumerate_bundle(
        &self,
        bundle: &BundleKey,
        _policy: &AdmissionPolicy,
        _budget: &mut WorkBudget,
    ) -> Result<EnumeratedBundle, CoreError> {
        Err(CoreError::SourceUnavailable {
            message: format!("no filesystem source attached for bundle '{bundle}'"),
        })
    }

    fn read_bytes_bounded(
        &self,
        _bundle: &BundleKey,
        _path: &RelativePath,
        _max_bytes: u64,
        _budget: &mut WorkBudget,
    ) -> Result<SourceRead, CoreError> {
        Ok(SourceRead::NotFound)
    }

    fn stat_file(
        &self,
        _bundle: &BundleKey,
        _path: &RelativePath,
    ) -> Result<Option<FileStat>, CoreError> {
        Ok(None)
    }
}

/// Driven wall-clock port eliminating direct `SystemTime::now()` calls in `okf-search-core`.
pub trait Clock: Send + Sync {
    /// Returns the current UTC timestamp.
    fn now_utc(&self) -> Timestamp;
}

/// Deterministic `Clock` implementation pinned to a fixed timestamp for tests and WASM.
#[derive(Debug, Clone)]
pub struct FixedClock {
    instant: Timestamp,
}

impl FixedClock {
    /// Creates a `FixedClock` pinned to `instant`.
    #[must_use]
    pub fn new(instant: Timestamp) -> Self {
        assert_ne!(instant.as_str(), "");
        Self { instant }
    }
}

impl Default for FixedClock {
    fn default() -> Self {
        Self::new(Timestamp::from_unix_secs(0))
    }
}

impl Clock for FixedClock {
    fn now_utc(&self) -> Timestamp {
        self.instant.clone()
    }
}

/// Cached parsed extraction facts persisted per document to enable rebinding without reparsing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentFacts {
    /// Composite document key.
    pub key: DocumentKey,
    /// BLAKE3 hash of captured bytes.
    pub source_hash: ContentHash,
    /// Last-modified timestamp observed at capture time, if any.
    pub modified_at: Option<Timestamp>,
    /// Single-pass parsed OKF document representation.
    pub parsed: ParsedDocument,
}

/// Compact per-file manifest entry stored in `manifest.json` for fast freshness and sync diffs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileManifestEntry {
    /// Composite document key.
    pub key: DocumentKey,
    /// Document kind (`concept`, `index`, `log`, `non_conformant`, `artifact`).
    pub kind: DocumentKind,
    /// Indexed BLAKE3 content hash.
    pub source_hash: ContentHash,
    /// Indexed byte size.
    pub byte_len: u64,
    /// Observed modification timestamp when captured from filesystem.
    pub modified_at: Option<Timestamp>,
}

/// Compact generation manifest header loaded eagerly on store open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexManifestHeader {
    /// Committed generation identifier.
    pub generation_id: GenerationId,
    /// Generation commit timestamp.
    pub created_at: Timestamp,
    /// Version vector verified on open.
    pub versions: VersionVector,
    /// Registered bundles.
    pub bundles: Vec<BundleRegistration>,
    /// Exact corpus counts.
    pub counts: StoreCounts,
    /// Admission coverage report.
    pub coverage: Coverage,
    /// Per-file manifest entries keyed by `DocumentKey`.
    pub files: BTreeMap<DocumentKey, FileManifestEntry>,
    /// Explicitly excluded paths per bundle (for `TargetState::Excluded` resolution).
    pub excluded_paths: BTreeMap<BundleKey, BTreeSet<String>>,
}

/// Pre-analyzed per-region term frequencies persisted internally so ranked body search works at
/// Stage 2 of sharded hydration (`regions-*`) and when raw `source_text` is omitted.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RegionTerms {
    /// Split-mode token count for BM25 length normalization.
    pub token_len: u32,
    /// Split-mode lowercase term frequencies (`term -> tf`).
    pub split_tf: BTreeMap<String, u16>,
    /// Identifier-mode whole-lexeme frequencies (`lexeme -> tf`).
    pub ident_tf: BTreeMap<String, u16>,
}

/// Complete resolved record set for one indexed document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexedDocument {
    /// Document record (`doc_`).
    pub record: DocumentRecord,
    /// Concept record (`con_`) when `record.kind == DocumentKind::Concept`.
    pub concept: Option<Concept>,
    /// Hierarchical sections (`sec_`).
    pub sections: Vec<Section>,
    /// Authored `sources[]` declarations (`src_`).
    pub sources: Vec<SourceDeclaration>,
    /// Independent footnote definitions (`fn_`).
    pub footnotes: Vec<FootnoteDefinition>,
    /// Per-site reference occurrences (`occ_`).
    pub occurrences: Vec<ReferenceOccurrence>,
    /// Deduplicated outgoing edges (`edg_`).
    pub edges: Vec<RelationEdge>,
    /// Bounded body retrieval windows.
    pub regions: Vec<SourceRegion>,
    /// Pre-analyzed per-region term maps aligned 1:1 with `regions` (strictly internal; not wire DTO).
    #[serde(default)]
    pub region_terms: Vec<RegionTerms>,
    /// Resolution dependencies for incremental repair.
    pub dependencies: DependencyRecord,
    /// Optional retained raw UTF-8 source text.
    pub source_text: Option<String>,
    /// Observed filesystem modification time when indexed.
    pub modified_at: Option<Timestamp>,
}

/// Complete immutable generation snapshot state shared across `MemoryStore`, snapshots, and tests.
#[derive(Debug, Clone)]
pub struct GenerationState {
    /// Generation summary metadata.
    pub generation: IndexGeneration,
    /// Excluded paths per bundle recorded at index time.
    pub excluded_paths: BTreeMap<BundleKey, BTreeSet<String>>,
    /// Indexed documents keyed deterministically by `DocumentKey`.
    pub documents: BTreeMap<DocumentKey, IndexedDocument>,
    /// Cached parsed facts keyed by `DocumentKey` for rebinding without reparsing.
    pub facts: BTreeMap<DocumentKey, Arc<DocumentFacts>>,
    /// Progressive shard load status when hydrated from a sharded `OSNM` manifest.
    pub shard_state: Option<ShardLoadState>,
}

impl GenerationState {
    /// Builds a compact `IndexManifestHeader` from this `GenerationState`.
    #[must_use]
    pub fn manifest_header(&self) -> IndexManifestHeader {
        let mut files = BTreeMap::new();
        for (key, doc) in &self.documents {
            files.insert(
                key.clone(),
                FileManifestEntry {
                    key: key.clone(),
                    kind: doc.record.kind,
                    source_hash: doc.record.source_hash.clone(),
                    byte_len: doc.record.byte_len,
                    modified_at: doc.modified_at.clone(),
                },
            );
        }
        assert_eq!(files.len(), self.documents.len());
        // Partially hydrated sharded generations may hold fewer loaded documents than `counts.documents`.
        assert!(
            self.shard_state.is_some()
                || self.generation.counts.documents
                    == u64::try_from(self.documents.len()).unwrap_or(u64::MAX)
        );
        IndexManifestHeader {
            generation_id: self.generation.generation_id.clone(),
            created_at: self.generation.created_at.clone(),
            versions: self.generation.versions.clone(),
            bundles: self.generation.bundles.clone(),
            counts: self.generation.counts.clone(),
            coverage: self.generation.coverage.clone(),
            files,
            excluded_paths: self.excluded_paths.clone(),
        }
    }
}

/// Atomic batch published to an `IndexStore`.
#[derive(Debug, Clone)]
pub struct WriteBatch {
    /// Complete new generation state to commit atomically.
    pub state: GenerationState,
    /// Keys whose document bytes or resolved facts changed in this batch.
    pub changed_keys: BTreeSet<DocumentKey>,
    /// Keys removed in this batch.
    pub removed_keys: BTreeSet<DocumentKey>,
}

/// Retention filter specifying which unchanged document keys are retained across generations.
#[derive(Debug, Clone, Default)]
pub struct FactRetention {
    /// Document keys whose previous generation facts remain valid untouched.
    pub retained_keys: BTreeSet<DocumentKey>,
}

/// Outcome returned by `IndexStore::publish`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishOutcome {
    /// Committed generation identifier.
    pub generation_id: GenerationId,
    /// Number of new pack objects written (0 for in-memory store).
    pub objects_written: u64,
    /// Whether table compaction ran during this publish.
    pub compacted: bool,
}

/// Reverse dependency lookup port implemented by stores for proportional sync.
pub trait DependencyLookup: Send + Sync {
    /// Returns dependents affected when `path` is added, removed, or changes document kind.
    fn dependents_on_existence_change(
        &self,
        bundle: &BundleKey,
        path: &RelativePath,
    ) -> BTreeSet<DocumentKey>;

    /// Returns direct incoming dependents affected when a concept's title changes.
    fn dependents_on_title_change(
        &self,
        bundle: &BundleKey,
        path: &RelativePath,
    ) -> BTreeSet<DocumentKey>;
}

impl DependencyLookup for ReverseDependencyIndex {
    fn dependents_on_existence_change(
        &self,
        bundle: &BundleKey,
        path: &RelativePath,
    ) -> BTreeSet<DocumentKey> {
        Self::dependents_on_existence_change(self, bundle, path)
    }

    fn dependents_on_title_change(
        &self,
        bundle: &BundleKey,
        path: &RelativePath,
    ) -> BTreeSet<DocumentKey> {
        Self::dependents_on_title_change(self, bundle, path)
    }
}

/// Lazy generation-pinned query index cache (`MetadataIndex` and `BodyIndex`) shared by
/// snapshots of the same immutable generation.
#[derive(Debug, Default)]
pub struct CachedQueryIndexes {
    metadata: OnceLock<MetadataIndex>,
    body: OnceLock<BodyIndex>,
}

impl CachedQueryIndexes {
    /// Creates an empty lazy index cache for one immutable generation.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the cached `MetadataIndex`, building it once on first demand.
    #[must_use]
    pub fn metadata(&self, state: &GenerationState) -> &MetadataIndex {
        self.metadata.get_or_init(|| MetadataIndex::build(state))
    }

    /// Returns the cached `BodyIndex`, building it once on first demand.
    #[must_use]
    pub fn body(&self, state: &GenerationState) -> &BodyIndex {
        self.body.get_or_init(|| BodyIndex::build(state))
    }
}

/// Read-only generation-pinned snapshot view served to `QueryEngine`.
pub trait IndexSnapshot: Send + Sync {
    /// Returns the committed generation summary.
    fn generation(&self) -> &IndexGeneration;

    /// Returns the full immutable generation state for query execution.
    fn state(&self) -> &GenerationState;

    /// Returns the generation-cached `MetadataIndex` (lazily built on first demand).
    fn metadata_index(&self) -> &MetadataIndex;

    /// Returns the generation-cached `BodyIndex` (lazily built on first demand).
    fn body_index(&self) -> &BodyIndex;

    /// Returns cached retained source text for `key` if stored inside the generation.
    fn stored_source_text(&self, key: &DocumentKey) -> Option<&str> {
        self.state()
            .documents
            .get(key)
            .and_then(|doc| doc.source_text.as_deref())
    }

    /// Returns progressive shard load state when backed by a sharded `OSNM` snapshot.
    fn shard_state(&self) -> Option<&ShardLoadState> {
        self.state().shard_state.as_ref()
    }

    /// Looks up the owning `DocumentKey` for an `EntityId`, if present.
    fn document_key_for_entity(&self, entity_id: &EntityId) -> Option<DocumentKey> {
        for (key, doc) in &self.state().documents {
            if doc.record.id.as_str() == entity_id.as_str() {
                return Some(key.clone());
            }
            if doc
                .concept
                .as_ref()
                .is_some_and(|c| c.id.as_str() == entity_id.as_str())
            {
                return Some(key.clone());
            }
            if doc
                .sections
                .iter()
                .any(|s| s.id.as_str() == entity_id.as_str())
                || doc
                    .sources
                    .iter()
                    .any(|s| s.id.as_str() == entity_id.as_str())
                || doc
                    .footnotes
                    .iter()
                    .any(|f| f.id.as_str() == entity_id.as_str())
                || doc
                    .occurrences
                    .iter()
                    .any(|o| o.id.as_str() == entity_id.as_str())
            {
                return Some(key.clone());
            }
        }
        None
    }

    /// Returns the owning document record by `DocumentId`, if present.
    fn document_by_id(&self, doc_id: &DocumentId) -> Option<&IndexedDocument> {
        self.state()
            .documents
            .values()
            .find(|doc| doc.record.id == *doc_id)
    }
}

/// Driven index storage port implemented by `MemoryStore` (core) and `NativeStore` (store).
pub trait IndexStore: Send {
    /// Returns the currently committed `GenerationId`, or `None` if empty.
    fn generation(&self) -> Result<Option<GenerationId>, CoreError>;

    /// Returns the compact manifest header of the current generation, if any.
    fn manifest_header(&self) -> Result<Option<IndexManifestHeader>, CoreError>;

    /// Returns lightweight generation summary and progressive shard state without loading all
    /// document packs when supported by the backing store.
    fn summary(&self) -> Result<Option<(IndexGeneration, Option<ShardLoadState>)>, CoreError> {
        if self.generation()?.is_none() {
            return Ok(None);
        }
        let snap = self.snapshot()?;
        Ok(Some((
            snap.generation().clone(),
            snap.shard_state().cloned(),
        )))
    }

    /// Opens a generation-pinned read snapshot that never observes subsequent publishes.
    fn snapshot(&self) -> Result<Box<dyn IndexSnapshot + '_>, CoreError>;

    /// Returns the reverse dependency lookup for the current generation, if indexed.
    fn dependency_index(&self) -> Result<Option<&dyn DependencyLookup>, CoreError>;

    /// Loads cached `DocumentFacts` strictly for the requested `keys` (never unrelated documents).
    fn extraction_facts(
        &self,
        keys: &BTreeSet<DocumentKey>,
    ) -> Result<BTreeMap<DocumentKey, Arc<DocumentFacts>>, CoreError>;

    /// Atomically publishes a complete new generation.
    fn publish(&mut self, batch: WriteBatch) -> Result<PublishOutcome, CoreError>;

    /// Atomically publishes a new generation while retaining unchanged facts per `retention`.
    fn publish_retaining(
        &mut self,
        batch: WriteBatch,
        retention: &FactRetention,
    ) -> Result<PublishOutcome, CoreError> {
        let _ = retention;
        self.publish(batch)
    }
}

/// Helper mapping `OccurrenceKind` into its corresponding `RelationKind`.
#[must_use]
pub const fn relation_kind_for_occurrence(kind: OccurrenceKind) -> okf_search_types::RelationKind {
    match kind {
        OccurrenceKind::LinksTo => okf_search_types::RelationKind::LinksTo,
        OccurrenceKind::Cites => okf_search_types::RelationKind::Cites,
        OccurrenceKind::FieldRef => okf_search_types::RelationKind::FieldRef,
    }
}
