//! Declared named limit constants and protocol version constants for `okf-search`.
//!
//! Every paired default and ceiling constant carries a compile-time assertion
//! enforcing `DEFAULT <= MAX` so limit inversions fail to compile.

/// Canonical wire JSON schema version.
pub const WIRE_SCHEMA_VERSION: u32 = 1;

/// Supported OKF specification profile string.
pub const OKF_PROFILE_VERSION: &str = "0.2";

/// Current `okf-search-parser` syntax/extraction version.
pub const PARSER_EXTRACTION_VERSION: u32 = 1;

/// Current metadata interpretation policy version.
pub const METADATA_POLICY_VERSION: u32 = 1;

/// Current analyzer and region chunker version.
pub const ANALYZER_CHUNKER_VERSION: u32 = 1;

/// Current native generation store format version.
pub const STORE_FORMAT_VERSION: u32 = 1;

/// Current portable snapshot (`OSNP` / `OSNM`) format version.
pub const SNAPSHOT_FORMAT_VERSION: u32 = 1;

/// Current query-time ranker policy version.
pub const RANKER_POLICY_VERSION: u32 = 1;

/// Minimum allowed compact-JSON response budget in bytes.
pub const RESPONSE_BYTES_MIN: u64 = 512;

/// Default and hard ceiling for compact-JSON response payloads in bytes (64 KiB).
pub const RESPONSE_BYTES_MAX: u64 = 65_536;

/// Default ranked search items returned per request.
pub const SEARCH_RESULTS_LIMIT_DEFAULT: u32 = 8;

/// Hard ceiling for ranked search items returned per request.
pub const SEARCH_RESULTS_LIMIT_MAX: u32 = 500;

/// Default exact/prefix lookup matches returned per request.
pub const LOOKUP_RESULTS_LIMIT_DEFAULT: u32 = 50;

/// Hard ceiling for exact/prefix lookup matches returned per request.
pub const LOOKUP_RESULTS_LIMIT_MAX: u32 = 500;

/// Default diagnostic records returned per `diagnostics` call.
pub const DIAGNOSTICS_RESULTS_LIMIT_DEFAULT: u32 = 100;

/// Hard ceiling for diagnostic records returned per `diagnostics` call.
pub const DIAGNOSTICS_RESULTS_LIMIT_MAX: u32 = 1_000;

/// Maximum UTF-8 byte length for any single query input field (8 KiB).
pub const QUERY_FIELD_BYTES_MAX: usize = 8_192;

/// Maximum distinct analyzed terms accepted per query.
pub const QUERY_TERMS_MAX: usize = 128;

/// Maximum length in bytes of a `BundleKey`.
pub const BUNDLE_KEY_BYTES_MAX: usize = 128;

/// Default maximum admitted document size in bytes (4 MiB).
pub const DOCUMENT_BYTES_DEFAULT_MAX: u64 = 4_194_304;

/// Hard ceiling for admitted document size in bytes (32 MiB).
pub const DOCUMENT_BYTES_HARD_MAX: u64 = 33_554_432;

/// Default maximum authored links extracted per ordinary document.
pub const LINKS_PER_DOCUMENT_DEFAULT_MAX: u32 = 65_536;

/// Hard ceiling for authored links extracted from reserved `index.md` / `log.md`.
pub const LINKS_PER_DOCUMENT_HARD_MAX: u32 = 200_000;

/// Hard ceiling for admitted files per bundle walk.
pub const CORPUS_FILES_MAX: u64 = 200_000;

/// Hard ceiling for visible filesystem entries inspected per walk.
pub const CORPUS_WALK_ENTRIES_MAX: u64 = 1_000_000;

/// Default relation traversal depth in hops.
pub const TRAVERSAL_DEPTH_DEFAULT: u32 = 1;

/// Hard ceiling for relation traversal depth in hops.
pub const TRAVERSAL_DEPTH_MAX: u32 = 4;

/// Default maximum distinct visited nodes per graph query.
pub const GRAPH_WORK_NODES_DEFAULT_MAX: u32 = 10_000;

/// Hard ceiling for distinct visited nodes per graph query.
pub const GRAPH_WORK_NODES_HARD_MAX: u32 = 100_000;

/// Default maximum adjacency entries examined per graph query.
pub const GRAPH_WORK_EDGES_DEFAULT_MAX: u32 = 50_000;

/// Hard ceiling for adjacency entries examined per graph query.
pub const GRAPH_WORK_EDGES_HARD_MAX: u32 = 500_000;

/// Default maximum edges returned in one response.
pub const RETURNED_EDGES_DEFAULT_MAX: u32 = 1_000;

/// Hard ceiling for edges returned in one response.
pub const RETURNED_EDGES_HARD_MAX: u32 = 10_000;

/// Default maximum raw occurrence records scanned per request.
pub const OCCURRENCES_WORK_DEFAULT_MAX: u32 = 10_000;

/// Hard ceiling for raw occurrence records scanned per request.
pub const OCCURRENCES_WORK_HARD_MAX: u32 = 100_000;

/// Default maximum metadata candidates admitted per request.
pub const METADATA_CANDIDATES_DEFAULT_MAX: u32 = 10_000;

/// Hard ceiling for metadata candidates admitted per request.
pub const METADATA_CANDIDATES_HARD_MAX: u32 = 100_000;

/// Default maximum inverted postings examined per request.
pub const LEXICAL_POSTINGS_DEFAULT_MAX: u32 = 200_000;

/// Hard ceiling for inverted postings examined per request.
pub const LEXICAL_POSTINGS_HARD_MAX: u32 = 1_000_000;

/// Default prefix lookup dictionary expansion cap.
pub const DICTIONARY_ENTRIES_DEFAULT_MAX: u32 = 256;

/// Hard ceiling for prefix lookup dictionary expansion.
pub const DICTIONARY_ENTRIES_HARD_MAX: u32 = 4_096;

/// Default live source file opens per request.
pub const SOURCE_FILES_READ_DEFAULT_MAX: u32 = 10_000;

/// Hard ceiling for live source file opens per request.
pub const SOURCE_FILES_READ_HARD_MAX: u32 = 200_000;

/// Default live source bytes captured per request (64 MiB).
pub const SOURCE_BYTES_READ_DEFAULT_MAX: u64 = 67_108_864;

/// Hard ceiling for live source bytes captured per request (1 GiB).
pub const SOURCE_BYTES_READ_HARD_MAX: u64 = 1_073_741_824;

/// Default source bytes scanned by `phrase`/`near`/`literal` (64 MiB).
pub const POSITIONAL_BYTES_DEFAULT_MAX: u64 = 67_108_864;

/// Hard ceiling for source bytes scanned by `phrase`/`near`/`literal` (1 GiB).
pub const POSITIONAL_BYTES_HARD_MAX: u64 = 1_073_741_824;

/// Default whole-lexeme comparisons in `phrase`/`near`.
pub const POSITIONAL_TOKENS_DEFAULT_MAX: u64 = 1_000_000;

/// Hard ceiling for whole-lexeme comparisons in `phrase`/`near`.
pub const POSITIONAL_TOKENS_HARD_MAX: u64 = 10_000_000;

/// Default verified positional witness hits collected per query.
pub const POSITIONAL_WITNESSES_DEFAULT_MAX: u32 = 1_024;

/// Hard ceiling for verified positional witness hits collected per query.
pub const POSITIONAL_WITNESSES_HARD_MAX: u32 = 10_000;

/// Default intervening tokens allowed between adjacent `phrase` terms.
pub const PHRASE_GAP_DEFAULT: u32 = 0;

/// Hard ceiling for `phrase_gap`.
pub const PHRASE_GAP_MAX: u32 = 4_096;

/// Default inclusive token window for `near` queries.
pub const NEAR_WINDOW_DEFAULT: u32 = 8;

/// Hard ceiling for `near_window`.
pub const NEAR_WINDOW_MAX: u32 = 4_096;

/// Default excerpt packing cost evaluations per request.
pub const CONTEXT_WINDOWS_DEFAULT_MAX: u32 = 10_000;

/// Hard ceiling for excerpt packing cost evaluations per request.
pub const CONTEXT_WINDOWS_HARD_MAX: u32 = 100_000;

/// Default context lines around a search excerpt.
pub const SEARCH_CONTEXT_LINES_DEFAULT: u32 = 2;

/// Hard ceiling for context lines around a search excerpt.
pub const SEARCH_CONTEXT_LINES_MAX: u32 = 10;

/// Hard ceiling for context lines around a `read` slice.
pub const READ_CONTEXT_LINES_MAX: u32 = 50;

/// Maximum OKF-YAML frontmatter nesting depth (matches `tree-sitter-okf`).
pub const FRONTMATTER_DEPTH_MAX: usize = 48;

/// Maximum `MetadataValue` nodes retained per document frontmatter.
pub const FRONTMATTER_VALUES_MAX: usize = 4_096;

/// Maximum YAML alias expansions permitted per document frontmatter.
pub const FRONTMATTER_ALIAS_EXPANSIONS_MAX: usize = 256;

/// Maximum `SourceRegion` windows retained per document.
pub const SOURCE_REGIONS_PER_FILE_MAX: usize = 8_192;

/// Maximum height of one `SourceRegion` window in display lines.
pub const SOURCE_UNIT_LINES_MAX: u32 = 80;

/// Overlap in display lines between consecutive windows of a split block.
pub const SOURCE_UNIT_LINES_OVERLAP: u32 = 8;

/// Maximum complementary scored regions retained per owning concept.
pub const REGIONS_PER_OWNER_MAX: usize = 4;

/// Hard per-pack decompression ceiling for native zstd packs (1 GiB).
pub const PACK_DECOMPRESSED_BYTES_MAX: u64 = 1_073_741_824;

/// Native table delta segment threshold before compaction triggers.
pub const TABLE_DELTA_SEGMENTS_MAX: usize = 16;

/// Minimum configurable uncompressed shard target in bytes (64 KiB).
pub const SHARD_TARGET_RAW_BYTES_MIN: u64 = 65_536;

/// Default uncompressed shard target in bytes (2 MiB).
pub const SHARD_TARGET_RAW_BYTES_DEFAULT: u64 = 2_097_152;

/// Hard ceiling for uncompressed shard target in bytes (16 MiB).
pub const SHARD_TARGET_RAW_BYTES_MAX: u64 = 16_777_216;

/// Default maximum hash buckets per sharded export.
pub const SHARD_COUNT_DEFAULT_MAX: u32 = 32;

/// Hard ceiling for hash buckets per sharded export (must be a power of two).
pub const SHARD_COUNT_HARD_MAX: u32 = 256;

/// Default parallel shard fetch concurrency.
pub const SHARD_CONCURRENCY_DEFAULT: u32 = 6;

/// Hard ceiling for parallel shard fetch concurrency.
pub const SHARD_CONCURRENCY_MAX: u32 = 16;

/// Hard per-shard decompression ceiling checked before inflation (32 MiB).
pub const SHARD_DECOMPRESSED_BYTES_MAX: u64 = 33_554_432;

/// Hard uncompressed ceiling for single-file `OSNP` or aggregate sharded snapshots (256 MiB).
pub const SNAPSHOT_BYTES_MAX: u64 = 268_435_456;

/// Maximum retry attempts for bounded store pointer selection loops.
pub const POINTER_SELECT_RETRIES_MAX: usize = 8;

/// Maximum changed paths surfaced inline inside `StalenessReport` before summarizing omissions.
pub const STALENESS_CHANGED_PATHS_MAX: usize = 64;

/// Maximum diagnostics retained per single document.
pub const DIAGNOSTICS_PER_DOCUMENT_MAX: usize = 256;

// Compile-time invariants verifying every paired default <= ceiling and structural rules.
const _: () = {
    assert!(RESPONSE_BYTES_MIN <= RESPONSE_BYTES_MAX);
    assert!(SEARCH_RESULTS_LIMIT_DEFAULT <= SEARCH_RESULTS_LIMIT_MAX);
    assert!(LOOKUP_RESULTS_LIMIT_DEFAULT <= LOOKUP_RESULTS_LIMIT_MAX);
    assert!(DIAGNOSTICS_RESULTS_LIMIT_DEFAULT <= DIAGNOSTICS_RESULTS_LIMIT_MAX);
    assert!(DOCUMENT_BYTES_DEFAULT_MAX <= DOCUMENT_BYTES_HARD_MAX);
    assert!(LINKS_PER_DOCUMENT_DEFAULT_MAX <= LINKS_PER_DOCUMENT_HARD_MAX);
    assert!(CORPUS_FILES_MAX <= CORPUS_WALK_ENTRIES_MAX);
    assert!(TRAVERSAL_DEPTH_DEFAULT <= TRAVERSAL_DEPTH_MAX);
    assert!(GRAPH_WORK_NODES_DEFAULT_MAX <= GRAPH_WORK_NODES_HARD_MAX);
    assert!(GRAPH_WORK_EDGES_DEFAULT_MAX <= GRAPH_WORK_EDGES_HARD_MAX);
    assert!(RETURNED_EDGES_DEFAULT_MAX <= RETURNED_EDGES_HARD_MAX);
    assert!(OCCURRENCES_WORK_DEFAULT_MAX <= OCCURRENCES_WORK_HARD_MAX);
    assert!(METADATA_CANDIDATES_DEFAULT_MAX <= METADATA_CANDIDATES_HARD_MAX);
    assert!(LEXICAL_POSTINGS_DEFAULT_MAX <= LEXICAL_POSTINGS_HARD_MAX);
    assert!(DICTIONARY_ENTRIES_DEFAULT_MAX <= DICTIONARY_ENTRIES_HARD_MAX);
    assert!(SOURCE_FILES_READ_DEFAULT_MAX <= SOURCE_FILES_READ_HARD_MAX);
    assert!(SOURCE_BYTES_READ_DEFAULT_MAX <= SOURCE_BYTES_READ_HARD_MAX);
    assert!(POSITIONAL_BYTES_DEFAULT_MAX <= POSITIONAL_BYTES_HARD_MAX);
    assert!(POSITIONAL_TOKENS_DEFAULT_MAX <= POSITIONAL_TOKENS_HARD_MAX);
    assert!(POSITIONAL_WITNESSES_DEFAULT_MAX <= POSITIONAL_WITNESSES_HARD_MAX);
    #[allow(clippy::absurd_extreme_comparisons)]
    // Compile-time guard if PHRASE_GAP_DEFAULT is raised above zero.
    {
        assert!(PHRASE_GAP_DEFAULT <= PHRASE_GAP_MAX);
    }
    assert!(NEAR_WINDOW_DEFAULT <= NEAR_WINDOW_MAX);
    assert!(CONTEXT_WINDOWS_DEFAULT_MAX <= CONTEXT_WINDOWS_HARD_MAX);
    assert!(SEARCH_CONTEXT_LINES_DEFAULT <= SEARCH_CONTEXT_LINES_MAX);
    assert!(SEARCH_CONTEXT_LINES_MAX <= READ_CONTEXT_LINES_MAX);
    assert!(SOURCE_UNIT_LINES_OVERLAP < SOURCE_UNIT_LINES_MAX);
    assert!(SHARD_TARGET_RAW_BYTES_MIN <= SHARD_TARGET_RAW_BYTES_DEFAULT);
    assert!(SHARD_TARGET_RAW_BYTES_DEFAULT <= SHARD_TARGET_RAW_BYTES_MAX);
    assert!(SHARD_COUNT_DEFAULT_MAX <= SHARD_COUNT_HARD_MAX);
    assert!(SHARD_COUNT_HARD_MAX.is_power_of_two());
    assert!(SHARD_CONCURRENCY_DEFAULT <= SHARD_CONCURRENCY_MAX);
    assert!(SHARD_DECOMPRESSED_BYTES_MAX <= SNAPSHOT_BYTES_MAX);
};
