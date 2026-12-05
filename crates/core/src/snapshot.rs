//! Compressed single-file portable snapshot (`OSNP` v1) encoder, verifier, and decoder.
//!
//! Layout (`03-indexing-and-storage.md`):
//! - Header (16 B): magic `"OKFSNP01"` | `ver: u32_le` | `codec: u8` | `flags: u24_le`
//! - Section directory: `count: u32_le` + `count * [id u16, offset u64, comp_len u64, raw_len u64, blake3[32]]`
//! - Compressed section bodies (`0x01`..=`0x06`)
//! - Trailer (32 B): BLAKE3 digest over `bytes[0 .. len - 32]`

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use okf_search_types::{
    BundleKey, Concept, DocumentKey, DocumentRecord, FootnoteDefinition, IndexGeneration,
    ReferenceOccurrence, RelationEdge, Section, SnapshotCompression, SnapshotOptions,
    SourceDeclaration, SourceRegion, Timestamp, VersionVector, limits,
};
use serde::{Deserialize, Serialize};

use crate::dependencies::DependencyRecord;
use crate::error::CoreError;
use crate::ports::{DocumentFacts, GenerationState, IndexedDocument, RegionTerms};

const MAGIC: &[u8; 8] = b"OKFSNP01";
const HEADER_LEN: usize = 16;
const DIR_ENTRY_LEN: usize = 58;
const TRAILER_LEN: usize = 32;
const FLAG_INCLUDE_SOURCE_TEXT: u32 = 1 << 0;

const SEC_METADATA: u16 = 0x01;
const SEC_DOCUMENTS: u16 = 0x02;
const SEC_GRAPH: u16 = 0x03;
const SEC_OCCURRENCES: u16 = 0x04;
const SEC_REGIONS: u16 = 0x05;
const SEC_SOURCE_TEXT: u16 = 0x06;

#[derive(Serialize, Deserialize)]
struct MetadataSection {
    generation: IndexGeneration,
    excluded_paths: BTreeMap<BundleKey, BTreeSet<String>>,
}

#[derive(Serialize, Deserialize)]
struct DocumentEntryPayload {
    key: DocumentKey,
    record: DocumentRecord,
    concept: Option<Concept>,
    sections: Vec<Section>,
    sources: Vec<SourceDeclaration>,
    footnotes: Vec<FootnoteDefinition>,
    modified_at: Option<Timestamp>,
}

#[derive(Serialize, Deserialize)]
struct GraphEntryPayload {
    key: DocumentKey,
    edges: Vec<RelationEdge>,
    dependencies: DependencyRecord,
    facts: Option<DocumentFacts>,
}

#[derive(Serialize, Deserialize)]
struct OccurrenceEntryPayload {
    key: DocumentKey,
    occurrences: Vec<ReferenceOccurrence>,
}

#[derive(Serialize, Deserialize)]
struct RegionEntryPayload {
    key: DocumentKey,
    regions: Vec<SourceRegion>,
    #[serde(default)]
    region_terms: Vec<RegionTerms>,
}

#[derive(Serialize, Deserialize)]
struct SourceTextEntryPayload {
    key: DocumentKey,
    text: String,
}

struct EncodedSection {
    id: u16,
    compressed: Vec<u8>,
    raw_len: u64,
    blake3: [u8; 32],
}

struct DirectoryEntry {
    id: u16,
    offset: u64,
    comp_len: u64,
    raw_len: u64,
    blake3: [u8; 32],
}

/// Encodes a committed `GenerationState` into a deterministic compressed `OSNP` v1 byte vector.
pub fn encode_snapshot(
    state: &GenerationState,
    options: SnapshotOptions,
) -> Result<Vec<u8>, CoreError> {
    assert_eq!(
        state.generation.versions.snapshot_format,
        limits::SNAPSHOT_FORMAT_VERSION
    );
    let raw_sections = build_raw_sections(state, options.include_source_text)?;
    let mut total_raw: u64 = 0;
    let mut encoded = Vec::with_capacity(raw_sections.len());

    for (id, raw_bytes) in raw_sections {
        let raw_len = u64::try_from(raw_bytes.len()).unwrap_or(u64::MAX);
        total_raw = total_raw.saturating_add(raw_len);
        if total_raw > limits::SNAPSHOT_BYTES_MAX {
            return Err(CoreError::InvalidRequest {
                message: format!(
                    "snapshot uncompressed size {total_raw} exceeds ceiling {}",
                    limits::SNAPSHOT_BYTES_MAX
                ),
            });
        }
        let compressed = compress_bytes(&raw_bytes, options.compression)?;
        let blake3 = *blake3::hash(&compressed).as_bytes();
        encoded.push(EncodedSection {
            id,
            compressed,
            raw_len,
            blake3,
        });
    }

    let flags: u32 = if options.include_source_text {
        FLAG_INCLUDE_SOURCE_TEXT
    } else {
        0
    };
    let dir_size = 4usize.saturating_add(encoded.len().saturating_mul(DIR_ENTRY_LEN));
    let mut data_offset = u64::try_from(HEADER_LEN.saturating_add(dir_size)).unwrap_or(u64::MAX);
    let body_size: usize = encoded.iter().map(|s| s.compressed.len()).sum();
    let total_size = HEADER_LEN
        .saturating_add(dir_size)
        .saturating_add(body_size)
        .saturating_add(TRAILER_LEN);

    let mut out = Vec::with_capacity(total_size);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&limits::SNAPSHOT_FORMAT_VERSION.to_le_bytes());
    out.push(options.compression.codec_id());
    let flag_bytes = flags.to_le_bytes();
    out.extend_from_slice(&flag_bytes[0..3]);
    assert_eq!(out.len(), HEADER_LEN);

    let sec_count = u32::try_from(encoded.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&sec_count.to_le_bytes());
    for sec in &encoded {
        let comp_len = u64::try_from(sec.compressed.len()).unwrap_or(u64::MAX);
        out.extend_from_slice(&sec.id.to_le_bytes());
        out.extend_from_slice(&data_offset.to_le_bytes());
        out.extend_from_slice(&comp_len.to_le_bytes());
        out.extend_from_slice(&sec.raw_len.to_le_bytes());
        out.extend_from_slice(&sec.blake3);
        data_offset = data_offset.saturating_add(comp_len);
    }
    for sec in &encoded {
        out.extend_from_slice(&sec.compressed);
    }
    let trailer = blake3::hash(&out);
    out.extend_from_slice(trailer.as_bytes());
    assert_eq!(out.len(), total_size);
    Ok(out)
}

/// Verifies checksums, header bounds, version compatibility, and decodes an `OSNP` v1 snapshot.
pub fn decode_snapshot(bytes: &[u8]) -> Result<GenerationState, CoreError> {
    let min_len = HEADER_LEN.saturating_add(4).saturating_add(TRAILER_LEN);
    if bytes.len() < min_len {
        return Err(CoreError::corrupt_snapshot(
            "snapshot buffer truncated before header/trailer",
        ));
    }
    if &bytes[0..8] != MAGIC {
        return Err(CoreError::corrupt_snapshot(
            "invalid OSNP snapshot magic bytes",
        ));
    }
    let version = u32::from_le_bytes(read_arr4(&bytes[8..12]));
    if version != limits::SNAPSHOT_FORMAT_VERSION {
        return Err(CoreError::IncompatibleIndex {
            message: format!(
                "unsupported OSNP snapshot format version {version}; expected {}",
                limits::SNAPSHOT_FORMAT_VERSION
            ),
        });
    }
    let codec = SnapshotCompression::from_codec_id(bytes[12]).ok_or_else(|| {
        CoreError::corrupt_snapshot(format!("unknown OSNP compression codec {}", bytes[12]))
    })?;

    // Verify full-buffer BLAKE3 trailer BEFORE decompressing or allocating section payloads.
    let trailer_offset = bytes.len().saturating_sub(TRAILER_LEN);
    let expected_trailer = blake3::hash(&bytes[0..trailer_offset]);
    if expected_trailer.as_bytes() != &bytes[trailer_offset..] {
        return Err(CoreError::corrupt_snapshot(
            "OSNP snapshot BLAKE3 trailer checksum mismatch",
        ));
    }

    let (entries, dir_end) = parse_directory(bytes, trailer_offset)?;
    let mut section_payloads: BTreeMap<u16, Vec<u8>> = BTreeMap::new();
    let mut total_raw: u64 = 0;

    for entry in entries {
        if section_payloads.contains_key(&entry.id) {
            return Err(CoreError::corrupt_snapshot(format!(
                "duplicate OSNP section id 0x{:02x}",
                entry.id
            )));
        }
        total_raw = total_raw.saturating_add(entry.raw_len);
        if total_raw > limits::SNAPSHOT_BYTES_MAX {
            return Err(CoreError::corrupt_snapshot(
                "declared OSNP uncompressed bytes exceed SNAPSHOT_BYTES_MAX",
            ));
        }
        let start = usize::try_from(entry.offset)
            .map_err(|_| CoreError::corrupt_snapshot("section offset overflows usize"))?;
        let comp_len = usize::try_from(entry.comp_len)
            .map_err(|_| CoreError::corrupt_snapshot("section length overflows usize"))?;
        let end = start
            .checked_add(comp_len)
            .ok_or_else(|| CoreError::corrupt_snapshot("section bounds overflow"))?;
        if start < dir_end || end > trailer_offset {
            return Err(CoreError::corrupt_snapshot(
                "section overlaps header/directory or extends past snapshot trailer",
            ));
        }
        let comp_slice = &bytes[start..end];
        let actual_hash = blake3::hash(comp_slice);
        if actual_hash.as_bytes() != &entry.blake3 {
            return Err(CoreError::corrupt_snapshot(format!(
                "section 0x{:02x} BLAKE3 checksum mismatch",
                entry.id
            )));
        }
        let raw = decompress_bytes(comp_slice, codec, entry.raw_len)?;
        section_payloads.insert(entry.id, raw);
    }

    reconstruct_state(&section_payloads)
}

/// Compresses raw payload bytes using the requested pure-Rust codec.
pub fn compress_bytes(raw: &[u8], codec: SnapshotCompression) -> Result<Vec<u8>, CoreError> {
    let out = match codec {
        SnapshotCompression::None => raw.to_vec(),
        SnapshotCompression::Deflate => miniz_oxide::deflate::compress_to_vec(raw, 6),
        SnapshotCompression::Lz4 => lz4_flex::block::compress(raw),
    };
    assert!(codec != SnapshotCompression::None || out.len() == raw.len());
    Ok(out)
}

/// Decompresses payload bytes strictly bounded by `expected_raw_len` before allocation.
pub fn decompress_bytes(
    compressed: &[u8],
    codec: SnapshotCompression,
    expected_raw_len: u64,
) -> Result<Vec<u8>, CoreError> {
    if expected_raw_len > limits::SNAPSHOT_BYTES_MAX {
        return Err(CoreError::corrupt_snapshot(
            "declared decompressed size exceeds SNAPSHOT_BYTES_MAX",
        ));
    }
    let max_len = usize::try_from(expected_raw_len)
        .map_err(|_| CoreError::corrupt_snapshot("declared decompressed size overflows usize"))?;
    let raw = match codec {
        SnapshotCompression::None => compressed.to_vec(),
        SnapshotCompression::Deflate => {
            miniz_oxide::inflate::decompress_to_vec_with_limit(compressed, max_len).map_err(
                |_| CoreError::corrupt_snapshot("deflate decompression failed or exceeded bound"),
            )?
        }
        SnapshotCompression::Lz4 => {
            lz4_flex::block::decompress(compressed, max_len).map_err(|_| {
                CoreError::corrupt_snapshot("lz4 decompression failed or exceeded bound")
            })?
        }
    };
    if raw.len() != max_len {
        return Err(CoreError::corrupt_snapshot(format!(
            "decompressed byte length {} did not match declared raw_len {max_len}",
            raw.len()
        )));
    }
    assert_eq!(raw.len(), max_len);
    Ok(raw)
}

fn build_raw_sections(
    state: &GenerationState,
    include_source_text: bool,
) -> Result<Vec<(u16, Vec<u8>)>, CoreError> {
    let meta = MetadataSection {
        generation: state.generation.clone(),
        excluded_paths: state.excluded_paths.clone(),
    };
    let mut docs = Vec::with_capacity(state.documents.len());
    let mut graph = Vec::with_capacity(state.documents.len());
    let mut occs = Vec::with_capacity(state.documents.len());
    let mut regions = Vec::with_capacity(state.documents.len());
    let mut texts = Vec::new();

    for (key, doc) in &state.documents {
        docs.push(DocumentEntryPayload {
            key: key.clone(),
            record: doc.record.clone(),
            concept: doc.concept.clone(),
            sections: doc.sections.clone(),
            sources: doc.sources.clone(),
            footnotes: doc.footnotes.clone(),
            modified_at: doc.modified_at.clone(),
        });
        graph.push(GraphEntryPayload {
            key: key.clone(),
            edges: doc.edges.clone(),
            dependencies: doc.dependencies.clone(),
            facts: state.facts.get(key).map(|f| (**f).clone()),
        });
        occs.push(OccurrenceEntryPayload {
            key: key.clone(),
            occurrences: doc.occurrences.clone(),
        });
        regions.push(RegionEntryPayload {
            key: key.clone(),
            regions: doc.regions.clone(),
            region_terms: doc.region_terms.clone(),
        });
        if include_source_text && let Some(ref text) = doc.source_text {
            texts.push(SourceTextEntryPayload {
                key: key.clone(),
                text: text.clone(),
            });
        }
    }

    let mut sections = vec![
        (SEC_METADATA, to_json_vec(&meta)?),
        (SEC_DOCUMENTS, to_json_vec(&docs)?),
        (SEC_GRAPH, to_json_vec(&graph)?),
        (SEC_OCCURRENCES, to_json_vec(&occs)?),
        (SEC_REGIONS, to_json_vec(&regions)?),
    ];
    if include_source_text {
        sections.push((SEC_SOURCE_TEXT, to_json_vec(&texts)?));
    }
    assert!(sections.len() >= 5);
    Ok(sections)
}

fn parse_directory(
    bytes: &[u8],
    trailer_offset: usize,
) -> Result<(Vec<DirectoryEntry>, usize), CoreError> {
    let count = usize::try_from(u32::from_le_bytes(read_arr4(&bytes[16..20])))
        .map_err(|_| CoreError::corrupt_snapshot("section count overflows usize"))?;
    if count == 0 || count > 16 {
        return Err(CoreError::corrupt_snapshot("invalid OSNP section count"));
    }
    let dir_end = HEADER_LEN
        .saturating_add(4)
        .saturating_add(count.saturating_mul(DIR_ENTRY_LEN));
    if dir_end > trailer_offset {
        return Err(CoreError::corrupt_snapshot(
            "OSNP section directory truncated",
        ));
    }
    let mut entries = Vec::with_capacity(count);
    let mut cursor = HEADER_LEN.saturating_add(4);
    for _ in 0..count {
        let id = u16::from_le_bytes([bytes[cursor], bytes[cursor.saturating_add(1)]]);
        let offset = u64::from_le_bytes(read_arr8(
            &bytes[cursor.saturating_add(2)..cursor.saturating_add(10)],
        ));
        let comp_len = u64::from_le_bytes(read_arr8(
            &bytes[cursor.saturating_add(10)..cursor.saturating_add(18)],
        ));
        let raw_len = u64::from_le_bytes(read_arr8(
            &bytes[cursor.saturating_add(18)..cursor.saturating_add(26)],
        ));
        let mut blake3 = [0u8; 32];
        blake3.copy_from_slice(&bytes[cursor.saturating_add(26)..cursor.saturating_add(58)]);
        entries.push(DirectoryEntry {
            id,
            offset,
            comp_len,
            raw_len,
            blake3,
        });
        cursor = cursor.saturating_add(DIR_ENTRY_LEN);
    }
    assert_eq!(entries.len(), count);
    Ok((entries, dir_end))
}

fn reconstruct_state(sections: &BTreeMap<u16, Vec<u8>>) -> Result<GenerationState, CoreError> {
    let meta_bytes = sections
        .get(&SEC_METADATA)
        .ok_or_else(|| CoreError::corrupt_snapshot("missing OSNP metadata section"))?;
    let meta: MetadataSection = from_json_slice(meta_bytes)?;
    if !VersionVector::current().is_snapshot_compatible(&meta.generation.versions) {
        return Err(CoreError::IncompatibleIndex {
            message: "OSNP snapshot version vector is incompatible with this runtime".to_owned(),
        });
    }

    let docs: Vec<DocumentEntryPayload> = from_json_slice(
        sections
            .get(&SEC_DOCUMENTS)
            .ok_or_else(|| CoreError::corrupt_snapshot("missing OSNP documents section"))?,
    )?;
    let graph: Vec<GraphEntryPayload> = from_json_slice(
        sections
            .get(&SEC_GRAPH)
            .ok_or_else(|| CoreError::corrupt_snapshot("missing OSNP graph section"))?,
    )?;
    let occs: Vec<OccurrenceEntryPayload> = from_json_slice(
        sections
            .get(&SEC_OCCURRENCES)
            .ok_or_else(|| CoreError::corrupt_snapshot("missing OSNP occurrences section"))?,
    )?;
    let regions: Vec<RegionEntryPayload> = from_json_slice(
        sections
            .get(&SEC_REGIONS)
            .ok_or_else(|| CoreError::corrupt_snapshot("missing OSNP regions section"))?,
    )?;
    let texts: BTreeMap<DocumentKey, String> = match sections.get(&SEC_SOURCE_TEXT) {
        Some(raw) => from_json_slice::<Vec<SourceTextEntryPayload>>(raw)?
            .into_iter()
            .map(|e| (e.key, e.text))
            .collect(),
        None => BTreeMap::new(),
    };

    let mut graph_map: BTreeMap<DocumentKey, GraphEntryPayload> =
        graph.into_iter().map(|g| (g.key.clone(), g)).collect();
    let mut occ_map: BTreeMap<DocumentKey, Vec<ReferenceOccurrence>> =
        occs.into_iter().map(|o| (o.key, o.occurrences)).collect();
    let mut reg_map: BTreeMap<DocumentKey, (Vec<SourceRegion>, Vec<RegionTerms>)> = regions
        .into_iter()
        .map(|r| (r.key, (r.regions, r.region_terms)))
        .collect();

    let mut documents = BTreeMap::new();
    let mut facts = BTreeMap::new();
    for doc in docs {
        let g = graph_map.remove(&doc.key);
        let (edges, dependencies, doc_facts) = match g {
            Some(ge) => (ge.edges, ge.dependencies, ge.facts),
            None => (
                Vec::new(),
                DependencyRecord::for_document(doc.key.clone()),
                None,
            ),
        };
        if let Some(f) = doc_facts {
            facts.insert(doc.key.clone(), Arc::new(f));
        }
        let source_text = texts.get(&doc.key).cloned();
        let (doc_regions, doc_region_terms) = reg_map.remove(&doc.key).unwrap_or_default();
        let indexed = IndexedDocument {
            record: doc.record,
            concept: doc.concept,
            sections: doc.sections,
            sources: doc.sources,
            footnotes: doc.footnotes,
            occurrences: occ_map.remove(&doc.key).unwrap_or_default(),
            edges,
            regions: doc_regions,
            region_terms: doc_region_terms,
            dependencies,
            source_text,
            modified_at: doc.modified_at,
        };
        documents.insert(doc.key, indexed);
    }

    let doc_count = u64::try_from(documents.len()).unwrap_or(u64::MAX);
    if doc_count != meta.generation.counts.documents {
        return Err(CoreError::corrupt_snapshot(format!(
            "OSNP document count {doc_count} does not match manifest counts.documents {}",
            meta.generation.counts.documents
        )));
    }
    Ok(GenerationState {
        generation: meta.generation,
        excluded_paths: meta.excluded_paths,
        documents,
        facts,
        shard_state: None,
    })
}

fn to_json_vec<T: Serialize>(value: &T) -> Result<Vec<u8>, CoreError> {
    serde_json::to_vec(value).map_err(|err| CoreError::CorruptSnapshot {
        message: format!("failed to serialize snapshot section: {err}"),
    })
}

fn from_json_slice<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, CoreError> {
    serde_json::from_slice(bytes).map_err(|err| CoreError::CorruptSnapshot {
        message: format!("failed to deserialize snapshot section: {err}"),
    })
}

fn read_arr4(slice: &[u8]) -> [u8; 4] {
    let mut arr = [0u8; 4];
    arr.copy_from_slice(slice);
    arr
}

fn read_arr8(slice: &[u8]) -> [u8; 8] {
    let mut arr = [0u8; 8];
    arr.copy_from_slice(slice);
    arr
}
