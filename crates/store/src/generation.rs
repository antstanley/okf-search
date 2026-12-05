//! Native persistent generation store (`NativeStore` + `NativeSnapshot`) implementing
//! `okf_search_core::{IndexStore, IndexSnapshot}` with atomic `CURRENT` commits, shared reader
//! leases, `OSR1` content-addressed packs, table compaction, and safe garbage collection.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use okf_search_core::body_index::BodyIndex;
use okf_search_core::dependencies::{DependencyRecord, ReverseDependencyIndex};
use okf_search_core::metadata_index::MetadataIndex;
use okf_search_core::{
    CachedQueryIndexes, CoreError, DependencyLookup, DocumentFacts, FactRetention,
    FileManifestEntry, GenerationState, IndexManifestHeader, IndexSnapshot, IndexStore,
    IndexedDocument, PublishOutcome, RegionTerms, WriteBatch,
};
use okf_search_types::limits::{POINTER_SELECT_RETRIES_MAX, STORE_FORMAT_VERSION};
use okf_search_types::{
    Concept, DocumentKey, DocumentRecord, FootnoteDefinition, GenerationId, IndexGeneration,
    ReferenceOccurrence, RelationEdge, Section, ShardLoadState, SourceDeclaration, SourceRegion,
    Timestamp, VersionVector,
};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::durable::{
    ExclusiveLockGuard, SharedLeaseGuard, sync_dir, sync_file, try_lock_lease_for_reclaim,
    write_atomic_checked_commit, write_staged_atomic,
};
use crate::packs::{
    ObjectCategory, ensure_object_dirs, is_hex_64, read_pack, sync_object_dirs, write_pack,
};
use crate::tables::{DocObjectRefs, TablesManifest, materialize_doc_table, publish_table_update};

static GEN_SEQ: AtomicU64 = AtomicU64::new(1);

/// Configuration options for opening a `NativeStore`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeStoreOptions {
    /// When `true`, never creates files, compacts, reclaims, or mutates disk state.
    pub read_only: bool,
    /// When `true`, stores UTF-8 source text inside `objects/sources/<blake3>` packs.
    pub retain_source_text: bool,
}

impl Default for NativeStoreOptions {
    fn default() -> Self {
        Self {
            read_only: false,
            retain_source_text: true,
        }
    }
}

/// Atomic JSON pointer persisted at `<store_dir>/CURRENT`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CurrentPointer {
    store_format: u32,
    generation_id: GenerationId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_generation_id: Option<GenerationId>,
    summary_blake3: String,
    manifest_blake3: String,
    tables_blake3: String,
    objects_blake3: String,
}

/// On-disk JSON encoding of `IndexManifestHeader` using a sorted `Vec<FileManifestEntry>`
/// because JSON object keys must be strings rather than composite `DocumentKey` structs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiskManifestHeader {
    generation_id: GenerationId,
    created_at: Timestamp,
    versions: VersionVector,
    bundles: Vec<okf_search_types::BundleRegistration>,
    counts: okf_search_types::StoreCounts,
    coverage: okf_search_types::Coverage,
    files: Vec<FileManifestEntry>,
    excluded_paths: BTreeMap<okf_search_types::BundleKey, BTreeSet<String>>,
}

impl DiskManifestHeader {
    fn from_header(header: IndexManifestHeader) -> Self {
        Self {
            generation_id: header.generation_id,
            created_at: header.created_at,
            versions: header.versions,
            bundles: header.bundles,
            counts: header.counts,
            coverage: header.coverage,
            files: header.files.into_values().collect(),
            excluded_paths: header.excluded_paths,
        }
    }

    fn into_header(self) -> IndexManifestHeader {
        let mut files = BTreeMap::new();
        for entry in self.files {
            files.insert(entry.key.clone(), entry);
        }
        IndexManifestHeader {
            generation_id: self.generation_id,
            created_at: self.created_at,
            versions: self.versions,
            bundles: self.bundles,
            counts: self.counts,
            coverage: self.coverage,
            files,
            excluded_paths: self.excluded_paths,
        }
    }
}

/// Persisted `objects.json` listing every object pack path referenced by one generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GenerationObjects {
    objects: Vec<String>,
}

/// Serialized payload stored inside `objects/shards/<blake3>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShardPackPayload {
    record: DocumentRecord,
    concept: Option<Concept>,
    sections: Vec<Section>,
    sources: Vec<SourceDeclaration>,
    footnotes: Vec<FootnoteDefinition>,
    occurrences: Vec<ReferenceOccurrence>,
    edges: Vec<RelationEdge>,
    modified_at: Option<Timestamp>,
}

/// Serialized payload stored inside `objects/sources/<blake3>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourcePackPayload {
    regions: Vec<SourceRegion>,
    #[serde(default)]
    region_terms: Vec<RegionTerms>,
    source_text: Option<String>,
}

struct VerifiedGeneration {
    pointer: CurrentPointer,
    lease: SharedLeaseGuard,
    summary: IndexGeneration,
    manifest: IndexManifestHeader,
    tables: TablesManifest,
    doc_refs: BTreeMap<DocumentKey, DocObjectRefs>,
}

/// Generation-pinned snapshot holding an OS shared flock on `<gen_dir>/lease`.
#[derive(Debug)]
pub struct NativeSnapshot {
    _lease: SharedLeaseGuard,
    state: Arc<GenerationState>,
    indexes: Arc<CachedQueryIndexes>,
}

impl IndexSnapshot for NativeSnapshot {
    fn generation(&self) -> &IndexGeneration {
        &self.state.generation
    }

    fn state(&self) -> &GenerationState {
        &self.state
    }

    fn metadata_index(&self) -> &MetadataIndex {
        self.indexes.metadata(&self.state)
    }

    fn body_index(&self) -> &BodyIndex {
        self.indexes.body(&self.state)
    }
}

/// Native persistent generation store implementing `okf_search_core::IndexStore`.
#[derive(Debug)]
pub struct NativeStore {
    root: PathBuf,
    options: NativeStoreOptions,
    disabled_indeterminate: bool,
    #[cfg(test)]
    fail_post_rename_sync: bool,
    current_pointer: Option<CurrentPointer>,
    pinned_lease: Option<SharedLeaseGuard>,
    summary: Option<IndexGeneration>,
    manifest: Option<IndexManifestHeader>,
    tables: Option<TablesManifest>,
    doc_refs: BTreeMap<DocumentKey, DocObjectRefs>,
    deps: OnceLock<ReverseDependencyIndex>,
    cached_snapshot: OnceLock<(Arc<GenerationState>, Arc<CachedQueryIndexes>)>,
}

impl NativeStore {
    /// Opens or initializes a `NativeStore` at `store_dir`.
    ///
    /// In `read_only` mode, never creates directories, lock files, or lease files.
    ///
    /// # Errors
    ///
    /// Returns `CoreError::CorruptStore`, `CoreError::IncompatibleIndex`, or `CoreError::IoError`.
    pub fn open(
        store_dir: impl Into<PathBuf>,
        options: NativeStoreOptions,
    ) -> Result<Self, CoreError> {
        let root = store_dir.into();
        assert_ne!(root.as_os_str().len(), 0);
        if !options.read_only {
            fs::create_dir_all(&root).map_err(|e| CoreError::IoError {
                message: format!("failed creating store dir '{}': {e}", root.display()),
            })?;
            ensure_object_dirs(&root.join("objects"))?;
            fs::create_dir_all(root.join("generations")).map_err(|e| CoreError::IoError {
                message: format!("failed creating generations dir: {e}"),
            })?;
        }
        let mut store = Self {
            root,
            options,
            disabled_indeterminate: false,
            #[cfg(test)]
            fail_post_rename_sync: false,
            current_pointer: None,
            pinned_lease: None,
            summary: None,
            manifest: None,
            tables: None,
            doc_refs: BTreeMap::new(),
            deps: OnceLock::new(),
            cached_snapshot: OnceLock::new(),
        };
        store.refresh()?;
        Ok(store)
    }

    /// Returns the filesystem directory backing this store.
    #[must_use]
    pub fn store_dir(&self) -> &Path {
        &self.root
    }

    /// Returns `true` if this store handle was opened read-only.
    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        self.options.read_only
    }

    /// Reloads the committed `CURRENT` generation pointer and verified metadata from disk.
    ///
    /// # Errors
    ///
    /// Returns `CoreError::CorruptStore`, `CoreError::IncompatibleIndex`, or `CoreError::IoError`.
    pub fn refresh(&mut self) -> Result<(), CoreError> {
        if self.disabled_indeterminate {
            return Err(CoreError::IndeterminateCommit {
                message: "store handle disabled after indeterminate commit; reopen store"
                    .to_owned(),
            });
        }
        let current_path = self.root.join("CURRENT");
        if !current_path.exists() {
            self.clear_cached_state();
            return Ok(());
        }

        let verified = self.select_and_verify_current()?;
        debug!(
            generation = %verified.pointer.generation_id,
            docs = verified.doc_refs.len(),
            "loaded native store generation"
        );
        self.current_pointer = Some(verified.pointer);
        self.pinned_lease = Some(verified.lease);
        self.summary = Some(verified.summary);
        self.manifest = Some(verified.manifest);
        self.tables = Some(verified.tables);
        self.doc_refs = verified.doc_refs;
        self.deps = OnceLock::new();
        self.cached_snapshot = OnceLock::new();
        Ok(())
    }

    fn clear_cached_state(&mut self) {
        self.current_pointer = None;
        self.pinned_lease = None;
        self.summary = None;
        self.manifest = None;
        self.tables = None;
        self.doc_refs.clear();
        self.deps = OnceLock::new();
        self.cached_snapshot = OnceLock::new();
    }

    fn select_and_verify_current(&self) -> Result<VerifiedGeneration, CoreError> {
        let current_path = self.root.join("CURRENT");
        for _attempt in 0..POINTER_SELECT_RETRIES_MAX {
            let ptr = read_current_pointer(&current_path)?;
            let gen_dir = self
                .root
                .join("generations")
                .join(ptr.generation_id.as_str());
            let lease_path = gen_dir.join("lease");
            let lease = match SharedLeaseGuard::acquire_existing(&lease_path) {
                Ok(guard) => guard,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    // Generation may have been swapped between reading CURRENT and opening lease.
                    let latest = read_current_pointer(&current_path)?;
                    if latest.generation_id != ptr.generation_id {
                        continue;
                    }
                    return Err(CoreError::CorruptStore {
                        message: format!(
                            "missing lease file for committed generation '{}'",
                            ptr.generation_id
                        ),
                    });
                }
                Err(err) => {
                    return Err(CoreError::IoError {
                        message: format!("failed acquiring shared lease: {err}"),
                    });
                }
            };
            // Re-read CURRENT while holding lease to guarantee no concurrent reclamation race.
            let confirm = read_current_pointer(&current_path)?;
            if confirm.generation_id != ptr.generation_id {
                drop(lease);
                continue;
            }

            let summary: IndexGeneration = read_verified_json(
                &gen_dir.join("summary.json"),
                &ptr.summary_blake3,
                "summary.json",
            )?;
            verify_version_compatibility(&summary.versions)?;
            let disk_manifest: DiskManifestHeader = read_verified_json(
                &gen_dir.join("manifest.json"),
                &ptr.manifest_blake3,
                "manifest.json",
            )?;
            let manifest = disk_manifest.into_header();
            let tables: TablesManifest = read_verified_json(
                &gen_dir.join("tables.json"),
                &ptr.tables_blake3,
                "tables.json",
            )?;
            let _objects: GenerationObjects = read_verified_json(
                &gen_dir.join("objects.json"),
                &ptr.objects_blake3,
                "objects.json",
            )?;
            let doc_refs = materialize_doc_table(&self.root.join("objects"), &tables)?;
            if summary.generation_id != ptr.generation_id {
                return Err(CoreError::CorruptStore {
                    message: format!(
                        "summary.json generation_id '{}' does not match CURRENT '{}'",
                        summary.generation_id, ptr.generation_id
                    ),
                });
            }
            if manifest.generation_id != ptr.generation_id {
                return Err(CoreError::CorruptStore {
                    message: format!(
                        "manifest.json generation_id '{}' does not match CURRENT '{}'",
                        manifest.generation_id, ptr.generation_id
                    ),
                });
            }
            return Ok(VerifiedGeneration {
                pointer: ptr,
                lease,
                summary,
                manifest,
                tables,
                doc_refs,
            });
        }

        Err(CoreError::CorruptStore {
            message: format!(
                "failed to stabilize CURRENT generation after {POINTER_SELECT_RETRIES_MAX} retries"
            ),
        })
    }

    fn reclaim_old_generations(
        &self,
        current_id: &GenerationId,
        previous_id: Option<&GenerationId>,
    ) {
        let gens_dir = self.root.join("generations");
        let Ok(entries) = fs::read_dir(&gens_dir) else {
            return;
        };

        let mut surviving_gen_dirs: Vec<PathBuf> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name == current_id.as_str() || previous_id.is_some_and(|prev| prev.as_str() == name)
            {
                surviving_gen_dirs.push(path);
                continue;
            }
            let lease_path = path.join("lease");
            match try_lock_lease_for_reclaim(&lease_path) {
                Ok(Some(lock_file)) => {
                    if let Err(err) = fs::remove_dir_all(&path) {
                        warn!(gen_dir = %name, error = %err, "failed removing retired generation");
                        surviving_gen_dirs.push(path);
                    } else {
                        debug!(gen_dir = %name, "reclaimed retired generation");
                    }
                    drop(lock_file);
                }
                Ok(None) => {
                    // Active reader holds a shared lease on this generation — preserve it!
                    surviving_gen_dirs.push(path);
                }
                Err(err) => {
                    warn!(gen_dir = %name, error = %err, "skipping reclaim due to lease error");
                    surviving_gen_dirs.push(path);
                }
            }
        }

        let live_objects = collect_surviving_objects(&surviving_gen_dirs);
        sweep_unreferenced_objects(&self.root.join("objects"), &live_objects);
    }

    fn publish_internal(
        &mut self,
        batch: WriteBatch,
        retention: Option<&FactRetention>,
    ) -> Result<PublishOutcome, CoreError> {
        if self.options.read_only {
            return Err(CoreError::ReadOnly {
                message: "cannot publish generation on read-only NativeStore".to_owned(),
            });
        }
        if self.disabled_indeterminate {
            return Err(CoreError::IndeterminateCommit {
                message: "store handle disabled after indeterminate commit; reopen store"
                    .to_owned(),
            });
        }

        let _writer_lock = ExclusiveLockGuard::acquire(&self.root.join("lock")).map_err(|e| {
            CoreError::IoError {
                message: format!("failed acquiring store writer lock: {e}"),
            }
        })?;

        // Refresh under writer lock so previous pointer & doc_refs reflect latest on-disk state.
        self.refresh()?;

        let objects_root = self.root.join("objects");
        ensure_object_dirs(&objects_root)?;

        let mut next_state = batch.state;
        let gen_id = allocate_generation_id(&self.root, &next_state.generation.created_at)?;
        next_state.generation.generation_id = gen_id.clone();

        let (next_doc_refs, mut objects_written) = write_document_packs(
            &objects_root,
            &next_state,
            &self.doc_refs,
            &batch.changed_keys,
            retention,
            self.options.retain_source_text,
        )?;

        let (next_tables, seg_written, compacted) = publish_table_update(
            &objects_root,
            self.tables.as_ref(),
            &self.doc_refs,
            &next_doc_refs,
        )?;
        objects_written = objects_written.saturating_add(seg_written);
        sync_object_dirs(&objects_root)?;

        let prev_gen_id = self
            .current_pointer
            .as_ref()
            .map(|p| p.generation_id.clone());
        let pointer = stage_generation_dir(
            &self.root,
            &next_state,
            &next_tables,
            &next_doc_refs,
            prev_gen_id.clone(),
        )?;
        self.commit_current_pointer(&pointer)?;
        // Switch writer's own pinned lease to the newly committed generation BEFORE GC reclaim.
        let new_lease_path = self
            .root
            .join("generations")
            .join(gen_id.as_str())
            .join("lease");
        self.pinned_lease = SharedLeaseGuard::acquire_existing(&new_lease_path).ok();
        self.reclaim_old_generations(&gen_id, prev_gen_id.as_ref());

        self.update_in_memory_cache(next_state, pointer, next_tables, next_doc_refs);

        info!(
            generation = %gen_id,
            objects_written,
            compacted,
            "committed native store generation"
        );
        assert_eq!(
            self.current_pointer.as_ref().map(|p| &p.generation_id),
            Some(&gen_id)
        );
        Ok(PublishOutcome {
            generation_id: gen_id,
            objects_written,
            compacted,
        })
    }

    fn update_in_memory_cache(
        &mut self,
        next_state: GenerationState,
        pointer: CurrentPointer,
        next_tables: TablesManifest,
        next_doc_refs: BTreeMap<DocumentKey, DocObjectRefs>,
    ) {
        let mut deps_index = ReverseDependencyIndex::default();
        for (doc_key, doc) in &next_state.documents {
            deps_index.insert_record(doc_key, &doc.dependencies);
        }
        let manifest_hdr = next_state.manifest_header();
        let gen_summary = next_state.generation.clone();
        let mut cached_state = GenerationState {
            generation: next_state.generation,
            excluded_paths: next_state.excluded_paths,
            documents: next_state.documents,
            facts: BTreeMap::new(),
            shard_state: None,
        };
        if !self.options.retain_source_text {
            for doc in cached_state.documents.values_mut() {
                doc.source_text = None;
            }
        }
        self.manifest = Some(manifest_hdr);
        self.summary = Some(gen_summary);
        self.current_pointer = Some(pointer);
        self.tables = Some(next_tables);
        self.doc_refs = next_doc_refs;
        self.deps = OnceLock::new();
        let _ = self.deps.set(deps_index);
        self.cached_snapshot = OnceLock::new();
        let _ = self
            .cached_snapshot
            .set((Arc::new(cached_state), Arc::new(CachedQueryIndexes::new())));
    }

    fn commit_current_pointer(&mut self, pointer: &CurrentPointer) -> Result<(), CoreError> {
        let pointer_bytes = serde_json::to_vec_pretty(pointer).map_err(|e| CoreError::IoError {
            message: format!("failed serializing CURRENT pointer: {e}"),
        })?;

        #[cfg(test)]
        let fail_post_sync = self.fail_post_rename_sync;
        #[cfg(not(test))]
        let fail_post_sync = false;

        match write_atomic_checked_commit(
            &self.root.join("CURRENT"),
            &pointer_bytes,
            fail_post_sync,
        ) {
            Ok(()) => Ok(()),
            Err((true, err)) => {
                self.disabled_indeterminate = true;
                Err(CoreError::IndeterminateCommit {
                    message: format!(
                        "CURRENT renamed to '{}' but post-commit directory fsync failed: {err}",
                        pointer.generation_id
                    ),
                })
            }
            Err((false, err)) => Err(CoreError::IoError {
                message: format!("failed committing CURRENT pointer: {err}"),
            }),
        }
    }
}

impl IndexStore for NativeStore {
    fn generation(&self) -> Result<Option<GenerationId>, CoreError> {
        if self.disabled_indeterminate {
            return Err(CoreError::IndeterminateCommit {
                message: "store handle disabled after indeterminate commit; reopen store"
                    .to_owned(),
            });
        }
        Ok(self
            .current_pointer
            .as_ref()
            .map(|p| p.generation_id.clone()))
    }

    fn manifest_header(&self) -> Result<Option<IndexManifestHeader>, CoreError> {
        if self.disabled_indeterminate {
            return Err(CoreError::IndeterminateCommit {
                message: "store handle disabled after indeterminate commit; reopen store"
                    .to_owned(),
            });
        }
        Ok(self.manifest.clone())
    }

    fn summary(&self) -> Result<Option<(IndexGeneration, Option<ShardLoadState>)>, CoreError> {
        if self.disabled_indeterminate {
            return Err(CoreError::IndeterminateCommit {
                message: "store handle disabled after indeterminate commit; reopen store"
                    .to_owned(),
            });
        }
        Ok(self.summary.clone().map(|s| (s, None)))
    }

    fn snapshot(&self) -> Result<Box<dyn IndexSnapshot + '_>, CoreError> {
        if self.disabled_indeterminate {
            return Err(CoreError::IndeterminateCommit {
                message: "store handle disabled after indeterminate commit; reopen store"
                    .to_owned(),
            });
        }
        let (Some(ptr), Some(summary), Some(manifest)) = (
            self.current_pointer.as_ref(),
            self.summary.as_ref(),
            self.manifest.as_ref(),
        ) else {
            return Err(CoreError::NotIndexed {
                message: "native store has no committed generation yet".to_owned(),
            });
        };
        let lease_path = self
            .root
            .join("generations")
            .join(ptr.generation_id.as_str())
            .join("lease");
        let lease = SharedLeaseGuard::acquire_existing(&lease_path).map_err(|e| {
            CoreError::CorruptStore {
                message: format!(
                    "failed acquiring shared lease for pinned generation '{}': {e}",
                    ptr.generation_id
                ),
            }
        })?;
        let (state_arc, indexes_arc) = if let Some((s, i)) = self.cached_snapshot.get() {
            (Arc::clone(s), Arc::clone(i))
        } else {
            let objects_root = self.root.join("objects");
            let documents = load_indexed_documents(&objects_root, &self.doc_refs)?;
            let state = Arc::new(GenerationState {
                generation: summary.clone(),
                excluded_paths: manifest.excluded_paths.clone(),
                documents,
                facts: BTreeMap::new(),
                shard_state: None,
            });
            let indexes = Arc::new(CachedQueryIndexes::new());
            let _ = self
                .cached_snapshot
                .set((Arc::clone(&state), Arc::clone(&indexes)));
            (state, indexes)
        };
        Ok(Box::new(NativeSnapshot {
            _lease: lease,
            state: state_arc,
            indexes: indexes_arc,
        }))
    }

    fn dependency_index(&self) -> Result<Option<&dyn DependencyLookup>, CoreError> {
        if self.disabled_indeterminate {
            return Err(CoreError::IndeterminateCommit {
                message: "store handle disabled after indeterminate commit; reopen store"
                    .to_owned(),
            });
        }
        if self.current_pointer.is_none() {
            return Ok(None);
        }
        if let Some(existing) = self.deps.get() {
            return Ok(Some(existing as &dyn DependencyLookup));
        }
        let loaded = load_reverse_deps(&self.root.join("objects"), &self.doc_refs)?;
        let _ = self.deps.set(loaded);
        Ok(self.deps.get().map(|d| d as &dyn DependencyLookup))
    }

    fn extraction_facts(
        &self,
        keys: &BTreeSet<DocumentKey>,
    ) -> Result<BTreeMap<DocumentKey, Arc<DocumentFacts>>, CoreError> {
        if self.disabled_indeterminate {
            return Err(CoreError::IndeterminateCommit {
                message: "store handle disabled after indeterminate commit; reopen store"
                    .to_owned(),
            });
        }
        let objects_root = self.root.join("objects");
        let mut out = BTreeMap::new();
        for key in keys {
            if let Some(refs) = self.doc_refs.get(key)
                && let Some(fact_obj) = &refs.fact_obj
            {
                let raw = read_pack(&objects_root, fact_obj)?;
                let facts: DocumentFacts =
                    serde_json::from_slice(&raw).map_err(|e| CoreError::CorruptStore {
                        message: format!("corrupt facts pack '{fact_obj}': {e}"),
                    })?;
                out.insert(key.clone(), Arc::new(facts));
            }
        }
        assert!(out.len() <= keys.len());
        Ok(out)
    }

    fn publish(&mut self, batch: WriteBatch) -> Result<PublishOutcome, CoreError> {
        self.publish_internal(batch, None)
    }

    fn publish_retaining(
        &mut self,
        batch: WriteBatch,
        retention: &FactRetention,
    ) -> Result<PublishOutcome, CoreError> {
        self.publish_internal(batch, Some(retention))
    }
}

fn allocate_generation_id(
    store_root: &Path,
    created_at: &Timestamp,
) -> Result<GenerationId, CoreError> {
    let epoch = created_at.unix_secs().max(0);
    let pid = std::process::id();
    let gens_dir = store_root.join("generations");
    for _ in 0..10_000u32 {
        let seq = GEN_SEQ.fetch_add(1, Ordering::Relaxed);
        let raw = format!("g-{epoch}-{pid}-{seq}");
        let Ok(id) = GenerationId::parse(raw) else {
            unreachable!("formatted generation id satisfies GenerationId grammar");
        };
        if !gens_dir.join(id.as_str()).exists() {
            return Ok(id);
        }
    }
    Err(CoreError::IoError {
        message: "exhausted unique generation ID allocation attempts".to_owned(),
    })
}

fn read_current_pointer(path: &Path) -> Result<CurrentPointer, CoreError> {
    let bytes = fs::read(path).map_err(|e| CoreError::CorruptStore {
        message: format!("failed reading CURRENT pointer: {e}"),
    })?;
    let ptr: CurrentPointer =
        serde_json::from_slice(&bytes).map_err(|e| CoreError::CorruptStore {
            message: format!("corrupt CURRENT pointer JSON: {e}"),
        })?;
    if ptr.store_format != STORE_FORMAT_VERSION {
        return Err(CoreError::IncompatibleIndex {
            message: format!(
                "store format {} does not match runtime version {STORE_FORMAT_VERSION}",
                ptr.store_format
            ),
        });
    }
    Ok(ptr)
}

fn read_verified_json<T: for<'de> Deserialize<'de>>(
    path: &Path,
    expected_blake3: &str,
    label: &str,
) -> Result<T, CoreError> {
    if !is_hex_64(expected_blake3) {
        return Err(CoreError::CorruptStore {
            message: format!("invalid BLAKE3 digest for {label} in CURRENT"),
        });
    }
    let bytes = fs::read(path).map_err(|e| CoreError::CorruptStore {
        message: format!("missing or unreadable {label}: {e}"),
    })?;
    let actual = blake3::hash(&bytes).to_hex();
    if actual.as_str() != expected_blake3 {
        return Err(CoreError::CorruptStore {
            message: format!("{label} BLAKE3 mismatch: expected {expected_blake3}, got {actual}"),
        });
    }
    serde_json::from_slice(&bytes).map_err(|e| CoreError::CorruptStore {
        message: format!("corrupt {label} JSON: {e}"),
    })
}

fn verify_version_compatibility(persisted: &VersionVector) -> Result<(), CoreError> {
    let current = VersionVector::current();
    if !current.is_store_compatible(persisted) {
        return Err(CoreError::IncompatibleIndex {
            message: format!(
                "persisted store version vector ({}, parser={}, store={}) is incompatible with runtime",
                persisted.okf_profile, persisted.parser_extraction, persisted.store_format
            ),
        });
    }
    Ok(())
}

fn write_document_packs(
    objects_root: &Path,
    state: &GenerationState,
    prev_doc_refs: &BTreeMap<DocumentKey, DocObjectRefs>,
    changed_keys: &BTreeSet<DocumentKey>,
    retention: Option<&FactRetention>,
    retain_source_text: bool,
) -> Result<(BTreeMap<DocumentKey, DocObjectRefs>, u64), CoreError> {
    let mut next_refs = BTreeMap::new();
    let mut written: u64 = 0;

    for (key, doc) in &state.documents {
        let retained_unchanged =
            !changed_keys.contains(key) && retention.is_none_or(|r| r.retained_keys.contains(key));
        let doc_title = doc
            .concept
            .as_ref()
            .map_or_else(|| doc.record.relative_path.as_str(), |c| c.title.as_str());
        if retained_unchanged
            && let Some(prev) = prev_doc_refs.get(key)
            && prev.title == doc_title
            && prev.concept_key == doc.concept.as_ref().map(|c| c.concept_key.clone())
        {
            next_refs.insert(key.clone(), prev.clone());
            continue;
        }

        let shard_payload = ShardPackPayload {
            record: doc.record.clone(),
            concept: doc.concept.clone(),
            sections: doc.sections.clone(),
            sources: doc.sources.clone(),
            footnotes: doc.footnotes.clone(),
            occurrences: doc.occurrences.clone(),
            edges: doc.edges.clone(),
            modified_at: doc.modified_at.clone(),
        };
        let shard_bytes = serde_json::to_vec(&shard_payload).map_err(|e| CoreError::IoError {
            message: format!("failed serializing shard pack: {e}"),
        })?;
        let (shard_obj, w_shard) = write_pack(objects_root, ObjectCategory::Shards, &shard_bytes)?;
        written = written.saturating_add(u64::from(w_shard));

        let source_payload = SourcePackPayload {
            regions: doc.regions.clone(),
            region_terms: doc.region_terms.clone(),
            source_text: if retain_source_text {
                doc.source_text.clone()
            } else {
                None
            },
        };
        let source_bytes = serde_json::to_vec(&source_payload).map_err(|e| CoreError::IoError {
            message: format!("failed serializing source pack: {e}"),
        })?;
        let (source_obj, w_src) = write_pack(objects_root, ObjectCategory::Sources, &source_bytes)?;
        written = written.saturating_add(u64::from(w_src));

        let fact_obj = if let Some(facts) = state.facts.get(key) {
            let fact_bytes =
                serde_json::to_vec(facts.as_ref()).map_err(|e| CoreError::IoError {
                    message: format!("failed serializing facts pack: {e}"),
                })?;
            let (obj, w_fact) = write_pack(objects_root, ObjectCategory::Facts, &fact_bytes)?;
            written = written.saturating_add(u64::from(w_fact));
            Some(obj)
        } else {
            prev_doc_refs.get(key).and_then(|p| p.fact_obj.clone())
        };

        let dep_bytes = serde_json::to_vec(&doc.dependencies).map_err(|e| CoreError::IoError {
            message: format!("failed serializing dep pack: {e}"),
        })?;
        let (dep_obj, w_dep) = write_pack(objects_root, ObjectCategory::Deps, &dep_bytes)?;
        written = written.saturating_add(u64::from(w_dep));

        next_refs.insert(
            key.clone(),
            DocObjectRefs {
                shard_obj,
                source_obj,
                fact_obj,
                dep_obj,
                title: doc_title.to_owned(),
                concept_key: doc.concept.as_ref().map(|c| c.concept_key.clone()),
                resource: doc.concept.as_ref().and_then(|c| c.resource.clone()),
                tags: doc
                    .concept
                    .as_ref()
                    .map(|c| c.tags.clone())
                    .unwrap_or_default(),
            },
        );
    }

    assert_eq!(next_refs.len(), state.documents.len());
    Ok((next_refs, written))
}

fn stage_generation_dir(
    store_root: &Path,
    state: &GenerationState,
    tables: &TablesManifest,
    doc_refs: &BTreeMap<DocumentKey, DocObjectRefs>,
    previous_generation_id: Option<GenerationId>,
) -> Result<CurrentPointer, CoreError> {
    let gen_id = &state.generation.generation_id;
    let gen_dir = store_root.join("generations").join(gen_id.as_str());
    fs::create_dir(&gen_dir).map_err(|e| CoreError::IoError {
        message: format!("failed creating unique generation dir '{gen_id}': {e}"),
    })?;

    // Create and fsync the per-generation lease file so ReadOnly readers can flock it without writing.
    let lease_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(gen_dir.join("lease"))
        .map_err(|e| CoreError::IoError {
            message: format!("failed creating generation lease file: {e}"),
        })?;
    sync_file(&lease_file).map_err(|e| CoreError::IoError {
        message: format!("failed syncing generation lease file: {e}"),
    })?;
    drop(lease_file);

    let summary_bytes = serde_json::to_vec(&state.generation).map_err(|e| CoreError::IoError {
        message: format!("failed serializing summary.json: {e}"),
    })?;
    let disk_manifest = DiskManifestHeader::from_header(state.manifest_header());
    let manifest_bytes = serde_json::to_vec(&disk_manifest).map_err(|e| CoreError::IoError {
        message: format!("failed serializing manifest.json: {e}"),
    })?;
    let tables_bytes = serde_json::to_vec(tables).map_err(|e| CoreError::IoError {
        message: format!("failed serializing tables.json: {e}"),
    })?;

    let mut live_objs = BTreeSet::new();
    tables.collect_objects(&mut live_objs);
    for refs in doc_refs.values() {
        refs.collect_objects(&mut live_objs);
    }
    let objects_payload = GenerationObjects {
        objects: live_objs.into_iter().collect(),
    };
    let objects_bytes = serde_json::to_vec(&objects_payload).map_err(|e| CoreError::IoError {
        message: format!("failed serializing objects.json: {e}"),
    })?;

    write_staged_atomic(&gen_dir.join("summary.json"), &summary_bytes).map_err(|e| io_err(&e))?;
    write_staged_atomic(&gen_dir.join("manifest.json"), &manifest_bytes).map_err(|e| io_err(&e))?;
    write_staged_atomic(&gen_dir.join("tables.json"), &tables_bytes).map_err(|e| io_err(&e))?;
    write_staged_atomic(&gen_dir.join("objects.json"), &objects_bytes).map_err(|e| io_err(&e))?;
    sync_dir(&gen_dir).map_err(|e| io_err(&e))?;
    sync_dir(&store_root.join("generations")).map_err(|e| io_err(&e))?;

    Ok(CurrentPointer {
        store_format: STORE_FORMAT_VERSION,
        generation_id: gen_id.clone(),
        previous_generation_id,
        summary_blake3: blake3::hash(&summary_bytes).to_hex().to_string(),
        manifest_blake3: blake3::hash(&manifest_bytes).to_hex().to_string(),
        tables_blake3: blake3::hash(&tables_bytes).to_hex().to_string(),
        objects_blake3: blake3::hash(&objects_bytes).to_hex().to_string(),
    })
}

fn load_reverse_deps(
    objects_root: &Path,
    doc_refs: &BTreeMap<DocumentKey, DocObjectRefs>,
) -> Result<ReverseDependencyIndex, CoreError> {
    let mut deps = ReverseDependencyIndex::default();
    for (doc_key, refs) in doc_refs {
        let raw = read_pack(objects_root, &refs.dep_obj)?;
        let record: DependencyRecord =
            serde_json::from_slice(&raw).map_err(|e| CoreError::CorruptStore {
                message: format!("corrupt dep pack '{}': {e}", refs.dep_obj),
            })?;
        deps.insert_record(doc_key, &record);
    }
    Ok(deps)
}

fn load_indexed_documents(
    objects_root: &Path,
    doc_refs: &BTreeMap<DocumentKey, DocObjectRefs>,
) -> Result<BTreeMap<DocumentKey, IndexedDocument>, CoreError> {
    let mut documents = BTreeMap::new();
    for (key, refs) in doc_refs {
        let shard_raw = read_pack(objects_root, &refs.shard_obj)?;
        let shard: ShardPackPayload =
            serde_json::from_slice(&shard_raw).map_err(|e| CoreError::CorruptStore {
                message: format!("corrupt shard pack '{}': {e}", refs.shard_obj),
            })?;
        let source_raw = read_pack(objects_root, &refs.source_obj)?;
        let source: SourcePackPayload =
            serde_json::from_slice(&source_raw).map_err(|e| CoreError::CorruptStore {
                message: format!("corrupt source pack '{}': {e}", refs.source_obj),
            })?;
        let dep_raw = read_pack(objects_root, &refs.dep_obj)?;
        let dependencies: DependencyRecord =
            serde_json::from_slice(&dep_raw).map_err(|e| CoreError::CorruptStore {
                message: format!("corrupt dep pack '{}': {e}", refs.dep_obj),
            })?;

        documents.insert(
            key.clone(),
            IndexedDocument {
                record: shard.record,
                concept: shard.concept,
                sections: shard.sections,
                sources: shard.sources,
                footnotes: shard.footnotes,
                occurrences: shard.occurrences,
                edges: shard.edges,
                regions: source.regions,
                region_terms: source.region_terms,
                dependencies,
                source_text: source.source_text,
                modified_at: shard.modified_at,
            },
        );
    }
    assert_eq!(documents.len(), doc_refs.len());
    Ok(documents)
}

fn collect_surviving_objects(gen_dirs: &[PathBuf]) -> BTreeSet<String> {
    let mut live = BTreeSet::new();
    for dir in gen_dirs {
        let Ok(bytes) = fs::read(dir.join("objects.json")) else {
            continue;
        };
        if let Ok(parsed) = serde_json::from_slice::<GenerationObjects>(&bytes) {
            for obj in parsed.objects {
                live.insert(obj);
            }
        }
    }
    live
}

fn sweep_unreferenced_objects(objects_root: &Path, live_objects: &BTreeSet<String>) {
    for cat in ObjectCategory::ALL {
        let dir = objects_root.join(cat.dir_name());
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            // Skip in-flight temporary files starting with '.'.
            if name.starts_with('.') {
                continue;
            }
            let rel = format!("{}/{name}", cat.dir_name());
            if !live_objects.contains(&rel) {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

fn io_err(err: &io::Error) -> CoreError {
    CoreError::IoError {
        message: err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okf_search_core::{FixedClock, Projector, ProjectorConfig};
    use okf_search_parser::OkfParser;
    use okf_search_types::{BundleKey, BundleRegistration, RelativePath};
    use tempfile::tempdir;

    #[test]
    fn post_rename_sync_failure_triggers_indeterminate_commit_and_disables_handle() {
        let dir = tempdir().expect("tempdir");
        let mut store = NativeStore::open(dir.path(), NativeStoreOptions::default()).expect("open");
        store.fail_post_rename_sync = true;

        let parser = OkfParser::new();
        let clock = FixedClock::new(Timestamp::parse("2026-07-01T00:00:00Z").expect("ts"));
        let bk = BundleKey::parse("acme").expect("bk");
        let reg = BundleRegistration::with_defaults(bk.clone());
        let mut projector = Projector::new(&parser, &clock, ProjectorConfig::default());
        let err = projector
            .apply_mutations(
                &mut store,
                &[],
                &[okf_search_types::MutationOp::RegisterBundle { bundle: reg }],
            )
            .expect_err("simulated post-rename sync failure");
        assert_eq!(err.code(), okf_search_types::ErrorCode::IndeterminateCommit);

        // Handle remains disabled until reopened.
        let second_err = store
            .generation()
            .expect_err("disabled handle must fail subsequent operations");
        assert_eq!(
            second_err.code(),
            okf_search_types::ErrorCode::IndeterminateCommit
        );

        // Reopening a fresh handle observes the committed generation cleanly.
        let reopened =
            NativeStore::open(dir.path(), NativeStoreOptions::default()).expect("reopen");
        assert!(reopened.generation().expect("gen").is_some());
        let _ = RelativePath::parse("a.md");
    }
}
