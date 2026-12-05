//! Embeddable OKF v0.2 knowledge search library facade.
//!
//! - With default feature `native-store`, exposes both disk-backed [`KnowledgeIndex`] and pure-Rust
//!   [`MemoryIndex`].
//! - With `--no-default-features`, compiles cleanly on `wasm32-unknown-unknown` with zero OS,
//!   filesystem, or C dependencies.

pub mod config;
pub mod memory;
#[cfg(feature = "native-store")]
pub mod native;
pub mod service;

use okf_search_core::CoreError;
use thiserror::Error;

pub use okf_search_core::{ProjectorConfig, WorkLimits};
pub use okf_search_types as types;
pub use okf_search_types::*;

pub use crate::config::{AccessMode, BundleConfig, ConfigFile, OpenOptions};
pub use crate::memory::MemoryIndex;
#[cfg(feature = "native-store")]
pub use crate::native::KnowledgeIndex;
pub use crate::service::SearchService;

/// Unified public error type returned by `okf-search` operations.
#[derive(Debug, Error)]
pub enum Error {
    /// Core domain, parser, snapshot, or storage error.
    #[error(transparent)]
    Core(#[from] CoreError),
    /// Validation error parsing canonical identifiers, paths, or timestamps.
    #[error(transparent)]
    Type(#[from] TypeError),
}

impl Error {
    /// Returns the canonical wire `ErrorCode` for this error.
    #[must_use]
    pub const fn code(&self) -> ErrorCode {
        match self {
            Self::Core(err) => err.code(),
            Self::Type(_) => ErrorCode::InvalidRequest,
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

    /// Serializes this error as compact canonical JSON matching `ErrorEnvelope`.
    #[must_use]
    pub fn to_json_string(&self) -> String {
        let env = self.to_envelope();
        serde_json::to_string(&env).unwrap_or_else(|_| {
            r#"{"code":"io_error","message":"failed serializing error envelope"}"#.to_owned()
        })
    }
}

/// Result alias for `okf-search`.
pub type Result<T> = std::result::Result<T, Error>;
