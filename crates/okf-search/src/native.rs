//! Disk-backed persistent OKF index (`KnowledgeIndex`) wiring `NativeStore`, `FsSourceProvider`,
//! `OkfParser`, and `SystemClock`.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use okf_search_core::sharded::export_sharded_snapshot as core_export_sharded;
use okf_search_core::snapshot::{decode_snapshot, encode_snapshot};
use okf_search_core::{CoreError, IndexStore, Projector, WorkLimits, WriteBatch};
use okf_search_parser::OkfParser;
use okf_search_store::{FsSourceProvider, NativeStore, NativeStoreOptions, SystemClock};
use okf_search_types::{
    BundleKey, BundleRegistration, DocumentInput, MutationOp, MutationReport, RelativePath,
    ShardRole, ShardedSnapshotBundle, ShardedSnapshotOptions, SnapshotOptions, SyncReport, limits,
};
use tracing::info;

use crate::Result;
use crate::config::{AccessMode, BundleConfig, OpenOptions};
use crate::memory::MemoryIndex;
use crate::service::SearchService;

/// Disk-backed persistent OKF knowledge index (`Send`, explicitly `!Sync`).
///
/// # Concurrency contract
///
/// `KnowledgeIndex` is `Send` so a handle can move between threads:
///
/// ```rust
/// fn assert_send<T: Send>() {}
/// assert_send::<okf_search::KnowledgeIndex>();
/// ```
///
/// `KnowledgeIndex` is explicitly `!Sync` to enforce single-owner handle access (open separate
/// `KnowledgeIndex` handles for concurrent readers):
///
/// ```compile_fail
/// fn assert_sync<T: Sync>() {}
/// assert_sync::<okf_search::KnowledgeIndex>();
/// ```
pub struct KnowledgeIndex {
    store: NativeStore,
    source: FsSourceProvider,
    bundles: Vec<BundleConfig>,
    parser: OkfParser,
    clock: SystemClock,
    options: OpenOptions,
    _not_sync: PhantomData<Cell<()>>,
}

impl KnowledgeIndex {
    /// Opens or initializes a disk-backed `KnowledgeIndex` according to `options`.
    ///
    /// Rejects duplicate `bundle_key` values and overlapping canonical roots with `InvalidConfig`.
    /// In [`AccessMode::ReadOnly`], creates and modifies zero files on disk.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] on configuration, corruption, compatibility, or I/O errors.
    pub fn open(options: OpenOptions) -> Result<Self> {
        options.validate()?;
        let store_dir = options.resolved_store_dir();
        let store_opts = NativeStoreOptions {
            read_only: options.access == AccessMode::ReadOnly,
            retain_source_text: options.retain_source_text,
        };
        let store = NativeStore::open(&store_dir, store_opts)?;
        let source = build_source_provider(&options.bundles, &store_dir)?;

        let mut bundles = options.bundles.clone();
        if bundles.is_empty()
            && let Some(manifest) = store.manifest_header()?
        {
            for reg in manifest.bundles {
                bundles.push(BundleConfig {
                    bundle_key: reg.bundle_key,
                    root: None,
                    root_display: reg.root_display,
                    policy: reg.policy,
                });
            }
        }

        info!(
            store_dir = %store_dir.display(),
            bundles = bundles.len(),
            read_only = store.is_read_only(),
            "opened KnowledgeIndex"
        );
        Ok(Self {
            store,
            source,
            bundles,
            parser: OkfParser::new(),
            clock: SystemClock::new(),
            options,
            _not_sync: PhantomData,
        })
    }

    /// Hydrates a new persistent `KnowledgeIndex` at `store_dir` from a verified `OSNP` snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] on snapshot verification failure, read-only mode, or I/O error.
    pub fn from_snapshot(
        store_dir: impl AsRef<Path>,
        snapshot_bytes: &[u8],
        mut options: OpenOptions,
    ) -> Result<Self> {
        if options.access == AccessMode::ReadOnly {
            return Err(CoreError::ReadOnly {
                message: "cannot hydrate snapshot into a read-only store".to_owned(),
            }
            .into());
        }
        let state = decode_snapshot(snapshot_bytes)?;
        options.store_dir = Some(store_dir.as_ref().to_path_buf());
        let mut index = Self::open(options)?;
        let changed_keys: BTreeSet<_> = state.documents.keys().cloned().collect();
        index.store.publish(WriteBatch {
            state,
            changed_keys,
            removed_keys: BTreeSet::new(),
        })?;
        index.sync_bundles_from_store()?;
        Ok(index)
    }

    /// Hydrates a persistent `KnowledgeIndex` at `store_dir` from an `OSNM` manifest and `.osns`
    /// shard byte frames.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if any manifest or shard frame fails verification or mode is read-only.
    pub fn from_sharded_snapshot(
        store_dir: impl AsRef<Path>,
        manifest_bytes: &[u8],
        shard_frames: &[Vec<u8>],
        mut options: OpenOptions,
    ) -> Result<Self> {
        if options.access == AccessMode::ReadOnly {
            return Err(CoreError::ReadOnly {
                message: "cannot hydrate sharded snapshot into a read-only store".to_owned(),
            }
            .into());
        }
        let mut mem = MemoryIndex::from_shard_manifest(manifest_bytes)?;
        for frame in shard_frames {
            mem.load_shard(frame)?;
        }
        let mut state = mem.into_generation_state()?;
        if let Some(ref ss) = state.shard_state
            && (ss.unloaded_roles.contains(&ShardRole::Meta)
                || ss.unloaded_roles.contains(&ShardRole::Regions))
        {
            return Err(CoreError::corrupt_snapshot(
                "incomplete sharded snapshot: all meta and regions shards are required for import",
            )
            .into());
        }
        let doc_count = u64::try_from(state.documents.len()).unwrap_or(u64::MAX);
        if doc_count != state.generation.counts.documents {
            return Err(CoreError::corrupt_snapshot(format!(
                "incomplete sharded snapshot: loaded {doc_count} documents but manifest declares {}",
                state.generation.counts.documents
            ))
            .into());
        }
        // Clear progressive shard_state once materialized into a full native generation.
        state.shard_state = None;
        options.store_dir = Some(store_dir.as_ref().to_path_buf());
        let mut index = Self::open(options)?;
        let changed_keys: BTreeSet<_> = state.documents.keys().cloned().collect();
        index.store.publish(WriteBatch {
            state,
            changed_keys,
            removed_keys: BTreeSet::new(),
        })?;
        index.sync_bundles_from_store()?;
        Ok(index)
    }

    /// Returns the filesystem directory backing this persistent index store.
    #[must_use]
    pub fn store_dir(&self) -> &Path {
        self.store.store_dir()
    }

    /// Registers a new bundle root (or virtual bundle) on this index.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] on duplicate key, overlapping canonical root, or read-only mode.
    pub fn register_bundle(&mut self, bundle: BundleConfig) -> Result<()> {
        if self.options.access == AccessMode::ReadOnly {
            return Err(CoreError::ReadOnly {
                message: "cannot register bundle on read-only KnowledgeIndex".to_owned(),
            }
            .into());
        }
        if self
            .bundles
            .iter()
            .any(|b| b.bundle_key == bundle.bundle_key)
        {
            return Err(CoreError::invalid_config(format!(
                "bundle_key '{}' is already registered",
                bundle.bundle_key
            ))
            .into());
        }
        let reg = bundle.to_registration(self.options.show_host_paths);
        let mut candidate_bundles = self.bundles.clone();
        candidate_bundles.push(bundle);
        let new_source = build_source_provider(&candidate_bundles, self.store.store_dir())?;
        let regs = self.registrations();
        let mut projector =
            Projector::new(&self.parser, &self.clock, self.options.projector_config());
        projector.apply_mutations(
            &mut self.store,
            &regs,
            &[MutationOp::RegisterBundle { bundle: reg }],
        )?;
        self.bundles = candidate_bundles;
        self.source = new_source;
        Ok(())
    }

    /// Unregisters a bundle namespace and deletes all its derived facts atomically.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if `key` is unregistered or index is read-only.
    pub fn unregister_bundle(&mut self, key: &BundleKey) -> Result<SyncReport> {
        if self.options.access == AccessMode::ReadOnly {
            return Err(CoreError::ReadOnly {
                message: "cannot unregister bundle on read-only KnowledgeIndex".to_owned(),
            }
            .into());
        }
        let regs = self.registrations();
        let mut projector =
            Projector::new(&self.parser, &self.clock, self.options.projector_config());
        let report = projector.apply_mutations(
            &mut self.store,
            &regs,
            &[MutationOp::UnregisterBundle {
                bundle_key: key.clone(),
            }],
        )?;
        self.bundles.retain(|b| b.bundle_key != *key);
        self.source = build_source_provider(&self.bundles, self.store.store_dir())?;
        Ok(report)
    }

    /// Runs a clean full rebuild of all filesystem-backed registered bundles.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] on read-only mode, walk errors, or store write failures.
    pub fn reindex(&mut self) -> Result<SyncReport> {
        if self.options.access == AccessMode::ReadOnly {
            return Err(CoreError::ReadOnly {
                message: "cannot reindex read-only KnowledgeIndex".to_owned(),
            }
            .into());
        }
        let regs = self.registrations();
        let mut projector =
            Projector::new(&self.parser, &self.clock, self.options.projector_config());
        projector
            .reindex(
                &mut self.store,
                &self.source,
                &regs,
                maintenance_work_limits(),
            )
            .map_err(Into::into)
    }

    /// Runs an incremental proportional sync across all filesystem-backed registered bundles.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] on read-only mode, incompatible index, or store write failures.
    pub fn sync(&mut self) -> Result<SyncReport> {
        if self.options.access == AccessMode::ReadOnly {
            return Err(CoreError::ReadOnly {
                message: "cannot sync read-only KnowledgeIndex".to_owned(),
            }
            .into());
        }
        let regs = self.registrations();
        let mut projector =
            Projector::new(&self.parser, &self.clock, self.options.projector_config());
        projector
            .sync(
                &mut self.store,
                &self.source,
                &regs,
                maintenance_work_limits(),
            )
            .map_err(Into::into)
    }

    /// Reloads the committed `CURRENT` generation from disk, returning `true` if the generation changed.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] on store corruption or version incompatibility.
    pub fn refresh(&mut self) -> Result<bool> {
        let before = self.store.generation()?;
        self.store.refresh()?;
        let after = self.store.generation()?;
        Ok(before != after)
    }

    /// Inserts or updates one UTF-8 OKF document directly in the persistent store.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if read-only or `bundle` is unregistered.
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
    /// Returns [`crate::Error`] if read-only or `bundle` is unregistered.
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
    /// Returns [`crate::Error`] if read-only or `bundle` is unregistered.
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
    /// Returns [`crate::Error`] if read-only or `bundle` is unregistered.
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
    /// Returns [`crate::Error`] if read-only or `bundle` is unregistered.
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
    /// Returns [`crate::Error`] if read-only or any mutation fails validation.
    #[allow(clippy::needless_pass_by_value)] // Public API signature specified by 05-rust-library-and-cli.md takes Vec<MutationOp>.
    pub fn apply_batch(&mut self, ops: Vec<MutationOp>) -> Result<MutationReport> {
        if self.options.access == AccessMode::ReadOnly {
            return Err(CoreError::ReadOnly {
                message: "cannot mutate read-only KnowledgeIndex".to_owned(),
            }
            .into());
        }
        let regs = self.registrations();
        let mut projector =
            Projector::new(&self.parser, &self.clock, self.options.projector_config());
        let report = projector.apply_mutations(&mut self.store, &regs, &ops)?;
        // Synchronize in-memory bundle/source registries when a batch registers or unregisters bundles.
        let mut bundles_changed = false;
        for op in &ops {
            match op {
                MutationOp::RegisterBundle { bundle } => {
                    if !self
                        .bundles
                        .iter()
                        .any(|b| b.bundle_key == bundle.bundle_key)
                    {
                        self.bundles.push(BundleConfig {
                            bundle_key: bundle.bundle_key.clone(),
                            root: None,
                            root_display: bundle.root_display.clone(),
                            policy: bundle.policy.clone(),
                        });
                        bundles_changed = true;
                    }
                }
                MutationOp::UnregisterBundle { bundle_key } => {
                    self.bundles.retain(|b| b.bundle_key != *bundle_key);
                    bundles_changed = true;
                }
                _ => {}
            }
        }
        if bundles_changed {
            self.source = build_source_provider(&self.bundles, self.store.store_dir())?;
        }
        Ok(report)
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

    /// Returns a borrowed `SearchService` executing queries over this persistent index.
    #[must_use]
    pub fn search(&self) -> SearchService<'_> {
        SearchService::new(
            &self.store,
            &self.source,
            &self.clock,
            self.options.freshness,
        )
    }

    fn registrations(&self) -> Vec<BundleRegistration> {
        self.bundles
            .iter()
            .map(|b| b.to_registration(self.options.show_host_paths))
            .collect()
    }

    fn sync_bundles_from_store(&mut self) -> Result<()> {
        if self.bundles.is_empty()
            && let Some(manifest) = self.store.manifest_header()?
        {
            for reg in manifest.bundles {
                self.bundles.push(BundleConfig {
                    bundle_key: reg.bundle_key,
                    root: None,
                    root_display: reg.root_display,
                    policy: reg.policy,
                });
            }
        }
        Ok(())
    }
}

fn build_source_provider(bundles: &[BundleConfig], store_dir: &Path) -> Result<FsSourceProvider> {
    let mut roots: Vec<(BundleKey, PathBuf)> = Vec::new();
    for b in bundles {
        if let Some(root) = &b.root {
            roots.push((b.bundle_key.clone(), root.clone()));
        }
    }
    FsSourceProvider::new(roots, Some(store_dir.to_path_buf())).map_err(Into::into)
}

/// Work ceilings used by full-corpus `reindex()` / `sync()` maintenance passes so large
/// corpora (e.g., `inkling-research-graph` at 23,818 files) are not truncated at query defaults.
fn maintenance_work_limits() -> WorkLimits {
    WorkLimits {
        source_files_max: limits::SOURCE_FILES_READ_HARD_MAX,
        source_bytes_max: limits::SOURCE_BYTES_READ_HARD_MAX,
        ..WorkLimits::default()
    }
}
