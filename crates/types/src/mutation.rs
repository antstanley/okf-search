//! Direct index mutation inputs, sync reports, and single-file/sharded snapshot descriptors.

use serde::{Deserialize, Serialize};

use crate::entity::{BundleRegistration, Coverage, StoreCounts, VersionVector};
use crate::ids::{BundleKey, ContentHash, GenerationId, RelativePath};
use crate::limits::SHARD_TARGET_RAW_BYTES_DEFAULT;
use crate::truncation::Truncation;

/// Document input payload for `replace_bundle` and direct mutations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentInput {
    /// Normalized bundle-relative path.
    pub relative_path: RelativePath,
    /// Full UTF-8 document text.
    pub content: String,
}

/// Tagged direct index mutation operation executed inside an atomic batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum MutationOp {
    /// Register a new bundle namespace.
    RegisterBundle {
        /// Bundle registration metadata and admission policy.
        bundle: BundleRegistration,
    },
    /// Remove a bundle namespace and all derived entities.
    UnregisterBundle {
        /// Key of the bundle to remove.
        bundle_key: BundleKey,
    },
    /// Insert or update one UTF-8 OKF document.
    UpsertDocument {
        /// Owning bundle key.
        bundle_key: BundleKey,
        /// Normalized relative path within the bundle.
        relative_path: RelativePath,
        /// Full UTF-8 document content.
        content: String,
    },
    /// Delete one document and rebind incoming dependents.
    RemoveDocument {
        /// Owning bundle key.
        bundle_key: BundleKey,
        /// Normalized relative path within the bundle.
        relative_path: RelativePath,
    },
    /// Register or refresh one non-Markdown local artifact link target.
    UpsertArtifact {
        /// Owning bundle key.
        bundle_key: BundleKey,
        /// Normalized relative path within the bundle.
        relative_path: RelativePath,
    },
    /// Remove one non-Markdown local artifact link target.
    RemoveArtifact {
        /// Owning bundle key.
        bundle_key: BundleKey,
        /// Normalized relative path within the bundle.
        relative_path: RelativePath,
    },
    /// Atomically replace the entire document set of a registered bundle.
    ReplaceBundle {
        /// Owning bundle key.
        bundle_key: BundleKey,
        /// Complete replacement document list.
        documents: Vec<DocumentInput>,
    },
}

/// Summary report emitted by `reindex`, `sync`, and direct index mutations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncReport {
    /// Newly committed generation identifier.
    pub generation_id: GenerationId,
    /// Number of documents freshly parsed from source bytes.
    pub parsed_documents: u64,
    /// Number of unchanged documents rebound from cached facts without reparsing.
    pub rebound_documents: u64,
    /// Number of unchanged, unaffected documents retained by reference.
    pub retained_documents: u64,
    /// Number of documents removed from the index.
    pub removed_documents: u64,
    /// Number of documents quarantined due to hard parser limits.
    pub quarantined_documents: u64,
    /// Exact post-commit store counts.
    pub counts: StoreCounts,
    /// Admission coverage report.
    pub coverage: Coverage,
    /// Elapsed wall-clock duration in milliseconds (zero when deterministic clock has no duration).
    pub elapsed_ms: u64,
    /// Explicit truncation notices emitted if walk or indexing limits fired.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub truncations: Vec<Truncation>,
}

/// Alias used by direct mutation methods (`upsert`, `remove`, `replace_bundle`, `apply_batch`).
pub type MutationReport = SyncReport;

/// Pure-Rust compression codec used by single-file `OSNP` and sharded `OSNS` portable snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotCompression {
    /// Uncompressed raw payloads (`codec = 0`).
    None,
    /// RFC 1951 raw deflate via `miniz_oxide` (`codec = 1`, default).
    #[default]
    Deflate,
    /// LZ4 block compression via `lz4_flex` (`codec = 2`).
    Lz4,
}

impl SnapshotCompression {
    /// Returns the wire codec byte identifier (`0`, `1`, or `2`).
    #[must_use]
    pub const fn codec_id(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Deflate => 1,
            Self::Lz4 => 2,
        }
    }

    /// Parses a wire codec byte identifier into a `SnapshotCompression` variant.
    #[must_use]
    pub const fn from_codec_id(id: u8) -> Option<Self> {
        match id {
            0 => Some(Self::None),
            1 => Some(Self::Deflate),
            2 => Some(Self::Lz4),
            _ => None,
        }
    }
}

/// Options controlling single-file `OSNP` snapshot export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotOptions {
    /// Whether raw UTF-8 source text is embedded for offline excerpt verification and `read`.
    #[serde(default = "default_true")]
    pub include_source_text: bool,
    /// Compression codec for snapshot sections (`deflate` default).
    #[serde(default)]
    pub compression: SnapshotCompression,
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        Self {
            include_source_text: true,
            compression: SnapshotCompression::Deflate,
        }
    }
}

/// Functional stage role of one `.osns` shard in a sharded `OSNM` export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShardRole {
    /// Stage 1: documents, frontmatter, concepts, sections, sources, footnotes, edges, occurrences.
    Meta,
    /// Stage 2: `SourceRegion` windows enabling full ranked body search.
    Regions,
    /// Optional: `DependencyRecord` and `DocumentFacts` enabling incremental mutations after load.
    Deps,
    /// Stage 3 (eager or lazy): raw UTF-8 document bytes for excerpts and `read`.
    Source,
}

impl ShardRole {
    /// Returns the canonical filename/wire prefix string for this shard role.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Meta => "meta",
            Self::Regions => "regions",
            Self::Deps => "deps",
            Self::Source => "source",
        }
    }

    /// Returns the wire role byte identifier (`1..=4`).
    #[must_use]
    pub const fn role_id(self) -> u8 {
        match self {
            Self::Meta => 1,
            Self::Regions => 2,
            Self::Deps => 3,
            Self::Source => 4,
        }
    }

    /// Parses a wire role byte identifier into a `ShardRole`.
    #[must_use]
    pub const fn from_role_id(id: u8) -> Option<Self> {
        match id {
            1 => Some(Self::Meta),
            2 => Some(Self::Regions),
            3 => Some(Self::Deps),
            4 => Some(Self::Source),
            _ => None,
        }
    }
}

/// Metadata entry describing one immutable content-addressed `.osns` shard file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShardDescriptor {
    /// Unique shard identifier (e.g. `meta-00`).
    pub id: String,
    /// Functional shard role.
    pub role: ShardRole,
    /// Hash-bucket index (`0..shard_count`).
    pub bucket: u32,
    /// Content-addressed relative filename (`<role>-<bucket>-<blake3_16>.osns`).
    pub file: RelativePath,
    /// Full BLAKE3 content hash of the complete `.osns` file bytes.
    pub blake3: ContentHash,
    /// On-wire byte length of the `.osns` shard file.
    pub compressed_bytes: u64,
    /// Uncompressed payload byte length verified before decompression.
    pub raw_bytes: u64,
    /// Number of documents represented in this shard.
    pub document_count: u64,
}

/// Top-level JSON manifest (`manifest.osnm`) describing a sharded portable snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShardManifest {
    /// Sharded format version (`1`).
    pub format_version: u32,
    /// Compression codec shared by all shards in this manifest.
    pub compression: SnapshotCompression,
    /// Power-of-two hash bucket count (`1..=256`).
    pub shard_count: u32,
    /// Component version vector verified on load.
    pub versions: VersionVector,
    /// Registered bundles contained in this export.
    pub bundles: Vec<BundleRegistration>,
    /// Exact corpus counts.
    pub counts: StoreCounts,
    /// Admission coverage report.
    pub coverage: Coverage,
    /// Complete ordered list of shard descriptors.
    pub shards: Vec<ShardDescriptor>,
}

/// Honest progress report for a progressively hydrated sharded index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShardLoadState {
    /// Total shards declared by the manifest.
    pub total_shards: u32,
    /// Number of manifest shards currently loaded.
    pub loaded_shards: u32,
    /// Roles whose manifest shards are 100% loaded.
    pub loaded_roles: Vec<ShardRole>,
    /// Roles that still have one or more unloaded manifest shards.
    pub unloaded_roles: Vec<ShardRole>,
    /// Ordered IDs of manifest shards not yet loaded.
    pub missing_shard_ids: Vec<String>,
}

/// Options controlling sharded `OSNM`/`OSNS` snapshot export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShardedSnapshotOptions {
    /// Compression codec for `.osns` shard payloads (`deflate` default).
    #[serde(default)]
    pub compression: SnapshotCompression,
    /// Whether to emit `source-*` shards containing raw UTF-8 text.
    #[serde(default = "default_true")]
    pub include_source_text: bool,
    /// Whether to emit `deps-*` shards enabling incremental mutations after import.
    #[serde(default = "default_true")]
    pub include_deps: bool,
    /// Target uncompressed size per bucket in bytes (default 2 MiB, range 64 KiB..=16 MiB).
    #[serde(default = "default_shard_target_raw_bytes")]
    pub target_shard_raw_bytes: u64,
}

impl Default for ShardedSnapshotOptions {
    fn default() -> Self {
        Self {
            compression: SnapshotCompression::Deflate,
            include_source_text: true,
            include_deps: true,
            target_shard_raw_bytes: SHARD_TARGET_RAW_BYTES_DEFAULT,
        }
    }
}

/// One exported `.osns` shard file paired with its manifest descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardedFile {
    /// Manifest descriptor matching `bytes`.
    pub descriptor: ShardDescriptor,
    /// Complete framed `.osns` binary bytes.
    pub bytes: Vec<u8>,
}

/// Complete in-memory bundle emitted by `export_sharded_snapshot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardedSnapshotBundle {
    /// Parsed `ShardManifest`.
    pub manifest: ShardManifest,
    /// Canonical compact UTF-8 JSON bytes for `manifest.osnm`.
    pub manifest_bytes: Vec<u8>,
    /// Ordered content-addressed `.osns` shard files.
    pub shards: Vec<ShardedFile>,
}

const fn default_true() -> bool {
    true
}

const fn default_shard_target_raw_bytes() -> u64 {
    SHARD_TARGET_RAW_BYTES_DEFAULT
}
