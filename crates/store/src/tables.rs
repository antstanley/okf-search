//! Keyed base/delta segment tables (`tables.json`) and bounded compaction when delta segments
//! exceed `TABLE_DELTA_SEGMENTS_MAX`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use okf_search_core::CoreError;
use okf_search_types::DocumentKey;
use okf_search_types::limits::TABLE_DELTA_SEGMENTS_MAX;
use serde::{Deserialize, Serialize};

use crate::packs::{ObjectCategory, read_pack, write_pack};

/// Content-addressed object pack pointers for one indexed document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocObjectRefs {
    /// `shards/<blake3>` pack holding document/concept/sections/sources/footnotes/occurrences/edges.
    pub shard_obj: String,
    /// `sources/<blake3>` pack holding `SourceRegion` windows and optional retained text.
    pub source_obj: String,
    /// Optional `facts/<blake3>` pack holding cached `DocumentFacts` for rebinding without reparse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fact_obj: Option<String>,
    /// `deps/<blake3>` pack holding `DependencyRecord`.
    pub dep_obj: String,
    /// Lookup index hint: document/concept title.
    pub title: String,
    /// Lookup index hint: optional `concept_key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concept_key: Option<String>,
    /// Lookup index hint: optional `resource`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// Lookup index hint: tags.
    #[serde(default)]
    pub tags: Vec<String>,
}

impl DocObjectRefs {
    /// Appends every non-empty object path referenced by this document entry into `out`.
    pub fn collect_objects(&self, out: &mut BTreeSet<String>) {
        assert_ne!(self.shard_obj, "");
        assert_ne!(self.dep_obj, "");
        out.insert(self.shard_obj.clone());
        out.insert(self.source_obj.clone());
        if let Some(fact) = &self.fact_obj {
            out.insert(fact.clone());
        }
        out.insert(self.dep_obj.clone());
    }
}

/// One immutable segment entry (`Some` = upsert, `None` = tombstone deletion).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SegmentEntry {
    /// Composite document key.
    pub key: DocumentKey,
    /// Object pack references, or `None` for a tombstone deletion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refs: Option<DocObjectRefs>,
}

/// Serialized payload stored inside `objects/segments/<blake3>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SegmentPayload {
    /// Whether this segment is a complete compacted base table or an incremental delta.
    pub is_base: bool,
    /// Deterministic key-sorted segment records.
    pub entries: Vec<SegmentEntry>,
}

/// Persisted `tables.json` manifest inside a generation directory.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TablesManifest {
    /// Optional compacted base segment object path (`segments/<blake3>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Chronologically ordered delta segment object paths (`segments/<blake3>`).
    #[serde(default)]
    pub deltas: Vec<String>,
}

impl TablesManifest {
    /// Appends every segment object path referenced by this manifest into `out`.
    pub fn collect_objects(&self, out: &mut BTreeSet<String>) {
        if let Some(base) = &self.base {
            out.insert(base.clone());
        }
        for delta in &self.deltas {
            out.insert(delta.clone());
        }
    }
}

/// Materializes the complete `DocumentKey -> DocObjectRefs` mapping by folding `base` then each
/// delta segment in chronological order.
///
/// # Errors
///
/// Returns `CoreError::CorruptStore` if any segment pack is missing, tampered, or invalid JSON.
pub fn materialize_doc_table(
    objects_root: &Path,
    manifest: &TablesManifest,
) -> Result<BTreeMap<DocumentKey, DocObjectRefs>, CoreError> {
    assert!(objects_root.is_dir());
    let mut table: BTreeMap<DocumentKey, DocObjectRefs> = BTreeMap::new();
    if let Some(base_obj) = &manifest.base {
        apply_segment_object(objects_root, base_obj, &mut table)?;
    }
    for delta_obj in &manifest.deltas {
        apply_segment_object(objects_root, delta_obj, &mut table)?;
    }
    Ok(table)
}

fn apply_segment_object(
    objects_root: &Path,
    seg_obj: &str,
    table: &mut BTreeMap<DocumentKey, DocObjectRefs>,
) -> Result<(), CoreError> {
    let raw = read_pack(objects_root, seg_obj)?;
    let payload: SegmentPayload =
        serde_json::from_slice(&raw).map_err(|e| CoreError::CorruptStore {
            message: format!("corrupt segment payload '{seg_obj}': {e}"),
        })?;
    for entry in payload.entries {
        match entry.refs {
            Some(refs) => {
                table.insert(entry.key, refs);
            }
            None => {
                table.remove(&entry.key);
            }
        }
    }
    Ok(())
}

/// Appends one incremental delta segment to `prev_manifest`, automatically compacting `base` +
/// all deltas into a fresh `base` segment when `deltas.len() >= TABLE_DELTA_SEGMENTS_MAX`.
///
/// Returns `(next_manifest, objects_written, compacted)`.
///
/// # Errors
///
/// Returns `CoreError` if serialization or object pack writes fail.
pub fn publish_table_update(
    objects_root: &Path,
    prev_manifest: Option<&TablesManifest>,
    prev_table: &BTreeMap<DocumentKey, DocObjectRefs>,
    next_full_table: &BTreeMap<DocumentKey, DocObjectRefs>,
) -> Result<(TablesManifest, u64, bool), CoreError> {
    assert!(objects_root.is_dir());
    let prev = prev_manifest.cloned().unwrap_or_default();
    let needs_compact =
        prev.base.is_none() || prev.deltas.len().saturating_add(1) > TABLE_DELTA_SEGMENTS_MAX;

    if needs_compact {
        let entries: Vec<SegmentEntry> = next_full_table
            .iter()
            .map(|(k, v)| SegmentEntry {
                key: k.clone(),
                refs: Some(v.clone()),
            })
            .collect();
        let payload = SegmentPayload {
            is_base: true,
            entries,
        };
        let bytes = serde_json::to_vec(&payload).map_err(|e| CoreError::IoError {
            message: format!("failed serializing compacted base segment: {e}"),
        })?;
        let (seg_obj, wrote) = write_pack(objects_root, ObjectCategory::Segments, &bytes)?;
        let compacted = prev.base.is_some();
        let next = TablesManifest {
            base: Some(seg_obj),
            deltas: Vec::new(),
        };
        assert_eq!(next.deltas.len(), 0);
        return Ok((next, u64::from(wrote), compacted));
    }

    let mut entries: Vec<SegmentEntry> = Vec::new();
    for key in prev_table.keys() {
        if !next_full_table.contains_key(key) {
            entries.push(SegmentEntry {
                key: key.clone(),
                refs: None,
            });
        }
    }
    for (key, next_refs) in next_full_table {
        if prev_table.get(key) != Some(next_refs) {
            entries.push(SegmentEntry {
                key: key.clone(),
                refs: Some(next_refs.clone()),
            });
        }
    }
    entries.sort_by(|a, b| a.key.cmp(&b.key));

    if entries.is_empty() {
        return Ok((prev, 0, false));
    }

    let payload = SegmentPayload {
        is_base: false,
        entries,
    };
    let bytes = serde_json::to_vec(&payload).map_err(|e| CoreError::IoError {
        message: format!("failed serializing delta segment: {e}"),
    })?;
    let (seg_obj, wrote) = write_pack(objects_root, ObjectCategory::Segments, &bytes)?;
    let mut next = prev;
    next.deltas.push(seg_obj);
    assert!(next.deltas.len() <= TABLE_DELTA_SEGMENTS_MAX);
    Ok((next, u64::from(wrote), false))
}
