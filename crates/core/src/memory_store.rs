//! Pure-Rust in-memory `MemoryStore` adapter serving as both the conformance oracle and the
//! WebAssembly runtime index store.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use okf_search_types::{
    DocumentKey, GenerationId, IndexGeneration, ShardLoadState, ShardManifest, SourceRegion,
};

use crate::dependencies::{DependencyRecord, ReverseDependencyIndex};
use crate::error::CoreError;
use crate::ports::{
    DependencyLookup, DocumentFacts, FactRetention, GenerationState, IndexManifestHeader,
    IndexSnapshot, IndexStore, PublishOutcome, RegionTerms, WriteBatch,
};

/// Immutable generation-pinned snapshot returned by `MemoryStore::snapshot`.
#[derive(Debug, Clone)]
pub struct MemorySnapshot {
    state: Arc<GenerationState>,
}

impl IndexSnapshot for MemorySnapshot {
    fn generation(&self) -> &IndexGeneration {
        &self.state.generation
    }

    fn state(&self) -> &GenerationState {
        &self.state
    }
}

/// Buffered non-`Meta` shard payloads awaiting their bucket's `Meta` shard during out-of-order loads.
#[derive(Debug, Default, Clone)]
pub struct PendingShardEntries {
    /// Regions and pre-analyzed region terms buffered before `Meta` arrived.
    pub regions: BTreeMap<DocumentKey, (Vec<SourceRegion>, Vec<RegionTerms>)>,
    /// Dependency records buffered before `Meta` arrived.
    pub deps: BTreeMap<DocumentKey, DependencyRecord>,
    /// Raw UTF-8 source texts buffered before `Meta` arrived.
    pub sources: BTreeMap<DocumentKey, String>,
}

/// Pure-Rust `IndexStore` holding immutable `Arc`-shared generation snapshots in RAM.
#[derive(Debug, Default)]
pub struct MemoryStore {
    current: Option<Arc<GenerationState>>,
    rev_deps: Option<ReverseDependencyIndex>,
    sharded_manifest: Option<ShardManifest>,
    loaded_shards: BTreeSet<String>,
    pending_shards: PendingShardEntries,
}

impl MemoryStore {
    /// Creates an empty `MemoryStore` with no committed generation.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Initializes a `MemoryStore` directly from an already decoded `GenerationState`.
    #[must_use]
    pub fn from_state(state: GenerationState) -> Self {
        let deps_map: BTreeMap<DocumentKey, DependencyRecord> = state
            .documents
            .iter()
            .map(|(k, d)| (k.clone(), d.dependencies.clone()))
            .collect();
        let rev_deps = ReverseDependencyIndex::build(&deps_map);
        assert_eq!(deps_map.len(), state.documents.len());
        Self {
            current: Some(Arc::new(state)),
            rev_deps: Some(rev_deps),
            sharded_manifest: None,
            loaded_shards: BTreeSet::new(),
            pending_shards: PendingShardEntries::default(),
        }
    }

    /// Initializes a `MemoryStore` prepared for progressive sharded hydration from `manifest`.
    #[must_use]
    pub fn from_shard_manifest_state(
        manifest: ShardManifest,
        initial_state: GenerationState,
    ) -> Self {
        assert!(manifest.shard_count >= 1);
        assert!(manifest.shard_count.is_power_of_two());
        Self {
            current: Some(Arc::new(initial_state)),
            rev_deps: Some(ReverseDependencyIndex::default()),
            sharded_manifest: Some(manifest),
            loaded_shards: BTreeSet::new(),
            pending_shards: PendingShardEntries::default(),
        }
    }

    /// Returns a cloned copy of buffered out-of-order shard entries awaiting their `Meta` shard.
    #[must_use]
    pub fn pending_shards_clone(&self) -> PendingShardEntries {
        self.pending_shards.clone()
    }

    /// Returns the active `ShardManifest` when initialized via `from_shard_manifest`.
    #[must_use]
    pub fn shard_manifest(&self) -> Option<&ShardManifest> {
        self.sharded_manifest.as_ref()
    }

    /// Returns the set of shard IDs already hydrated into this store.
    #[must_use]
    pub fn loaded_shard_ids(&self) -> &BTreeSet<String> {
        &self.loaded_shards
    }

    /// Returns a cloned mutable copy of the current `GenerationState` for shard hydration.
    #[must_use]
    pub fn current_state_arc(&self) -> Option<Arc<GenerationState>> {
        self.current.as_ref().map(Arc::clone)
    }

    /// Replaces the active hydrated generation state and records `shard_id` as loaded.
    pub fn commit_hydrated_shard(
        &mut self,
        shard_id: String,
        new_state: GenerationState,
        pending_shards: PendingShardEntries,
    ) -> ShardLoadState {
        assert_ne!(shard_id, "");
        self.loaded_shards.insert(shard_id);
        self.pending_shards = pending_shards;
        let deps_map: BTreeMap<DocumentKey, DependencyRecord> = new_state
            .documents
            .iter()
            .map(|(k, d)| (k.clone(), d.dependencies.clone()))
            .collect();
        let shard_state = new_state.shard_state.clone().unwrap_or(ShardLoadState {
            total_shards: 0,
            loaded_shards: 0,
            loaded_roles: Vec::new(),
            unloaded_roles: Vec::new(),
            missing_shard_ids: Vec::new(),
        });
        self.rev_deps = Some(ReverseDependencyIndex::build(&deps_map));
        self.current = Some(Arc::new(new_state));
        assert!(self.current.is_some());
        shard_state
    }
}

impl IndexStore for MemoryStore {
    fn generation(&self) -> Result<Option<GenerationId>, CoreError> {
        Ok(self
            .current
            .as_ref()
            .map(|s| s.generation.generation_id.clone()))
    }

    fn manifest_header(&self) -> Result<Option<IndexManifestHeader>, CoreError> {
        Ok(self.current.as_ref().map(|s| s.manifest_header()))
    }

    fn snapshot(&self) -> Result<Box<dyn IndexSnapshot + '_>, CoreError> {
        let Some(ref arc) = self.current else {
            return Err(CoreError::NotIndexed {
                message: "memory store has no committed generation".to_owned(),
            });
        };
        assert_ne!(arc.generation.generation_id.as_str(), "");
        Ok(Box::new(MemorySnapshot {
            state: Arc::clone(arc),
        }))
    }

    fn dependency_index(&self) -> Result<Option<&dyn DependencyLookup>, CoreError> {
        Ok(self.rev_deps.as_ref().map(|d| d as &dyn DependencyLookup))
    }

    fn extraction_facts(
        &self,
        keys: &BTreeSet<DocumentKey>,
    ) -> Result<BTreeMap<DocumentKey, Arc<DocumentFacts>>, CoreError> {
        let mut out = BTreeMap::new();
        let Some(ref state) = self.current else {
            return Ok(out);
        };
        for key in keys {
            if let Some(fact) = state.facts.get(key) {
                out.insert(key.clone(), Arc::clone(fact));
            }
        }
        assert!(out.len() <= keys.len());
        Ok(out)
    }

    fn publish(&mut self, batch: WriteBatch) -> Result<PublishOutcome, CoreError> {
        let gen_id = batch.state.generation.generation_id.clone();
        let deps_map: BTreeMap<DocumentKey, DependencyRecord> = batch
            .state
            .documents
            .iter()
            .map(|(k, d)| (k.clone(), d.dependencies.clone()))
            .collect();
        self.rev_deps = Some(ReverseDependencyIndex::build(&deps_map));
        self.current = Some(Arc::new(batch.state));
        // Direct mutation supersedes any prior partial sharded manifest tracking.
        self.sharded_manifest = None;
        self.loaded_shards.clear();
        self.pending_shards = PendingShardEntries::default();
        assert!(self.current.is_some());
        assert_ne!(gen_id.as_str(), "");
        Ok(PublishOutcome {
            generation_id: gen_id,
            objects_written: 0,
            compacted: false,
        })
    }

    fn publish_retaining(
        &mut self,
        batch: WriteBatch,
        _retention: &FactRetention,
    ) -> Result<PublishOutcome, CoreError> {
        self.publish(batch)
    }
}
