//! Explicit truncation notices and honest count-precision representations.

use serde::{Deserialize, Serialize};

/// Category of a resource or work cap that omitted items, evidence, or search work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TruncationKind {
    /// Serialized response byte budget fired.
    Bytes,
    /// Returned result item count limit fired.
    Results,
    /// Metadata candidate admission limit fired.
    Candidates,
    /// Inverted postings scan limit fired.
    Postings,
    /// Prefix dictionary expansion limit fired.
    DictionaryEntries,
    /// Visited graph node budget fired.
    Nodes,
    /// Examined graph adjacency budget fired.
    Edges,
    /// Returned graph edge limit fired.
    ReturnedEdges,
    /// Raw occurrence inspection limit fired.
    Occurrences,
    /// Live source file open limit fired.
    SourceFiles,
    /// Live source byte read limit fired.
    SourceBytes,
    /// Excerpt context window evaluation limit fired.
    ContextWindows,
    /// Filesystem walk entry limit fired.
    WalkEntries,
    /// Positional byte scan limit fired.
    PositionalBytes,
    /// Positional token comparison limit fired.
    PositionalTokens,
    /// Positional witness hit limit fired.
    PositionalWitnesses,
    /// Frontmatter metadata value node limit fired.
    MetadataValues,
    /// Diagnostic emission limit fired.
    Diagnostics,
    /// Per-file source region limit fired.
    SourceRegions,
    /// One or more required sharded snapshot roles are not yet loaded.
    UnloadedShards,
}

/// Explicit notice emitted whenever a resource or work cap omits items, evidence, or work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Truncation {
    /// Which limit category fired.
    pub kind: TruncationKind,
    /// Configured bound value that was reached.
    pub limit: u64,
    /// Exact count of omitted items when known (`>= 1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omitted: Option<u64>,
    /// Concise explanation of what was truncated.
    pub message: String,
}

impl Truncation {
    /// Constructs a `Truncation` notice with an optional exact omitted count (`>= 1`).
    #[must_use]
    pub fn new(
        kind: TruncationKind,
        limit: u64,
        omitted: Option<u64>,
        message: impl Into<String>,
    ) -> Self {
        let message = message.into();
        assert_ne!(message.trim(), "");
        let normalized_omitted = match omitted {
            Some(0) => None,
            other => other,
        };
        if let Some(count) = normalized_omitted {
            assert!(count >= 1);
        }
        Self {
            kind,
            limit,
            omitted: normalized_omitted,
            message,
        }
    }
}

/// Explicit precision tag for match and diagnostic totals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CountPrecision {
    /// Complete evaluation observed this exact count.
    Exact {
        /// Exact total count.
        value: u64,
    },
    /// Work truncation stopped evaluation after observing at least this many matches.
    AtLeast {
        /// Guaranteed lower bound on the total count.
        value: u64,
    },
    /// Total count could not be bounded (for example, unloaded shards or early cap).
    Unknown,
}
