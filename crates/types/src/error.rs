//! Stable machine-readable error codes, boundary error envelopes, and type validation errors.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

/// Stable machine-readable error code shared across Rust, CLI JSON, and WASM/TypeScript.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Caller-supplied request failed validation.
    InvalidRequest,
    /// Invalid index, bundle, or runtime configuration.
    InvalidConfig,
    /// Exact operation received an ambiguous identifier or target.
    AmbiguousEntity,
    /// Requested entity or document does not exist.
    NotFound,
    /// Store has no committed index generation yet.
    NotIndexed,
    /// Persisted store or snapshot version is incompatible with this binary.
    IncompatibleIndex,
    /// Required source bytes are unavailable (deleted, unreadable, or unloaded shard).
    SourceUnavailable,
    /// Source bytes or metadata changed unexpectedly relative to indexed hash.
    SourceMismatch,
    /// Native disk store metadata, pack, or checksum is corrupt.
    CorruptStore,
    /// Portable `OSNP` snapshot or `OSNS` shard is malformed or fails checksum verification.
    CorruptSnapshot,
    /// Operation was explicitly cancelled before completion.
    Cancelled,
    /// Operation exceeded its configured execution deadline.
    DeadlineExceeded,
    /// Mandatory response metadata alone exceeds the configured byte ceiling.
    ResultBudgetExceeded,
    /// Maintenance operation (`index` / `sync`) ended without full completion.
    IncompleteMaintenance,
    /// Atomic commit rename succeeded, but post-commit durability confirmation failed.
    IndeterminateCommit,
    /// Mutation attempted against a read-only handle.
    ReadOnly,
    /// Underlying operating-system I/O failure.
    IoError,
}

impl ErrorCode {
    /// Returns the canonical `snake_case` wire name for this error code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::InvalidConfig => "invalid_config",
            Self::AmbiguousEntity => "ambiguous_entity",
            Self::NotFound => "not_found",
            Self::NotIndexed => "not_indexed",
            Self::IncompatibleIndex => "incompatible_index",
            Self::SourceUnavailable => "source_unavailable",
            Self::SourceMismatch => "source_mismatch",
            Self::CorruptStore => "corrupt_store",
            Self::CorruptSnapshot => "corrupt_snapshot",
            Self::Cancelled => "cancelled",
            Self::DeadlineExceeded => "deadline_exceeded",
            Self::ResultBudgetExceeded => "result_budget_exceeded",
            Self::IncompleteMaintenance => "incomplete_maintenance",
            Self::IndeterminateCommit => "indeterminate_commit",
            Self::ReadOnly => "read_only",
            Self::IoError => "io_error",
        }
    }
}

/// Structured error payload serialized across CLI JSON and WASM/TypeScript boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorEnvelope {
    /// Machine-readable error category.
    pub code: ErrorCode,
    /// Human-readable diagnostic message without raw corpus contents.
    pub message: String,
    /// Optional structured context fields (path, bundle key, limit, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Map<String, Value>>,
}

impl ErrorEnvelope {
    /// Constructs a validated `ErrorEnvelope` without extra details.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        let message = message.into();
        let trimmed = message.trim();
        let safe_message = if trimmed.is_empty() {
            code.as_str().to_owned()
        } else {
            message
        };
        assert_ne!(safe_message.trim(), "");
        assert_ne!(code.as_str(), "");
        Self {
            code,
            message: safe_message,
            details: None,
        }
    }

    /// Attaches structured detail properties to this envelope.
    #[must_use]
    pub fn with_details(mut self, details: Map<String, Value>) -> Self {
        assert_ne!(self.message.trim(), "");
        self.details = Some(details);
        assert!(self.details.is_some());
        self
    }
}

/// Validation errors returned when constructing canonical value types.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TypeError {
    /// `BundleKey` failed length or character rules.
    #[error("invalid bundle key: {reason}")]
    InvalidBundleKey {
        /// Explanation of why validation failed.
        reason: &'static str,
    },
    /// `RelativePath` failed normalization or boundary safety checks.
    #[error("invalid relative path: {reason}")]
    InvalidRelativePath {
        /// Explanation of why validation failed.
        reason: &'static str,
    },
    /// `ContentHash` failed `<alg>:<64hex>` format checks.
    #[error("invalid content hash: {reason}")]
    InvalidContentHash {
        /// Explanation of why validation failed.
        reason: &'static str,
    },
    /// Opaque entity ID failed `<prefix>_<32hex>` format checks.
    #[error("invalid entity id: {reason}")]
    InvalidEntityId {
        /// Explanation of why validation failed.
        reason: &'static str,
    },
    /// `GenerationId` failed `g-<hex-and-dashes>` format checks.
    #[error("invalid generation id: {reason}")]
    InvalidGenerationId {
        /// Explanation of why validation failed.
        reason: &'static str,
    },
    /// `Timestamp` failed RFC 3339 / ISO 8601 parsing or calendar validation.
    #[error("invalid timestamp: {reason}")]
    InvalidTimestamp {
        /// Explanation of why validation failed.
        reason: &'static str,
    },
    /// `LineSpan` or `SourceSpan` violated ordering or one-based line invariants.
    #[error("invalid source span: {reason}")]
    InvalidSpan {
        /// Explanation of why validation failed.
        reason: &'static str,
    },
}
