//! Typed errors for `okf-search-core` and parser adapters.

use okf_search_types::{ErrorCode, ErrorEnvelope, TypeError};
use thiserror::Error;

/// Error returned by a `DocumentParser` when hard resource limits or invariants fail.
///
/// Ordinary Markdown or YAML syntax issues emit `Diagnostic` records rather than `ParseError`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParseError {
    /// Document exceeded configured `ParseLimits` and was quarantined.
    #[error("document exceeded parse limit ({limit_name}): {detail}")]
    LimitExceeded {
        /// Declared limit name that fired.
        limit_name: &'static str,
        /// Concise diagnostic detail without corpus content.
        detail: String,
    },
    /// Internal parser contract violation.
    #[error("parser invariant violation: {detail}")]
    Internal {
        /// Description of the violated invariant.
        detail: String,
    },
}

/// Canonical error enum for all domain core operations.
#[derive(Debug, Error)]
pub enum CoreError {
    /// Caller request failed validation against domain rules or hard ceilings.
    #[error("invalid request: {message}")]
    InvalidRequest {
        /// Concise error explanation.
        message: String,
    },
    /// Invalid bundle, policy, or engine configuration.
    #[error("invalid config: {message}")]
    InvalidConfig {
        /// Concise error explanation.
        message: String,
    },
    /// Exact operation matched multiple distinct entities.
    #[error("ambiguous entity: {message}")]
    AmbiguousEntity {
        /// Concise error explanation.
        message: String,
    },
    /// Requested entity, bundle, or document does not exist.
    #[error("not found: {message}")]
    NotFound {
        /// Concise error explanation.
        message: String,
    },
    /// Store has no committed index generation yet.
    #[error("index has no committed generation: {message}")]
    NotIndexed {
        /// Concise error explanation.
        message: String,
    },
    /// Persisted store or snapshot version vector is incompatible.
    #[error("incompatible index: {message}")]
    IncompatibleIndex {
        /// Concise error explanation.
        message: String,
    },
    /// Required source bytes are unavailable (deleted, unattached provider, or unloaded shard).
    #[error("source unavailable: {message}")]
    SourceUnavailable {
        /// Concise error explanation.
        message: String,
    },
    /// Live source metadata or bytes drifted unexpectedly mid-request.
    #[error("source mismatch: {message}")]
    SourceMismatch {
        /// Concise error explanation.
        message: String,
    },
    /// Native disk store checksum, format, or structural corruption detected.
    #[error("corrupt store: {message}")]
    CorruptStore {
        /// Concise error explanation.
        message: String,
    },
    /// Portable `OSNP` snapshot or `OSNS` shard failed format or BLAKE3 verification.
    #[error("corrupt snapshot: {message}")]
    CorruptSnapshot {
        /// Concise error explanation.
        message: String,
    },
    /// Operation was explicitly cancelled.
    #[error("operation cancelled: {message}")]
    Cancelled {
        /// Concise error explanation.
        message: String,
    },
    /// Operation exceeded its configured deadline.
    #[error("deadline exceeded: {message}")]
    DeadlineExceeded {
        /// Concise error explanation.
        message: String,
    },
    /// Mandatory envelope metadata alone exceeded the response byte ceiling.
    #[error("result budget exceeded: {message}")]
    ResultBudgetExceeded {
        /// Concise error explanation.
        message: String,
    },
    /// Maintenance operation (`index` / `sync`) ended without full completion.
    #[error("incomplete maintenance: {message}")]
    IncompleteMaintenance {
        /// Concise error explanation.
        message: String,
    },
    /// Atomic commit swap succeeded, but post-commit durability confirmation failed.
    #[error("indeterminate commit: {message}")]
    IndeterminateCommit {
        /// Concise error explanation.
        message: String,
    },
    /// Mutation attempted on a read-only handle.
    #[error("read-only store: {message}")]
    ReadOnly {
        /// Concise error explanation.
        message: String,
    },
    /// Underlying I/O error surfaced by a driven adapter.
    #[error("io error: {message}")]
    IoError {
        /// Concise error explanation.
        message: String,
    },
}

impl CoreError {
    /// Returns the canonical wire `ErrorCode` for this error.
    #[must_use]
    pub const fn code(&self) -> ErrorCode {
        match self {
            Self::InvalidRequest { .. } => ErrorCode::InvalidRequest,
            Self::InvalidConfig { .. } => ErrorCode::InvalidConfig,
            Self::AmbiguousEntity { .. } => ErrorCode::AmbiguousEntity,
            Self::NotFound { .. } => ErrorCode::NotFound,
            Self::NotIndexed { .. } => ErrorCode::NotIndexed,
            Self::IncompatibleIndex { .. } => ErrorCode::IncompatibleIndex,
            Self::SourceUnavailable { .. } => ErrorCode::SourceUnavailable,
            Self::SourceMismatch { .. } => ErrorCode::SourceMismatch,
            Self::CorruptStore { .. } => ErrorCode::CorruptStore,
            Self::CorruptSnapshot { .. } => ErrorCode::CorruptSnapshot,
            Self::Cancelled { .. } => ErrorCode::Cancelled,
            Self::DeadlineExceeded { .. } => ErrorCode::DeadlineExceeded,
            Self::ResultBudgetExceeded { .. } => ErrorCode::ResultBudgetExceeded,
            Self::IncompleteMaintenance { .. } => ErrorCode::IncompleteMaintenance,
            Self::IndeterminateCommit { .. } => ErrorCode::IndeterminateCommit,
            Self::ReadOnly { .. } => ErrorCode::ReadOnly,
            Self::IoError { .. } => ErrorCode::IoError,
        }
    }

    /// Converts this error into the canonical boundary `ErrorEnvelope`.
    #[must_use]
    pub fn to_envelope(&self) -> ErrorEnvelope {
        let code = self.code();
        let envelope = ErrorEnvelope::new(code, self.to_string());
        assert_eq!(envelope.code, code);
        assert_ne!(envelope.message.trim(), "");
        envelope
    }

    /// Convenience constructor for `CoreError::InvalidRequest`.
    #[must_use]
    pub fn invalid_request(message: impl Into<String>) -> Self {
        let message = message.into();
        assert_ne!(message.trim(), "");
        Self::InvalidRequest { message }
    }

    /// Convenience constructor for `CoreError::InvalidConfig`.
    #[must_use]
    pub fn invalid_config(message: impl Into<String>) -> Self {
        let message = message.into();
        assert_ne!(message.trim(), "");
        Self::InvalidConfig { message }
    }

    /// Convenience constructor for `CoreError::CorruptSnapshot`.
    #[must_use]
    pub fn corrupt_snapshot(message: impl Into<String>) -> Self {
        let message = message.into();
        assert_ne!(message.trim(), "");
        Self::CorruptSnapshot { message }
    }
}

impl From<TypeError> for CoreError {
    fn from(value: TypeError) -> Self {
        Self::InvalidRequest {
            message: value.to_string(),
        }
    }
}
