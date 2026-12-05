//! Pure-Rust in-memory OKF index (`MemoryIndex`) with zero OS or filesystem dependencies,
//! compiling identically on native platforms and `wasm32-unknown-unknown`.

use std::cell::Cell;
use std::marker::PhantomData;

use okf_search_core::id_gen::shard_bucket;
use okf_search_core::sharded::{
    export_sharded_snapshot as core_export_sharded, load_shard_into_store, open_from_shard_manifest,
};
use okf_search_core::snapshot::{decode_snapshot, encode_snapshot};
use okf_search_core::{
    FixedClock, IndexStore, MemoryStore, NullSourceProvider, Projector, ProjectorConfig,
};
use okf_search_parser::OkfParser;
use okf_search_types::{
    BundleKey, BundleRegistration, DocumentInput, FreshnessMode, MutationOp, MutationReport,
    RelativePath, ShardLoadState, ShardedSnapshotBundle, ShardedSnapshotOptions, SnapshotOptions,
    SyncReport, Timestamp,
};

use crate::Result;
use crate::service::SearchService;

/// Pure-Rust in-memory OKF knowledge index (`Send`, explicitly `!Sync`).
///
/// # Concurrency contract
///
/// `MemoryIndex` is `Send` so ownership can move across threads or workers:
///
/// ```rust
/// fn assert_send<T: Send>() {}
/// assert_send::<okf_search::MemoryIndex>();
/// ```
///
/// `MemoryIndex` is explicitly `!Sync` to prevent unsynchronized shared concurrent access:
///
/// ```compile_fail
/// fn assert_sync<T: Sync>() {}
/// assert_sync::<okf_search::MemoryIndex>();
/// ```
pub struct MemoryIndex {
    store: MemoryStore,
    parser: OkfParser,
    clock: FixedClock,
    config: ProjectorConfig,
    freshness: FreshnessMode,
    _not_sync: PhantomData<Cell<()>>,
}

impl Default for MemoryIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryIndex {
    /// Creates an empty `MemoryIndex` with deterministic epoch clock and default projector settings.
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock_and_config(FixedClock::default(), ProjectorConfig::default())
    }

    /// Creates an empty `MemoryIndex` pinned to `instant` for generation timestamps and default `as_of`.
    #[must_use]
    pub fn with_clock(instant: Timestamp) -> Self {
        Self::with_clock_and_config(FixedClock::new(instant), ProjectorConfig::default())
    }

    /// Creates an empty `MemoryIndex` with explicit clock and `ProjectorConfig`.
    #[must_use]
    pub fn with_clock_and_config(clock: FixedClock, config: ProjectorConfig) -> Self {
        use okf_search_core::Clock;
        assert_ne!(clock.now_utc().as_str(), "");
        Self {
            store: MemoryStore::new(),
            parser: OkfParser::new(),
            clock,
            config: ProjectorConfig {
                retain_source_text: true,
                ..config
            },
            freshness: FreshnessMode::Unchecked,
            _not_sync: PhantomData,
        }
    }

    /// Updates the deterministic clock instant used for subsequent mutations and default `as_of`.
    pub fn set_clock(&mut self, instant: Timestamp) {
        assert_ne!(instant.as_str(), "");
        self.clock = FixedClock::new(instant);
    }

    /// Reconstructs a `MemoryIndex` from a verified single-file `OSNP` snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] with `CorruptSnapshot` or `IncompatibleIndex` on verification failure.
    pub fn from_snapshot(snapshot_bytes: &[u8]) -> Result<Self> {
        let state = decode_snapshot(snapshot_bytes)?;
        let clock = FixedClock::new(state.generation.created_at.clone());
        let store = MemoryStore::from_state(state);
        Ok(Self {
            store,
            parser: OkfParser::new(),
            clock,
            config: ProjectorConfig::default(),
            freshness: FreshnessMode::Unchecked,
            _not_sync: PhantomData,
        })
    }

    /// Initializes a progressively hydrating `MemoryIndex` from an `OSNM` `manifest.osnm` buffer.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] with `CorruptSnapshot` or `IncompatibleIndex` if the manifest is invalid.
    pub fn from_shard_manifest(manifest_bytes: &[u8]) -> Result<Self> {
        let store = open_from_shard_manifest(manifest_bytes)?;
        Ok(Self {
            store,
            parser: OkfParser::new(),
            clock: FixedClock::default(),
            config: ProjectorConfig::default(),
            freshness: FreshnessMode::Unchecked,
            _not_sync: PhantomData,
        })
    }

    /// Verifies and hydrates one `.osns` shard frame into this sharded `MemoryIndex`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if the store is not manifest-backed or the shard fails verification.
    pub fn load_shard(&mut self, shard_bytes: &[u8]) -> Result<ShardLoadState> {
        load_shard_into_store(&mut self.store, shard_bytes).map_err(Into::into)
    }

    /// Returns the deterministic hash bucket index for `(bundle, path)` when sharded, else `None`.
    #[must_use]
    pub fn shard_bucket_for(&self, bundle: &BundleKey, path: &RelativePath) -> Option<u32> {
        let manifest = self.store.shard_manifest()?;
        Some(shard_bucket(bundle, path, manifest.shard_count))
    }

    /// Returns the current progressive shard hydration state if initialized from `OSNM`.
    #[must_use]
    pub fn shard_state(&self) -> Option<ShardLoadState> {
        self.store
            .current_state_arc()
            .and_then(|s| s.shard_state.clone())
    }

    /// Registers a new bundle namespace in this index.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] on duplicate `bundle_key` or validation errors.
    pub fn register_bundle(&mut self, bundle: BundleRegistration) -> Result<()> {
        let _report = self.apply_batch(vec![MutationOp::RegisterBundle { bundle }])?;
        Ok(())
    }

    /// Removes a registered bundle namespace and all its derived entities.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if the bundle is not registered.
    pub fn unregister_bundle(&mut self, key: &BundleKey) -> Result<SyncReport> {
        self.apply_batch(vec![MutationOp::UnregisterBundle {
            bundle_key: key.clone(),
        }])
    }

    /// Parses, resolves, and upserts one UTF-8 OKF document with proportional dependent repair.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if `bundle` is unregistered or limits fail.
    pub fn upsert_document(
        &mut self,
        bundle: &BundleKey,
        path: &RelativePath,
        content: &str,
    ) -> Result<MutationReport> {
        self.apply_batch(vec![MutationOp::UpsertDocument {
            bundle_key: bundle.clone(),
            relative_path: path.clone(),
            content: content.to_owned(),
        }])
    }

    /// Removes one document and repairs incoming dependents atomically.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if `bundle` is unregistered.
    pub fn remove_document(
        &mut self,
        bundle: &BundleKey,
        path: &RelativePath,
    ) -> Result<MutationReport> {
        self.apply_batch(vec![MutationOp::RemoveDocument {
            bundle_key: bundle.clone(),
            relative_path: path.clone(),
        }])
    }

    /// Registers or refreshes one non-Markdown local artifact link target.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if `bundle` is unregistered.
    pub fn upsert_artifact(
        &mut self,
        bundle: &BundleKey,
        path: &RelativePath,
    ) -> Result<MutationReport> {
        self.apply_batch(vec![MutationOp::UpsertArtifact {
            bundle_key: bundle.clone(),
            relative_path: path.clone(),
        }])
    }

    /// Removes one non-Markdown local artifact link target.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if `bundle` is unregistered.
    pub fn remove_artifact(
        &mut self,
        bundle: &BundleKey,
        path: &RelativePath,
    ) -> Result<MutationReport> {
        self.apply_batch(vec![MutationOp::RemoveArtifact {
            bundle_key: bundle.clone(),
            relative_path: path.clone(),
        }])
    }

    /// Atomically replaces one bundle's complete document set.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if `bundle` is unregistered.
    pub fn replace_bundle(
        &mut self,
        bundle: &BundleKey,
        documents: Vec<DocumentInput>,
    ) -> Result<MutationReport> {
        self.apply_batch(vec![MutationOp::ReplaceBundle {
            bundle_key: bundle.clone(),
            documents,
        }])
    }

    /// Applies one or more direct mutations in a single atomic generation commit.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if any mutation fails validation.
    #[allow(clippy::needless_pass_by_value)] // Public API signature specified by 05-rust-library-and-cli.md takes Vec<MutationOp>.
    pub fn apply_batch(&mut self, ops: Vec<MutationOp>) -> Result<MutationReport> {
        let mut projector = Projector::new(&self.parser, &self.clock, self.config);
        projector
            .apply_mutations(&mut self.store, &[], &ops)
            .map_err(Into::into)
    }

    /// Exports the current committed generation as a compressed single-file `OSNP` snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] with `NotIndexed` if no generation has been committed yet.
    pub fn export_snapshot(&self, options: SnapshotOptions) -> Result<Vec<u8>> {
        let snap = self.store.snapshot()?;
        encode_snapshot(snap.state(), options).map_err(Into::into)
    }

    /// Exports the current committed generation as a sharded `OSNM` manifest + `.osns` files.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] with `NotIndexed` if no generation has been committed yet.
    pub fn export_sharded_snapshot(
        &self,
        options: ShardedSnapshotOptions,
    ) -> Result<ShardedSnapshotBundle> {
        let snap = self.store.snapshot()?;
        core_export_sharded(snap.state(), options).map_err(Into::into)
    }

    /// Returns a borrowed `SearchService` executing queries over this index.
    #[must_use]
    pub fn search(&self) -> SearchService<'_> {
        static NULL_SOURCE: NullSourceProvider = NullSourceProvider;
        SearchService::new(&self.store, &NULL_SOURCE, &self.clock, self.freshness)
    }

    /// Exposes the underlying committed `GenerationState` snapshot for crate-internal hydration.
    #[cfg(feature = "native-store")]
    pub(crate) fn into_generation_state(self) -> Result<okf_search_core::GenerationState> {
        let snap = self.store.snapshot()?;
        Ok(snap.state().clone())
    }
}
