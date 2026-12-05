//! Hash-bucketed sharded portable snapshots (`OSNM` v1 manifest + `.osns` shard frames)
//! and progressive three-stage hydration into `MemoryStore`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use okf_search_types::{
    BundleKey, Concept, DocumentKey, DocumentRecord, FootnoteDefinition, IndexGeneration,
    ReferenceOccurrence, RelationEdge, RelativePath, Section, ShardDescriptor, ShardLoadState,
    ShardManifest, ShardRole, ShardedFile, ShardedSnapshotBundle, ShardedSnapshotOptions,
    SnapshotCompression, SourceDeclaration, SourceRegion, Timestamp, VersionVector, limits,
};
use serde::{Deserialize, Serialize};

use crate::dependencies::DependencyRecord;
use crate::error::CoreError;
use crate::id_gen::{content_hash_bytes, make_generation_id, shard_bucket};
use crate::memory_store::{MemoryStore, PendingShardEntries};
use crate::ports::{DocumentFacts, GenerationState, IndexedDocument, RegionTerms};
use crate::snapshot::{compress_bytes, decompress_bytes};

const SHARD_MAGIC: &[u8; 8] = b"OKFSNS01";
const SHARD_HEADER_LEN: usize = 32;
const SHARD_TRAILER_LEN: usize = 32;

#[derive(Serialize, Deserialize)]
struct MetaShardDoc {
    key: DocumentKey,
    record: DocumentRecord,
    concept: Option<Concept>,
    sections: Vec<Section>,
    sources: Vec<SourceDeclaration>,
    footnotes: Vec<FootnoteDefinition>,
    occurrences: Vec<ReferenceOccurrence>,
    edges: Vec<RelationEdge>,
    modified_at: Option<Timestamp>,
}

#[derive(Serialize, Deserialize)]
struct MetaShardPayload {
    excluded_paths: BTreeMap<BundleKey, BTreeSet<String>>,
    documents: Vec<MetaShardDoc>,
}

#[derive(Serialize, Deserialize)]
struct RegionsShardPayload {
    entries: Vec<(DocumentKey, Vec<SourceRegion>)>,
    #[serde(default)]
    terms: Vec<(DocumentKey, Vec<RegionTerms>)>,
}

#[derive(Serialize, Deserialize)]
struct DepsShardPayload {
    entries: Vec<(DocumentKey, DependencyRecord, Option<DocumentFacts>)>,
}

#[derive(Serialize, Deserialize)]
struct SourceShardPayload {
    entries: Vec<(DocumentKey, String)>,
}

/// Exports a `GenerationState` into a deterministic `ShardManifest` (`manifest.osnm`) and
/// independently compressed content-addressed `.osns` shards partitioned by power-of-two buckets.
pub fn export_sharded_snapshot(
    state: &GenerationState,
    options: ShardedSnapshotOptions,
) -> Result<ShardedSnapshotBundle, CoreError> {
    if options.target_shard_raw_bytes < limits::SHARD_TARGET_RAW_BYTES_MIN
        || options.target_shard_raw_bytes > limits::SHARD_TARGET_RAW_BYTES_MAX
    {
        return Err(CoreError::invalid_request(format!(
            "target_shard_raw_bytes {} outside {}..={}",
            options.target_shard_raw_bytes,
            limits::SHARD_TARGET_RAW_BYTES_MIN,
            limits::SHARD_TARGET_RAW_BYTES_MAX
        )));
    }
    let shard_count = choose_shard_count(state, options.target_shard_raw_bytes);
    assert!(shard_count >= 1);
    assert!(shard_count.is_power_of_two());

    let mut buckets: Vec<Vec<(&DocumentKey, &IndexedDocument)>> =
        (0..shard_count).map(|_| Vec::new()).collect();
    for (key, doc) in &state.documents {
        let b = shard_bucket(&key.bundle_key, &key.relative_path, shard_count);
        let idx = usize::try_from(b).unwrap_or(0);
        buckets[idx].push((key, doc));
    }

    let mut shards = Vec::new();
    let mut descriptors = Vec::new();
    let mut total_raw: u64 = 0;

    for (bucket_idx, docs) in buckets.iter().enumerate() {
        let bucket = u32::try_from(bucket_idx).unwrap_or(0);
        export_bucket_shards(
            state,
            bucket,
            docs,
            options,
            &mut total_raw,
            &mut descriptors,
            &mut shards,
        )?;
    }

    let manifest = ShardManifest {
        format_version: limits::SNAPSHOT_FORMAT_VERSION,
        compression: options.compression,
        shard_count,
        versions: state.generation.versions.clone(),
        bundles: state.generation.bundles.clone(),
        counts: state.generation.counts.clone(),
        coverage: state.generation.coverage.clone(),
        shards: descriptors,
    };
    let manifest_bytes =
        serde_json::to_vec(&manifest).map_err(|err| CoreError::CorruptSnapshot {
            message: format!("failed to serialize shard manifest: {err}"),
        })?;
    assert_eq!(manifest.shards.len(), shards.len());
    Ok(ShardedSnapshotBundle {
        manifest,
        manifest_bytes,
        shards,
    })
}

#[allow(clippy::too_many_arguments)] // Emits meta, regions, deps, and source shards for one bucket.
fn export_bucket_shards(
    state: &GenerationState,
    bucket: u32,
    docs: &[(&DocumentKey, &IndexedDocument)],
    options: ShardedSnapshotOptions,
    total_raw: &mut u64,
    descriptors: &mut Vec<ShardDescriptor>,
    shards: &mut Vec<ShardedFile>,
) -> Result<(), CoreError> {
    let doc_count = u64::try_from(docs.len()).unwrap_or(u64::MAX);
    let meta_payload = build_meta_payload(state, docs, bucket == 0);
    push_shard(
        ShardRole::Meta,
        bucket,
        doc_count,
        &meta_payload,
        options.compression,
        total_raw,
        descriptors,
        shards,
    )?;

    let regions_payload = RegionsShardPayload {
        entries: docs
            .iter()
            .map(|(k, d)| ((*k).clone(), d.regions.clone()))
            .collect(),
        terms: docs
            .iter()
            .map(|(k, d)| ((*k).clone(), d.region_terms.clone()))
            .collect(),
    };
    push_shard(
        ShardRole::Regions,
        bucket,
        doc_count,
        &regions_payload,
        options.compression,
        total_raw,
        descriptors,
        shards,
    )?;

    if options.include_deps {
        let deps_payload = DepsShardPayload {
            entries: docs
                .iter()
                .map(|(k, d)| {
                    (
                        (*k).clone(),
                        d.dependencies.clone(),
                        state.facts.get(*k).map(|f| (**f).clone()),
                    )
                })
                .collect(),
        };
        push_shard(
            ShardRole::Deps,
            bucket,
            doc_count,
            &deps_payload,
            options.compression,
            total_raw,
            descriptors,
            shards,
        )?;
    }

    if options.include_source_text {
        let source_payload = SourceShardPayload {
            entries: docs
                .iter()
                .filter_map(|(k, d)| d.source_text.as_ref().map(|t| ((*k).clone(), t.clone())))
                .collect(),
        };
        push_shard(
            ShardRole::Source,
            bucket,
            doc_count,
            &source_payload,
            options.compression,
            total_raw,
            descriptors,
            shards,
        )?;
    }
    Ok(())
}

/// Parses and validates `manifest.osnm` and returns an empty progressively-hydrating `MemoryStore`.
pub fn open_from_shard_manifest(manifest_bytes: &[u8]) -> Result<MemoryStore, CoreError> {
    if manifest_bytes.is_empty()
        || u64::try_from(manifest_bytes.len()).unwrap_or(u64::MAX) > limits::SNAPSHOT_BYTES_MAX
    {
        return Err(CoreError::corrupt_snapshot(
            "manifest.osnm empty or exceeds size limit",
        ));
    }
    let manifest: ShardManifest =
        serde_json::from_slice(manifest_bytes).map_err(|err| CoreError::CorruptSnapshot {
            message: format!("invalid manifest.osnm JSON: {err}"),
        })?;
    if manifest.format_version != limits::SNAPSHOT_FORMAT_VERSION {
        return Err(CoreError::IncompatibleIndex {
            message: format!(
                "unsupported OSNM format version {}; expected {}",
                manifest.format_version,
                limits::SNAPSHOT_FORMAT_VERSION
            ),
        });
    }
    if manifest.shard_count == 0
        || manifest.shard_count > limits::SHARD_COUNT_HARD_MAX
        || !manifest.shard_count.is_power_of_two()
    {
        return Err(CoreError::corrupt_snapshot(
            "manifest shard_count must be a power of two in 1..=256",
        ));
    }
    if !VersionVector::current().is_snapshot_compatible(&manifest.versions) {
        return Err(CoreError::IncompatibleIndex {
            message: "OSNM manifest version vector is incompatible with this runtime".to_owned(),
        });
    }
    validate_shard_manifest_descriptors(&manifest)?;

    let shard_state = compute_shard_load_state(&manifest, &BTreeSet::new());
    let initial_state = GenerationState {
        generation: IndexGeneration {
            generation_id: make_generation_id(0, 0, 1),
            created_at: Timestamp::from_unix_secs(0),
            versions: manifest.versions.clone(),
            bundles: manifest.bundles.clone(),
            counts: manifest.counts.clone(),
            coverage: manifest.coverage.clone(),
        },
        excluded_paths: BTreeMap::new(),
        documents: BTreeMap::new(),
        facts: BTreeMap::new(),
        shard_state: Some(shard_state),
    };
    assert_eq!(
        initial_state.generation.bundles.len(),
        manifest.bundles.len()
    );
    Ok(MemoryStore::from_shard_manifest_state(
        manifest,
        initial_state,
    ))
}

/// Verifies one `.osns` shard frame against the manifest descriptor and hydrates it into `store`.
pub fn load_shard_into_store(
    store: &mut MemoryStore,
    shard_bytes: &[u8],
) -> Result<ShardLoadState, CoreError> {
    let manifest = store
        .shard_manifest()
        .ok_or_else(|| CoreError::InvalidRequest {
            message: "store was not initialized from a shard manifest".to_owned(),
        })?
        .clone();
    let frame = verify_and_decode_shard_frame(shard_bytes, manifest.shard_count)?;
    let file_hash = content_hash_bytes(shard_bytes);
    let descriptor = manifest
        .shards
        .iter()
        .find(|d| d.role == frame.role && d.bucket == frame.bucket)
        .ok_or_else(|| {
            CoreError::corrupt_snapshot(format!(
                "shard ({:?}, bucket {}) not listed in manifest",
                frame.role, frame.bucket
            ))
        })?;
    if descriptor.blake3 != file_hash {
        return Err(CoreError::corrupt_snapshot(format!(
            "shard '{}' BLAKE3 mismatch against manifest",
            descriptor.id
        )));
    }
    if descriptor.raw_bytes != frame.raw_len {
        return Err(CoreError::corrupt_snapshot(format!(
            "shard '{}' raw_bytes mismatch against manifest",
            descriptor.id
        )));
    }

    let mut state = store
        .current_state_arc()
        .map(|arc| (*arc).clone())
        .ok_or_else(|| CoreError::NotIndexed {
            message: "sharded store missing generation state".to_owned(),
        })?;

    let mut pending = store.pending_shards_clone();
    hydrate_payload(&mut state, &mut pending, frame.role, &frame.raw_bytes)?;
    let mut loaded = store.loaded_shard_ids().clone();
    loaded.insert(descriptor.id.clone());
    let new_load_state = compute_shard_load_state(&manifest, &loaded);
    state.shard_state = Some(new_load_state);
    let committed = store.commit_hydrated_shard(descriptor.id.clone(), state, pending);
    assert!(committed.loaded_shards <= committed.total_shards);
    Ok(committed)
}

/// Computes `ShardLoadState` deterministically from a `ShardManifest` and loaded shard IDs.
#[must_use]
pub fn compute_shard_load_state(
    manifest: &ShardManifest,
    loaded_ids: &BTreeSet<String>,
) -> ShardLoadState {
    let mut role_totals: BTreeMap<ShardRole, u32> = BTreeMap::new();
    let mut role_loaded: BTreeMap<ShardRole, u32> = BTreeMap::new();
    let mut missing = Vec::new();
    let mut loaded_count: u32 = 0;

    for desc in &manifest.shards {
        let total_entry = role_totals.entry(desc.role).or_insert(0);
        *total_entry = total_entry.saturating_add(1);
        if loaded_ids.contains(&desc.id) {
            loaded_count = loaded_count.saturating_add(1);
            let loaded_entry = role_loaded.entry(desc.role).or_insert(0);
            *loaded_entry = loaded_entry.saturating_add(1);
        } else {
            missing.push(desc.id.clone());
        }
    }

    let mut loaded_roles = Vec::new();
    let mut unloaded_roles = Vec::new();
    for (role, total) in role_totals {
        let have = role_loaded.get(&role).copied().unwrap_or(0);
        if have == total {
            loaded_roles.push(role);
        } else {
            unloaded_roles.push(role);
        }
    }
    let total_shards = u32::try_from(manifest.shards.len()).unwrap_or(u32::MAX);
    assert!(loaded_count <= total_shards);
    ShardLoadState {
        total_shards,
        loaded_shards: loaded_count,
        loaded_roles,
        unloaded_roles,
        missing_shard_ids: missing,
    }
}

struct DecodedShardFrame {
    role: ShardRole,
    bucket: u32,
    raw_len: u64,
    raw_bytes: Vec<u8>,
}

fn verify_and_decode_shard_frame(
    bytes: &[u8],
    shard_count: u32,
) -> Result<DecodedShardFrame, CoreError> {
    let min_len = SHARD_HEADER_LEN.saturating_add(SHARD_TRAILER_LEN);
    if bytes.len() < min_len {
        return Err(CoreError::corrupt_snapshot(
            "OSNS shard truncated before header/trailer",
        ));
    }
    if &bytes[0..8] != SHARD_MAGIC {
        return Err(CoreError::corrupt_snapshot(
            "invalid OSNS shard magic bytes",
        ));
    }
    let version = u32::from_le_bytes(arr4(&bytes[8..12]));
    if version != limits::SNAPSHOT_FORMAT_VERSION {
        return Err(CoreError::IncompatibleIndex {
            message: format!("unsupported OSNS shard version {version}"),
        });
    }
    let codec = SnapshotCompression::from_codec_id(bytes[12])
        .ok_or_else(|| CoreError::corrupt_snapshot(format!("unknown OSNS codec {}", bytes[12])))?;
    let role = ShardRole::from_role_id(bytes[13]).ok_or_else(|| {
        CoreError::corrupt_snapshot(format!("unknown OSNS shard role {}", bytes[13]))
    })?;
    let bucket = u32::from(u16::from_le_bytes([bytes[14], bytes[15]]));
    if bucket >= shard_count {
        return Err(CoreError::corrupt_snapshot(
            "OSNS shard bucket out of range",
        ));
    }
    let raw_len = u64::from_le_bytes(arr8(&bytes[16..24]));
    let comp_len = u64::from_le_bytes(arr8(&bytes[24..32]));
    if raw_len > limits::SHARD_DECOMPRESSED_BYTES_MAX {
        return Err(CoreError::corrupt_snapshot(
            "OSNS shard raw_len exceeds SHARD_DECOMPRESSED_BYTES_MAX",
        ));
    }

    let trailer_start = bytes.len().saturating_sub(SHARD_TRAILER_LEN);
    let expected_comp =
        u64::try_from(trailer_start.saturating_sub(SHARD_HEADER_LEN)).unwrap_or(u64::MAX);
    if comp_len != expected_comp {
        return Err(CoreError::corrupt_snapshot("OSNS shard comp_len mismatch"));
    }
    let actual_trailer = blake3::hash(&bytes[0..trailer_start]);
    if actual_trailer.as_bytes() != &bytes[trailer_start..] {
        return Err(CoreError::corrupt_snapshot(
            "OSNS shard BLAKE3 trailer checksum mismatch",
        ));
    }

    let raw_bytes = decompress_bytes(&bytes[SHARD_HEADER_LEN..trailer_start], codec, raw_len)?;
    assert_eq!(u64::try_from(raw_bytes.len()).unwrap_or(u64::MAX), raw_len);
    Ok(DecodedShardFrame {
        role,
        bucket,
        raw_len,
        raw_bytes,
    })
}

fn validate_shard_manifest_descriptors(manifest: &ShardManifest) -> Result<(), CoreError> {
    let mut seen_ids: BTreeSet<&str> = BTreeSet::new();
    let mut seen_role_buckets: BTreeSet<(ShardRole, u32)> = BTreeSet::new();
    let mut total_raw: u64 = 0;
    for desc in &manifest.shards {
        if desc.id.is_empty() || !seen_ids.insert(desc.id.as_str()) {
            return Err(CoreError::corrupt_snapshot(
                "manifest contains empty or duplicate shard id",
            ));
        }
        if desc.bucket >= manifest.shard_count {
            return Err(CoreError::corrupt_snapshot(
                "manifest shard bucket out of range",
            ));
        }
        if !seen_role_buckets.insert((desc.role, desc.bucket)) {
            return Err(CoreError::corrupt_snapshot(
                "manifest contains duplicate (role, bucket) descriptor",
            ));
        }
        if desc.raw_bytes > limits::SHARD_DECOMPRESSED_BYTES_MAX {
            return Err(CoreError::corrupt_snapshot(
                "manifest shard raw_bytes exceeds SHARD_DECOMPRESSED_BYTES_MAX",
            ));
        }
        let fname = desc.file.as_str();
        let has_osns_ext = fname
            .rsplit_once('.')
            .is_some_and(|(stem, ext)| !stem.is_empty() && ext.eq_ignore_ascii_case("osns"));
        if fname.contains('/') || fname.contains('\\') || fname.contains(':') || !has_osns_ext {
            return Err(CoreError::corrupt_snapshot(format!(
                "manifest shard file '{fname}' must be a local .osns filename"
            )));
        }
        total_raw = total_raw.saturating_add(desc.raw_bytes);
        if total_raw > limits::SNAPSHOT_BYTES_MAX {
            return Err(CoreError::corrupt_snapshot(
                "manifest aggregate raw_bytes exceeds SNAPSHOT_BYTES_MAX",
            ));
        }
    }
    Ok(())
}

fn hydrate_payload(
    state: &mut GenerationState,
    pending: &mut PendingShardEntries,
    role: ShardRole,
    raw_bytes: &[u8],
) -> Result<(), CoreError> {
    match role {
        ShardRole::Meta => hydrate_meta_shard(state, pending, raw_bytes),
        ShardRole::Regions => hydrate_regions_shard(state, pending, raw_bytes),
        ShardRole::Deps => hydrate_deps_shard(state, pending, raw_bytes),
        ShardRole::Source => hydrate_source_shard(state, pending, raw_bytes),
    }
}

fn hydrate_meta_shard(
    state: &mut GenerationState,
    pending: &mut PendingShardEntries,
    raw_bytes: &[u8],
) -> Result<(), CoreError> {
    let payload: MetaShardPayload =
        serde_json::from_slice(raw_bytes).map_err(|err| CoreError::CorruptSnapshot {
            message: format!("invalid meta shard JSON: {err}"),
        })?;
    for (bk, ex) in payload.excluded_paths {
        state.excluded_paths.entry(bk).or_default().extend(ex);
    }
    for doc in payload.documents {
        let existing = state.documents.remove(&doc.key);
        let (mut regions, mut region_terms, mut deps, mut source_text) = match existing {
            Some(prev) => (
                prev.regions,
                prev.region_terms,
                prev.dependencies,
                prev.source_text,
            ),
            None => (
                Vec::new(),
                Vec::new(),
                DependencyRecord::for_document(doc.key.clone()),
                None,
            ),
        };
        if let Some((p_regions, p_terms)) = pending.regions.remove(&doc.key) {
            regions = p_regions;
            region_terms = p_terms;
        }
        if let Some(p_deps) = pending.deps.remove(&doc.key) {
            deps = p_deps;
        }
        if let Some(p_src) = pending.sources.remove(&doc.key) {
            source_text = Some(p_src);
        }
        state.documents.insert(
            doc.key,
            IndexedDocument {
                record: doc.record,
                concept: doc.concept,
                sections: doc.sections,
                sources: doc.sources,
                footnotes: doc.footnotes,
                occurrences: doc.occurrences,
                edges: doc.edges,
                regions,
                region_terms,
                dependencies: deps,
                source_text,
                modified_at: doc.modified_at,
            },
        );
    }
    Ok(())
}

fn hydrate_regions_shard(
    state: &mut GenerationState,
    pending: &mut PendingShardEntries,
    raw_bytes: &[u8],
) -> Result<(), CoreError> {
    let payload: RegionsShardPayload =
        serde_json::from_slice(raw_bytes).map_err(|err| CoreError::CorruptSnapshot {
            message: format!("invalid regions shard JSON: {err}"),
        })?;
    let mut terms_map: BTreeMap<DocumentKey, Vec<RegionTerms>> =
        payload.terms.into_iter().collect();
    for (key, regions) in payload.entries {
        let terms = terms_map.remove(&key).unwrap_or_default();
        if let Some(doc) = state.documents.get_mut(&key) {
            doc.regions = regions;
            doc.region_terms = terms;
        } else {
            pending.regions.insert(key, (regions, terms));
        }
    }
    Ok(())
}

fn hydrate_deps_shard(
    state: &mut GenerationState,
    pending: &mut PendingShardEntries,
    raw_bytes: &[u8],
) -> Result<(), CoreError> {
    let payload: DepsShardPayload =
        serde_json::from_slice(raw_bytes).map_err(|err| CoreError::CorruptSnapshot {
            message: format!("invalid deps shard JSON: {err}"),
        })?;
    for (key, deps, facts) in payload.entries {
        if let Some(doc) = state.documents.get_mut(&key) {
            doc.dependencies = deps;
        } else {
            pending.deps.insert(key.clone(), deps);
        }
        if let Some(f) = facts {
            state.facts.insert(key, Arc::new(f));
        }
    }
    Ok(())
}

fn hydrate_source_shard(
    state: &mut GenerationState,
    pending: &mut PendingShardEntries,
    raw_bytes: &[u8],
) -> Result<(), CoreError> {
    let payload: SourceShardPayload =
        serde_json::from_slice(raw_bytes).map_err(|err| CoreError::CorruptSnapshot {
            message: format!("invalid source shard JSON: {err}"),
        })?;
    for (key, text) in payload.entries {
        if let Some(doc) = state.documents.get_mut(&key) {
            doc.source_text = Some(text);
        } else {
            pending.sources.insert(key, text);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)] // Encodes one framed OSNS shard, updates byte totals, and registers its descriptor.
fn push_shard<T: Serialize>(
    role: ShardRole,
    bucket: u32,
    doc_count: u64,
    payload: &T,
    compression: SnapshotCompression,
    total_raw: &mut u64,
    descriptors: &mut Vec<ShardDescriptor>,
    shards: &mut Vec<ShardedFile>,
) -> Result<(), CoreError> {
    let raw = serde_json::to_vec(payload).map_err(|err| CoreError::CorruptSnapshot {
        message: format!("failed to serialize shard payload: {err}"),
    })?;
    let raw_len = u64::try_from(raw.len()).unwrap_or(u64::MAX);
    if raw_len > limits::SHARD_DECOMPRESSED_BYTES_MAX {
        return Err(CoreError::InvalidRequest {
            message: format!(
                "shard raw size {raw_len} exceeds ceiling {}",
                limits::SHARD_DECOMPRESSED_BYTES_MAX
            ),
        });
    }
    *total_raw = total_raw.saturating_add(raw_len);
    if *total_raw > limits::SNAPSHOT_BYTES_MAX {
        return Err(CoreError::InvalidRequest {
            message: format!(
                "aggregate sharded snapshot raw size {} exceeds ceiling {}",
                *total_raw,
                limits::SNAPSHOT_BYTES_MAX
            ),
        });
    }

    let compressed = compress_bytes(&raw, compression)?;
    let comp_len = u64::try_from(compressed.len()).unwrap_or(u64::MAX);
    let frame = encode_shard_frame(role, bucket, compression, raw_len, comp_len, &compressed);
    let file_hash = content_hash_bytes(&frame);
    let hash16 = &file_hash.hex_digest()[0..16];
    let id = format!("{}-{bucket:02}", role.as_str());
    let file_name = format!("{id}-{hash16}.osns");
    let Ok(file) = RelativePath::parse(file_name) else {
        unreachable!("formatted shard filename is always a valid RelativePath");
    };
    let descriptor = ShardDescriptor {
        id,
        role,
        bucket,
        file,
        blake3: file_hash,
        compressed_bytes: u64::try_from(frame.len()).unwrap_or(u64::MAX),
        raw_bytes: raw_len,
        document_count: doc_count,
    };
    descriptors.push(descriptor.clone());
    shards.push(ShardedFile {
        descriptor,
        bytes: frame,
    });
    Ok(())
}

fn encode_shard_frame(
    role: ShardRole,
    bucket: u32,
    compression: SnapshotCompression,
    raw_len: u64,
    comp_len: u64,
    compressed: &[u8],
) -> Vec<u8> {
    let bucket_u16 = u16::try_from(bucket).unwrap_or(u16::MAX);
    let total = SHARD_HEADER_LEN
        .saturating_add(compressed.len())
        .saturating_add(SHARD_TRAILER_LEN);
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(SHARD_MAGIC);
    out.extend_from_slice(&limits::SNAPSHOT_FORMAT_VERSION.to_le_bytes());
    out.push(compression.codec_id());
    out.push(role.role_id());
    out.extend_from_slice(&bucket_u16.to_le_bytes());
    out.extend_from_slice(&raw_len.to_le_bytes());
    out.extend_from_slice(&comp_len.to_le_bytes());
    assert_eq!(out.len(), SHARD_HEADER_LEN);
    out.extend_from_slice(compressed);
    let trailer = blake3::hash(&out);
    out.extend_from_slice(trailer.as_bytes());
    assert_eq!(out.len(), total);
    out
}

fn build_meta_payload(
    state: &GenerationState,
    docs: &[(&DocumentKey, &IndexedDocument)],
    include_excluded: bool,
) -> MetaShardPayload {
    let excluded_paths = if include_excluded {
        state.excluded_paths.clone()
    } else {
        BTreeMap::new()
    };
    let documents = docs
        .iter()
        .map(|(k, d)| MetaShardDoc {
            key: (*k).clone(),
            record: d.record.clone(),
            concept: d.concept.clone(),
            sections: d.sections.clone(),
            sources: d.sources.clone(),
            footnotes: d.footnotes.clone(),
            occurrences: d.occurrences.clone(),
            edges: d.edges.clone(),
            modified_at: d.modified_at.clone(),
        })
        .collect();
    MetaShardPayload {
        excluded_paths,
        documents,
    }
}

fn choose_shard_count(state: &GenerationState, target_raw_bytes: u64) -> u32 {
    assert!(target_raw_bytes >= limits::SHARD_TARGET_RAW_BYTES_MIN);
    let total_doc_bytes: u64 = state
        .documents
        .values()
        .map(|d| d.record.byte_len.saturating_add(256))
        .sum();
    let desired = total_doc_bytes
        .saturating_add(target_raw_bytes.saturating_sub(1))
        .checked_div(target_raw_bytes)
        .unwrap_or(1)
        .max(1);
    let mut power: u32 = 1;
    while u64::from(power) < desired && power < limits::SHARD_COUNT_HARD_MAX {
        power = power.saturating_mul(2);
    }
    let clamped = power.min(limits::SHARD_COUNT_HARD_MAX);
    assert!(clamped.is_power_of_two());
    clamped
}

fn arr4(slice: &[u8]) -> [u8; 4] {
    let mut a = [0u8; 4];
    a.copy_from_slice(slice);
    a
}

fn arr8(slice: &[u8]) -> [u8; 8] {
    let mut a = [0u8; 8];
    a.copy_from_slice(slice);
    a
}
