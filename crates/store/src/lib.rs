//! Native persistent generation store, no-symlink filesystem source provider, and system wall
//! clock adapters implementing `okf_search_core`'s driven ports.

pub mod durable;
pub mod generation;
pub mod packs;
pub mod tables;
pub mod walk;

use std::time::{SystemTime, UNIX_EPOCH};

use okf_search_core::{Clock, CoreError};
use okf_search_types::Timestamp;
use thiserror::Error;

pub use crate::generation::{NativeSnapshot, NativeStore, NativeStoreOptions};
pub use crate::walk::FsSourceProvider;

/// Crate-level error enum for `okf-search-store`.
#[derive(Debug, Error)]
pub enum StoreError {
    /// Core domain or storage error surfaced by native store or filesystem walk operations.
    #[error(transparent)]
    Core(#[from] CoreError),
}

/// Result alias for `okf-search-store`.
pub type Result<T> = std::result::Result<T, StoreError>;

/// Native OS wall-clock adapter implementing `okf_search_core::Clock`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl SystemClock {
    /// Creates a new `SystemClock`.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl Clock for SystemClock {
    fn now_utc(&self) -> Timestamp {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_secs()).ok())
            .unwrap_or(0);
        Timestamp::from_unix_secs(secs)
    }
}
