//! Canonical OKF v0.2 domain entities, metadata trees, diagnostics, and generation metadata.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ids::{
    BundleKey, ConceptId, ContentHash, DocumentId, EdgeId, EntityId, FootnoteDefinitionId,
    GenerationId, OccurrenceId, RelativePath, SectionId, SourceDeclarationId,
};
use crate::limits::{
    ANALYZER_CHUNKER_VERSION, DOCUMENT_BYTES_DEFAULT_MAX, METADATA_POLICY_VERSION,
    OKF_PROFILE_VERSION, PARSER_EXTRACTION_VERSION, RANKER_POLICY_VERSION, SNAPSHOT_FORMAT_VERSION,
    STORE_FORMAT_VERSION, WIRE_SCHEMA_VERSION,
};
use crate::span::SourceSpan;
use crate::timestamp::Timestamp;

/// Policy governing which files inside a registered bundle are admitted to indexing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmissionPolicy {
    /// Whether dotfiles and dot-directories are admitted.
    pub include_hidden: bool,
    /// Whether `.gitignore` / `.ignore` rules are respected during filesystem walks.
    pub respect_ignore: bool,
    /// Whether `.markdown` files are admitted alongside `.md` files.
    pub allow_markdown_extension: bool,
    /// Per-document byte cap (defaults to `DOCUMENT_BYTES_DEFAULT_MAX`, max `DOCUMENT_BYTES_HARD_MAX`).
    pub max_document_bytes: u64,
    /// Additional bundle-relative POSIX glob patterns excluded from indexing.
    pub excludes: Vec<String>,
}

impl Default for AdmissionPolicy {
    fn default() -> Self {
        Self {
            include_hidden: false,
            respect_ignore: true,
            allow_markdown_extension: false,
            max_document_bytes: DOCUMENT_BYTES_DEFAULT_MAX,
            excludes: Vec::new(),
        }
    }
}

/// Caller-declared namespace owning one disjoint OKF document tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleRegistration {
    /// Stable caller-assigned bundle namespace key.
    pub bundle_key: BundleKey,
    /// Optional redacted or caller-supplied display root label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_display: Option<String>,
    /// Optional `okf_version` declared in the bundle root's `index.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub okf_version: Option<String>,
    /// Admission policy applied to this bundle.
    pub policy: AdmissionPolicy,
}

impl BundleRegistration {
    /// Creates a `BundleRegistration` with the default admission policy.
    #[must_use]
    pub fn with_defaults(bundle_key: BundleKey) -> Self {
        assert_ne!(bundle_key.as_str(), "");
        let policy = AdmissionPolicy::default();
        assert!(policy.max_document_bytes >= 1);
        Self {
            bundle_key,
            root_display: None,
            okf_version: None,
            policy,
        }
    }
}

/// Structural classification of an admitted bundle file per OKF §3.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentKind {
    /// Non-reserved Markdown file carrying OKF frontmatter.
    Concept,
    /// Reserved `index.md` navigation file (never produces a `Concept`).
    Index,
    /// Reserved `log.md` chronological log file (never produces a `Concept`).
    Log,
    /// Non-reserved Markdown file lacking frontmatter (searchable prose + diagnostic).
    NonConformant,
    /// Non-Markdown local file cataloged as a link/citation target.
    Artifact,
}

impl DocumentKind {
    /// Returns the canonical `snake_case` wire string used for hashing and serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Concept => "concept",
            Self::Index => "index",
            Self::Log => "log",
            Self::NonConformant => "non_conformant",
            Self::Artifact => "artifact",
        }
    }
}

/// Key-value pair inside a `MetadataValue::Map`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetadataMapEntry {
    /// Mapping key string.
    pub key: String,
    /// Associated value tree.
    pub value: MetadataValue,
}

/// Bounded OKF-YAML neutral value tree retaining spans and the string-scalar baseline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MetadataValue {
    /// Empty or explicitly null YAML value.
    Null {
        /// Exact source span of the null token or key value position.
        span: SourceSpan,
    },
    /// Uninterpreted scalar string (no implicit bool/number/date typing).
    String {
        /// Decoded UTF-8 scalar text.
        value: String,
        /// Exact source span of the scalar.
        span: SourceSpan,
    },
    /// Ordered sequence of nested values.
    List {
        /// Sequence elements in authored order.
        items: Vec<MetadataValue>,
        /// Exact source span covering the sequence.
        span: SourceSpan,
    },
    /// Ordered mapping of key-value pairs.
    Map {
        /// Mapping entries in authored order.
        entries: Vec<MetadataMapEntry>,
        /// Exact source span covering the mapping.
        span: SourceSpan,
    },
}

impl MetadataValue {
    /// Returns the `SourceSpan` of this metadata node.
    #[must_use]
    pub const fn span(&self) -> SourceSpan {
        match self {
            Self::Null { span }
            | Self::String { span, .. }
            | Self::List { span, .. }
            | Self::Map { span, .. } => *span,
        }
    }

    /// Returns the string slice when this value is `MetadataValue::String`.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String { value, .. } => Some(value.as_str()),
            Self::Null { .. } | Self::List { .. } | Self::Map { .. } => None,
        }
    }

    /// Returns the item slice when this value is `MetadataValue::List`.
    #[must_use]
    pub fn as_list(&self) -> Option<&[MetadataValue]> {
        match self {
            Self::List { items, .. } => Some(items.as_slice()),
            Self::Null { .. } | Self::String { .. } | Self::Map { .. } => None,
        }
    }

    /// Returns the entry slice when this value is `MetadataValue::Map`.
    #[must_use]
    pub fn as_map(&self) -> Option<&[MetadataMapEntry]> {
        match self {
            Self::Map { entries, .. } => Some(entries.as_slice()),
            Self::Null { .. } | Self::String { .. } | Self::List { .. } => None,
        }
    }

    /// Looks up the last entry matching `key` when this value is `MetadataValue::Map`.
    #[must_use]
    pub fn get_map_field(&self, key: &str) -> Option<&MetadataValue> {
        let entries = self.as_map()?;
        entries
            .iter()
            .rev()
            .find(|entry| entry.key == key)
            .map(|entry| &entry.value)
    }
}

/// Record of duplicate keys encountered within one YAML mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DuplicateKeyRecord {
    /// Repeated key name.
    pub key: String,
    /// Enclosing mapping path segments (integers formatted as decimal strings).
    pub path: Vec<String>,
    /// Source spans of every occurrence (`len >= 2`).
    pub spans: Vec<SourceSpan>,
}

/// Structured OKF-YAML frontmatter record attached to a document.
#[allow(clippy::struct_excessive_bools)] // Wire DTO mirrors the four independent boolean flags in canonical-types.schema.json.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frontmatter {
    /// Whether an opening `---` frontmatter delimiter was present at byte 0.
    pub present: bool,
    /// Whether a closing column-0 `---` delimiter terminated the block.
    pub closed: bool,
    /// Whether any YAML construct outside the OKF-YAML subset was encountered.
    pub has_unsupported: bool,
    /// Whether value/depth caps or unsupported constructs prevented complete capture.
    pub partial_coverage: bool,
    /// Exact source span covering the frontmatter block (when present).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<SourceSpan>,
    /// Last-value-wins top-level mapping preserving unknown keys.
    pub raw_fields: BTreeMap<String, MetadataValue>,
    /// Every duplicate key detected inside frontmatter mappings.
    pub duplicate_keys: Vec<DuplicateKeyRecord>,
}

/// Declared trust tier derived strictly from authored `verified` frontmatter entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeclaredTrustTier {
    /// `verified` field is absent.
    Unverified,
    /// At least one valid `verified` entry has `by` starting with `human:`.
    HumanReviewed,
    /// All valid `verified` entries have non-empty non-`human:` actors.
    MachineConfirmed,
    /// `verified` is present but empty, non-mapping, or contains no valid entry.
    Invalid,
}

/// One normalized entry from a document's `verified` metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedEntry {
    /// Authored verifier actor string (`human:...`, `process:...`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// Authored verification timestamp string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// Optional verification method string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// Optional verification note string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// `true` iff `by` is non-empty and `at` parses as a valid timestamp.
    pub valid: bool,
}

/// Orthogonal trust summary for a `Concept`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustSummary {
    /// Declared trust tier derived from `verified`.
    pub declared_trust_tier: DeclaredTrustTier,
    /// `true` when `verified` is absent or every entry is structurally valid.
    pub verification_metadata_valid: bool,
    /// Individual normalized `verified` entries.
    pub verified_entries: Vec<VerifiedEntry>,
    /// Advisory flag set when `generated.at` (or file mtime) is newer than newest valid `verified[].at`.
    pub edited_after_verification: bool,
}

impl Default for TrustSummary {
    fn default() -> Self {
        Self {
            declared_trust_tier: DeclaredTrustTier::Unverified,
            verification_metadata_valid: true,
            verified_entries: Vec::new(),
            edited_after_verification: false,
        }
    }
}

/// Staleness state evaluated at a request-pinned `as_of` timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentStaleness {
    /// No `stale_after` metadata was authored.
    None,
    /// `as_of < stale_after`.
    Fresh,
    /// `as_of >= stale_after`.
    Stale,
    /// `stale_after` was authored but could not be parsed under the active date profile.
    Unknown,
}

/// Orthogonal content lifecycle and staleness metadata for a `Concept`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LifecycleSummary {
    /// Lifecycle status string (defaults to `"stable"` when absent or empty).
    pub status: String,
    /// Authored `generated.at` (or legacy v0.1 `timestamp`) string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_at: Option<String>,
    /// Parsed offset-bearing `stale_after` timestamp when valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_after: Option<Timestamp>,
    /// Raw authored `stale_after` string preserved verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_after_raw: Option<String>,
    /// Staleness evaluated at `as_of` (populated on query results).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staleness: Option<ContentStaleness>,
}

impl Default for LifecycleSummary {
    fn default() -> Self {
        Self {
            status: "stable".to_owned(),
            generated_at: None,
            stale_after: None,
            stale_after_raw: None,
            staleness: None,
        }
    }
}

impl LifecycleSummary {
    /// Evaluates content staleness against a pinned `as_of` timestamp.
    #[must_use]
    pub fn evaluate_staleness(&self, as_of: &Timestamp) -> ContentStaleness {
        assert_ne!(as_of.as_str(), "");
        let state = match (&self.stale_after, &self.stale_after_raw) {
            (Some(deadline), _) => {
                if as_of < deadline {
                    ContentStaleness::Fresh
                } else {
                    ContentStaleness::Stale
                }
            }
            (None, Some(_)) => ContentStaleness::Unknown,
            (None, None) => ContentStaleness::None,
        };
        assert!(self.stale_after.is_none() || state != ContentStaleness::None);
        state
    }
}

/// Passive OKF computation contract metadata retained for discovery without execution.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputationMetadata {
    /// Declared runtime string (e.g. `bigquery`, `python`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    /// Structured `parameters` metadata value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<MetadataValue>,
    /// Structured `computation` metadata value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computation: Option<MetadataValue>,
    /// Structured `executor` metadata value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<MetadataValue>,
    /// Structured `attester` metadata value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attester: Option<MetadataValue>,
}

/// Severity level for OKF conformance and resolution diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    /// Conformance violation or fatal structural syntax issue.
    Error,
    /// Recoverable authoring anomaly or ambiguity.
    Warning,
    /// Informational notice (such as unresolved citation label).
    Info,
}

/// Conformance, metadata, or link/citation finding produced during parsing or resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Diagnostic {
    /// Stable diagnostic code string (e.g. `type-required`, `unresolved-citation`).
    pub code: String,
    /// Diagnostic severity.
    pub severity: DiagnosticSeverity,
    /// Owning bundle key when scoped to a bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_key: Option<BundleKey>,
    /// Owning document ID when scoped to a document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_id: Option<DocumentId>,
    /// Owning document relative path when scoped to a document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<RelativePath>,
    /// Exact source span when localized to document bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<SourceSpan>,
    /// Concise human-readable explanation without dumping raw corpus text.
    pub message: String,
}

/// One admitted file within a registered bundle, anchored to its exact captured bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentRecord {
    /// Opaque `doc_` entity ID.
    pub id: DocumentId,
    /// Owning bundle namespace key.
    pub bundle_key: BundleKey,
    /// Normalized bundle-relative POSIX path.
    pub relative_path: RelativePath,
    /// OKF §3.1 structural document classification.
    pub kind: DocumentKind,
    /// BLAKE3 content hash of the exact captured bytes.
    pub source_hash: ContentHash,
    /// Byte length of the captured file.
    pub byte_len: u64,
    /// Total one-based display line count (`0` for empty/artifact files).
    pub line_count: u32,
    /// Owning `ConceptId` when `kind == DocumentKind::Concept`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concept_id: Option<ConceptId>,
    /// Structured frontmatter record when parsed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontmatter: Option<Frontmatter>,
    /// Bounded list of diagnostics emitted for this document.
    pub diagnostics: Vec<Diagnostic>,
}

/// Primary OKF knowledge unit represented by a non-reserved frontmatter Markdown document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Concept {
    /// Opaque `con_` entity ID.
    pub id: ConceptId,
    /// Owning bundle namespace key.
    pub bundle_key: BundleKey,
    /// Owning `DocumentId`.
    pub document_id: DocumentId,
    /// Normalized bundle-relative path.
    pub relative_path: RelativePath,
    /// OKF §2 path-derived concept key (relative path without `.md`).
    pub concept_key: String,
    /// Authored non-empty frontmatter `title`, or filename stem fallback.
    pub title: String,
    /// Optional open-vocabulary frontmatter `type`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concept_type: Option<String>,
    /// Optional frontmatter `description`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional frontmatter `resource`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// Ordered deduplicated list of tags.
    pub tags: Vec<String>,
    /// Orthogonal trust summary.
    pub trust: TrustSummary,
    /// Orthogonal lifecycle and staleness summary.
    pub lifecycle: LifecycleSummary,
    /// Optional passive computation contract metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computation: Option<ComputationMetadata>,
    /// Document source span.
    pub span: SourceSpan,
}

/// One Markdown heading and its owned hierarchical body slice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Section {
    /// Opaque `sec_` entity ID.
    pub id: SectionId,
    /// Owning bundle namespace key.
    pub bundle_key: BundleKey,
    /// Owning `DocumentId`.
    pub document_id: DocumentId,
    /// Normalized bundle-relative path.
    pub relative_path: RelativePath,
    /// Enclosing `ConceptId`, `DocumentId`, or parent `SectionId`.
    pub parent_id: EntityId,
    /// Heading depth (`1..=6`).
    pub heading_level: u8,
    /// Rendered inline heading text (formatting stripped, entities decoded).
    pub heading_text: String,
    /// Ordered heading ancestry from outermost heading to `heading_text`.
    pub heading_ancestry: Vec<String>,
    /// Zero-based ordinal disambiguating identical `heading_ancestry` in one document.
    pub duplicate_ordinal: u32,
    /// Full section span from heading through last owned child.
    pub span: SourceSpan,
    /// Span of the heading line(s) alone.
    pub heading_span: SourceSpan,
}

/// Classification of an authored resource reference string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    /// Local bundle path candidate.
    LocalPath,
    /// External URI with scheme or scheme-relative `//host`.
    ExternalUri,
    /// Whitespace-bearing population or scope descriptor.
    ScopeDescriptor,
    /// Ambiguous string retained verbatim without classification.
    Unclassified,
}

/// Resolution outcome state for a link, citation, or frontmatter path reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetState {
    /// Resolved unambiguously to an admitted entity.
    Resolved,
    /// Directory path containing admitted entries without an `index.md`.
    Directory,
    /// Target path does not exist within the admitted bundle set.
    Missing,
    /// Target path exists or matches an excluded admission rule (no content leaked).
    Excluded,
    /// Relative traversal attempted to climb outside the bundle root.
    OutsideBundle,
    /// Multiple incompatible resolution targets collided.
    Ambiguous,
    /// External URI or non-local resource.
    External,
    /// Unsupported target syntax (NUL byte, drive letter, platform-absolute path).
    Unsupported,
}

/// How a local reference was resolved within its owning bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionMethod {
    /// Resolved directly relative to the referring document's directory.
    DocumentRelative,
    /// Resolved from leading `/` anchored to the registered bundle root.
    BundleRoot,
    /// Frontmatter relative path resolved via `compat_root_fallback` at bundle root.
    BundleRootFallback,
    /// Extensionless path resolved via `<path>.md`.
    ExtensionlessMd,
    /// Directory or extensionless path resolved via `<dir>/index.md`.
    DirectoryIndex,
    /// Same-document `#anchor` reference.
    SameDocumentFragment,
}

/// Structured target resolution result attached to occurrences and local source declarations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetResolution {
    /// Resolution outcome state.
    pub state: TargetState,
    /// Strategy that produced the resolution when resolved or directory-matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<ResolutionMethod>,
    /// Target `EntityId` when `state == TargetState::Resolved`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<EntityId>,
    /// Normalized bundle-relative target path when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
    /// Preserved unverified `#fragment` anchor when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fragment_unverified: Option<String>,
}

/// One entry from a document's `sources[]` frontmatter list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceDeclaration {
    /// Opaque `src_` entity ID.
    pub id: SourceDeclarationId,
    /// Owning `DocumentId`.
    pub document_id: DocumentId,
    /// Optional authored `sources[].id` citation key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    /// Zero-based position in `sources[]`.
    pub declaration_ordinal: u32,
    /// `true` when multiple entries in the same document share `source_id`.
    pub duplicate_id: bool,
    /// Raw authored `resource` string preserved verbatim.
    pub resource: String,
    /// Classification of `resource`.
    pub resource_kind: ResourceKind,
    /// Optional source title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional source author.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Optional parsed non-negative integer usage count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_count: Option<u64>,
    /// Raw string when `usage_count` was authored but not a non-negative integer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_count_raw: Option<String>,
    /// Optional authored `modified_at` / `last_modified` temporal attribution string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<String>,
    /// Optional authored `usage_window` attribution string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_window: Option<String>,
    /// Local path target resolution when `resource_kind == ResourceKind::LocalPath`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_target: Option<TargetResolution>,
    /// Source span of the entry in frontmatter.
    pub span: SourceSpan,
}

/// Independent Markdown footnote definition record (`[^label]: ...`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FootnoteDefinition {
    /// Opaque `fn_` entity ID.
    pub id: FootnoteDefinitionId,
    /// Owning `DocumentId`.
    pub document_id: DocumentId,
    /// Authored footnote label (without `[^` / `]`).
    pub label: String,
    /// Source span covering the footnote definition body.
    pub span: SourceSpan,
    /// Joined `SourceDeclarationId` when uniquely matched case-sensitively to `sources[].id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_source_id: Option<SourceDeclarationId>,
    /// Outbound link occurrence IDs authored inside this footnote definition.
    pub outbound_occurrence_ids: Vec<OccurrenceId>,
}

/// Category of a per-site syntax reference occurrence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OccurrenceKind {
    /// Markdown link or image reference.
    LinksTo,
    /// Claim footnote citation (`[^label]`).
    Cites,
    /// Path-valued frontmatter field reference (`computation`, `executor`, `attester`, `source_resource`).
    FieldRef,
}

impl OccurrenceKind {
    /// Returns the canonical `snake_case` wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LinksTo => "links_to",
            Self::Cites => "cites",
            Self::FieldRef => "field_ref",
        }
    }
}

/// Frontmatter field role for `field_ref` occurrences and edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldRole {
    /// `computation` frontmatter path.
    Computation,
    /// `executor` frontmatter path.
    Executor,
    /// `attester` frontmatter path.
    Attester,
    /// `sources[].resource` frontmatter path.
    SourceResource,
}

impl FieldRole {
    /// Returns the canonical `snake_case` wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Computation => "computation",
            Self::Executor => "executor",
            Self::Attester => "attester",
            Self::SourceResource => "source_resource",
        }
    }
}

/// One syntax-site occurrence of a Markdown link, citation, or frontmatter path reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceOccurrence {
    /// Opaque `occ_` entity ID.
    pub id: OccurrenceId,
    /// Owning `DocumentId`.
    pub document_id: DocumentId,
    /// Innermost enclosing owner (`sec_`, `con_`, `doc_`, or `fn_`).
    pub owner_id: EntityId,
    /// Content hash of the owning document bytes.
    pub source_hash: ContentHash,
    /// Exact source span of the syntax occurrence.
    pub span: SourceSpan,
    /// Occurrence kind (`links_to`, `cites`, `field_ref`).
    pub kind: OccurrenceKind,
    /// Frontmatter field role when `kind == OccurrenceKind::FieldRef`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_role: Option<FieldRole>,
    /// Raw authored destination string preserved verbatim.
    pub raw_destination: String,
    /// Single-pass decoded path component when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoded_path: Option<String>,
    /// Preserved `?query` component without leading `?`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Preserved `#fragment` component without leading `#`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fragment: Option<String>,
    /// Authored footnote label when `kind == OccurrenceKind::Cites`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footnote_label: Option<String>,
    /// Target resolution outcome.
    pub resolution: TargetResolution,
}

/// Directed relationship edge kind for graph traversal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationKind {
    /// Strict containment tree edge (`doc_ -> con_ -> sec_ -> sec_`).
    Contains,
    /// Aggregated Markdown link/image relationship.
    LinksTo,
    /// Aggregated per-claim citation relationship.
    Cites,
    /// Aggregated path-valued frontmatter field reference.
    FieldRef,
}

impl RelationKind {
    /// Returns the canonical `snake_case` wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Contains => "contains",
            Self::LinksTo => "links_to",
            Self::Cites => "cites",
            Self::FieldRef => "field_ref",
        }
    }
}

/// Deduplicated directed relationship edge aggregating one or more occurrences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelationEdge {
    /// Opaque `edg_` entity ID.
    pub id: EdgeId,
    /// Source entity ID.
    pub from_id: EntityId,
    /// Edge relationship kind.
    pub kind: RelationKind,
    /// Frontmatter field role when `kind == RelationKind::FieldRef`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_role: Option<FieldRole>,
    /// Resolution state of the target.
    pub target_state: TargetState,
    /// Resolved target entity ID when `target_state == TargetState::Resolved`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_id: Option<EntityId>,
    /// Resolved target title/path or raw authored destination string when unresolved.
    pub to_display: String,
    /// Number of underlying occurrences represented by this edge (`>= 1`).
    pub occurrence_count: u64,
}

/// Bounded hash-anchored body retrieval window partitioned along section, table, and fence boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRegion {
    /// Owning `DocumentId`.
    pub document_id: DocumentId,
    /// Owning `SectionId`, `ConceptId`, or `DocumentId`.
    pub owner_id: EntityId,
    /// Content hash of the captured document bytes.
    pub source_hash: ContentHash,
    /// Exact source span covered by this retrieval window.
    pub span: SourceSpan,
    /// Enclosing heading ancestry.
    pub heading_ancestry: Vec<String>,
    /// Optional GFM table header span when this window falls inside a table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_header_span: Option<SourceSpan>,
    /// Optional fenced code-block info string when this window falls inside a code fence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence_info: Option<String>,
}

/// Independent component version vector embedded in every persisted generation and snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionVector {
    /// OKF specification profile string (`"0.2"`).
    pub okf_profile: String,
    /// Parser syntax and extraction revision.
    pub parser_extraction: u32,
    /// Metadata interpretation policy revision.
    pub metadata_policy: u32,
    /// Analyzer and chunker revision.
    pub analyzer_chunker: u32,
    /// Rust standard library Unicode version tuple `[major, minor, patch]`.
    pub unicode: [u32; 3],
    /// Native disk generation format revision.
    pub store_format: u32,
    /// Portable snapshot (`OSNP` / `OSNM`) format revision.
    pub snapshot_format: u32,
    /// Runtime-only ranker policy revision.
    pub ranker_policy: u32,
    /// Runtime-only wire JSON schema revision.
    pub wire_schema: u32,
}

impl VersionVector {
    /// Constructs the current runtime `VersionVector`.
    #[must_use]
    pub fn current() -> Self {
        let (major, minor, patch) = char::UNICODE_VERSION;
        let vec = Self {
            okf_profile: OKF_PROFILE_VERSION.to_owned(),
            parser_extraction: PARSER_EXTRACTION_VERSION,
            metadata_policy: METADATA_POLICY_VERSION,
            analyzer_chunker: ANALYZER_CHUNKER_VERSION,
            unicode: [u32::from(major), u32::from(minor), u32::from(patch)],
            store_format: STORE_FORMAT_VERSION,
            snapshot_format: SNAPSHOT_FORMAT_VERSION,
            ranker_policy: RANKER_POLICY_VERSION,
            wire_schema: WIRE_SCHEMA_VERSION,
        };
        assert_ne!(vec.okf_profile, "");
        assert!(vec.snapshot_format >= 1);
        vec
    }

    /// Returns `true` if a persisted native store version vector is compatible with `self`.
    #[must_use]
    pub fn is_store_compatible(&self, persisted: &Self) -> bool {
        assert!(self.store_format >= 1);
        assert_ne!(self.okf_profile, "");
        // Untrusted persisted headers may report version 0; reject cleanly instead of panicking.
        persisted.store_format >= 1
            && self.okf_profile == persisted.okf_profile
            && self.parser_extraction == persisted.parser_extraction
            && self.metadata_policy == persisted.metadata_policy
            && self.analyzer_chunker == persisted.analyzer_chunker
            && self.unicode == persisted.unicode
            && self.store_format == persisted.store_format
    }

    /// Returns `true` if a portable snapshot version vector is compatible with `self`.
    #[must_use]
    pub fn is_snapshot_compatible(&self, persisted: &Self) -> bool {
        assert!(self.snapshot_format >= 1);
        assert_ne!(self.okf_profile, "");
        // Untrusted snapshot headers may report version 0; reject cleanly instead of panicking.
        persisted.snapshot_format >= 1
            && self.okf_profile == persisted.okf_profile
            && self.parser_extraction == persisted.parser_extraction
            && self.metadata_policy == persisted.metadata_policy
            && self.analyzer_chunker == persisted.analyzer_chunker
            && self.unicode == persisted.unicode
            && self.snapshot_format == persisted.snapshot_format
    }
}

/// Exact entity totals recorded for a committed generation.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreCounts {
    /// Registered bundle count.
    pub bundles: u64,
    /// Admitted document count (all `DocumentKind`s including artifacts).
    pub documents: u64,
    /// Extracted `Concept` count.
    pub concepts: u64,
    /// Extracted `Section` count.
    pub sections: u64,
    /// Extracted `SourceDeclaration` count.
    pub sources: u64,
    /// Extracted `FootnoteDefinition` count.
    pub footnotes: u64,
    /// Extracted `ReferenceOccurrence` count.
    pub occurrences: u64,
    /// Aggregated `RelationEdge` count.
    pub edges: u64,
    /// Non-Markdown `DocumentKind::Artifact` count.
    pub artifacts: u64,
    /// Total diagnostic count across all documents.
    pub diagnostics: u64,
}

/// Honest admission coverage accounting for a generation or operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Coverage {
    /// `true` iff no files were skipped, quarantined, unreadable, or truncated by walk limits.
    pub complete: bool,
    /// Files skipped because size exceeded `max_document_bytes`.
    pub skipped_oversized_files: u64,
    /// Files skipped because NUL bytes indicated binary content.
    pub skipped_binary_files: u64,
    /// Files skipped because bytes were not valid UTF-8.
    pub skipped_invalid_utf8_files: u64,
    /// Symlink entries skipped without following.
    pub skipped_symlink_entries: u64,
    /// Files quarantined due to hard parser limit exhaustion.
    pub quarantined_files: u64,
    /// Entries unreadable due to permission or filesystem errors.
    pub unreadable_entries: u64,
}

impl Default for Coverage {
    fn default() -> Self {
        Self {
            complete: true,
            skipped_oversized_files: 0,
            skipped_binary_files: 0,
            skipped_invalid_utf8_files: 0,
            skipped_symlink_entries: 0,
            quarantined_files: 0,
            unreadable_entries: 0,
        }
    }
}

impl Coverage {
    /// Recomputes `complete` from all omission/error counters and any external truncation flag.
    pub fn refresh_complete(&mut self, walk_truncated: bool) {
        let had_skips = self.skipped_oversized_files > 0
            || self.skipped_binary_files > 0
            || self.skipped_invalid_utf8_files > 0
            || self.skipped_symlink_entries > 0
            || self.quarantined_files > 0
            || self.unreadable_entries > 0;
        self.complete = !had_skips && !walk_truncated;
        assert!(!(had_skips && self.complete));
        assert!(!(walk_truncated && self.complete));
    }
}

/// Summary descriptor for one committed index generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexGeneration {
    /// Unique generation identifier.
    pub generation_id: GenerationId,
    /// UTC timestamp when the generation was committed.
    pub created_at: Timestamp,
    /// Component version vector.
    pub versions: VersionVector,
    /// Registered bundles included in this generation.
    pub bundles: Vec<BundleRegistration>,
    /// Exact entity totals.
    pub counts: StoreCounts,
    /// Admission coverage report.
    pub coverage: Coverage,
}
