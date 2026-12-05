//! Pure-Rust hexagonal domain core for `okf-search`.
//!
//! Defines all driven ports (`DocumentParser`, `SourceProvider`, `IndexStore`, `IndexSnapshot`,
//! `Clock`) and implements opaque BLAKE3 IDs, bundle-scoped link resolution, proportional
//! incremental projection, `MemoryStore`, compressed `OSNP` and sharded `OSNM`/`OSNS` snapshots,
//! Unicode text analysis, OKF-fielded BM25/BM25F retrieval, positional/literal verification,
//! hash-verified evidence assembly, and exact 64 KiB compact-JSON payload fitting.
//!
//! Zero direct filesystem, network, wall-clock, or native compression calls exist in this crate,
//! ensuring identical execution on native targets and `wasm32-unknown-unknown`.

pub mod analyzer;
pub mod body_index;
pub mod dependencies;
pub mod error;
pub mod evidence;
pub mod filters;
pub mod id_gen;
pub mod memory_store;
pub mod metadata_index;
pub mod payload;
pub mod planner;
pub mod ports;
pub mod positional;
pub mod projector;
pub mod resolve;
pub mod service;
pub mod sharded;
pub mod snapshot;

pub use error::{CoreError, ParseError};
pub use memory_store::{MemorySnapshot, MemoryStore};
pub use ports::{
    CachedQueryIndexes, Clock, DependencyLookup, DocumentFacts, DocumentParser, EnumeratedBundle,
    EnumeratedFile, FactRetention, FileManifestEntry, FileStat, FixedClock, GenerationState,
    IndexManifestHeader, IndexSnapshot, IndexStore, IndexedDocument, NullSourceProvider,
    ParseInput, ParseLimits, ParsedCodeBlock, ParsedDocument, ParsedFieldRef, ParsedFootnoteDef,
    ParsedFootnoteRef, ParsedHeading, ParsedLink, ParsedSourceDecl, ParsedTable, PublishOutcome,
    RegionTerms, SourceProvider, SourceRead, WorkBudget, WorkLimits, WriteBatch,
};
pub use projector::{Projector, ProjectorConfig};
pub use service::{QueryContext, QueryEngine};
pub use sharded::{
    compute_shard_load_state, export_sharded_snapshot, load_shard_into_store,
    open_from_shard_manifest,
};
pub use snapshot::{compress_bytes, decode_snapshot, decompress_bytes, encode_snapshot};
