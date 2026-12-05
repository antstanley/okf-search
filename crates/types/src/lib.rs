//! Canonical leaf value types, opaque identifiers, query/result DTOs, and named limits for
//! `okf-search`.
//!
//! This crate sits at the leaf of the hexagonal dependency graph: it has zero workspace
//! dependencies and compiles identically on native targets and `wasm32-unknown-unknown`.

pub mod entity;
pub mod error;
pub mod eval;
pub mod ids;
pub mod limits;
pub mod mutation;
pub mod query;
pub mod span;
pub mod timestamp;
pub mod truncation;

pub use entity::{
    AdmissionPolicy, BundleRegistration, ComputationMetadata, Concept, ContentStaleness, Coverage,
    DeclaredTrustTier, Diagnostic, DiagnosticSeverity, DocumentKind, DocumentRecord,
    DuplicateKeyRecord, FieldRole, FootnoteDefinition, Frontmatter, IndexGeneration,
    LifecycleSummary, MetadataMapEntry, MetadataValue, OccurrenceKind, ReferenceOccurrence,
    RelationEdge, RelationKind, ResolutionMethod, ResourceKind, Section, SourceDeclaration,
    SourceRegion, StoreCounts, TargetResolution, TargetState, TrustSummary, VerifiedEntry,
    VersionVector,
};
pub use error::{ErrorCode, ErrorEnvelope, TypeError};
pub use eval::{
    AccuracyQuery, AccuracyQueryRequest, AccuracyRunReport, EvalFamily, EvalSplit, FamilyMetrics,
};
pub use ids::{
    BundleKey, ConceptId, ContentHash, DocumentId, DocumentKey, EdgeId, EntityId, EntityIdKind,
    FootnoteDefinitionId, GenerationId, OccurrenceId, RelativePath, SectionId, SourceDeclarationId,
};
pub use mutation::{
    DocumentInput, MutationOp, MutationReport, ShardDescriptor, ShardLoadState, ShardManifest,
    ShardRole, ShardedFile, ShardedSnapshotBundle, ShardedSnapshotOptions, SnapshotCompression,
    SnapshotOptions, SyncReport,
};
pub use query::{
    AnalysisMode, CliEnvelope, CliResultPayload, DetailLevel, DiagnosticsRequest,
    DiagnosticsResult, EntityKind, Excerpt, ExcerptRole, FieldNormalization, FreshnessMode,
    LookupBy, LookupRequest, LookupResult, QueryFilters, QueryLimits, RankingStrategy, ReadRequest,
    ReadResult, ReadTarget, RelationContext, RelationsRequest, RelationsResult, ResultContext,
    RetrievalPlan, RetrievalRoute, SearchGranularity, SearchIntent, SearchItem, SearchOptions,
    SearchRequest, SearchResult, SourceIdentity, SourceVerification, StalenessReport,
    StatusRequest, StatusResult, TermMatch, TraversalDirection,
};
pub use span::{LineSpan, SourceSpan};
pub use timestamp::Timestamp;
pub use truncation::{CountPrecision, Truncation, TruncationKind};
