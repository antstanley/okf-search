//! Deterministic opaque BLAKE3 entity identifiers, content hashes, and shard bucket hashing.

use std::fmt::Write as _;

use okf_search_types::{
    BundleKey, ConceptId, ContentHash, DocumentId, DocumentKind, EdgeId, EntityId, FieldRole,
    FootnoteDefinitionId, GenerationId, OccurrenceId, OccurrenceKind, RelationKind, RelativePath,
    SectionId, SourceDeclarationId,
};

/// Computes the canonical `blake3:<64 lowercase hex>` content hash of arbitrary bytes.
#[must_use]
pub fn content_hash_bytes(bytes: &[u8]) -> ContentHash {
    let digest = blake3::hash(bytes);
    let formatted = format!("blake3:{}", digest.to_hex());
    let parsed = ContentHash::parse(formatted);
    assert!(parsed.is_ok());
    let Ok(hash) = parsed else {
        unreachable!("blake3 hex digest is always 64 lowercase hex chars");
    };
    assert_eq!(hash.hex_digest().len(), 64);
    hash
}

/// Computes the deterministic `doc_<32hex>` identifier for a `DocumentRecord`.
#[must_use]
pub fn document_id(
    bundle_key: &BundleKey,
    relative_path: &RelativePath,
    kind: DocumentKind,
) -> DocumentId {
    let mut hasher = DomainHasher::new("okf:doc:v1");
    hasher.push_str(bundle_key.as_str());
    hasher.push_str(relative_path.as_str());
    hasher.push_str(kind.as_str());
    let raw = format!("doc_{}", hasher.finish_hex128());
    let Ok(id) = DocumentId::parse(raw) else {
        unreachable!("128-bit lowercase hex always satisfies DocumentId");
    };
    assert!(id.as_str().starts_with("doc_"));
    assert_eq!(id.as_str().len(), 36);
    id
}

/// Computes the deterministic `con_<32hex>` identifier for a `Concept`.
#[must_use]
pub fn concept_id(bundle_key: &BundleKey, concept_key: &str) -> ConceptId {
    assert_ne!(concept_key, "");
    let mut hasher = DomainHasher::new("okf:concept:v1");
    hasher.push_str(bundle_key.as_str());
    hasher.push_str(concept_key);
    let raw = format!("con_{}", hasher.finish_hex128());
    let Ok(id) = ConceptId::parse(raw) else {
        unreachable!("128-bit lowercase hex always satisfies ConceptId");
    };
    assert!(id.as_str().starts_with("con_"));
    assert_eq!(id.as_str().len(), 36);
    id
}

/// Computes the deterministic `sec_<32hex>` identifier for a `Section`.
#[must_use]
pub fn section_id(
    bundle_key: &BundleKey,
    relative_path: &RelativePath,
    heading_ancestry: &[String],
    duplicate_ordinal: u32,
) -> SectionId {
    assert_ne!(heading_ancestry.len(), 0);
    let mut hasher = DomainHasher::new("okf:section:v1");
    hasher.push_str(bundle_key.as_str());
    hasher.push_str(relative_path.as_str());
    hasher.push_u64(u64::try_from(heading_ancestry.len()).unwrap_or(0));
    for heading in heading_ancestry {
        hasher.push_str(heading);
    }
    hasher.push_u64(u64::from(duplicate_ordinal));
    let raw = format!("sec_{}", hasher.finish_hex128());
    let Ok(id) = SectionId::parse(raw) else {
        unreachable!("128-bit lowercase hex always satisfies SectionId");
    };
    assert!(id.as_str().starts_with("sec_"));
    assert_eq!(id.as_str().len(), 36);
    id
}

/// Computes the deterministic `src_<32hex>` identifier for a `SourceDeclaration`.
#[must_use]
pub fn source_declaration_id(
    bundle_key: &BundleKey,
    relative_path: &RelativePath,
    unique_id_or_ordinal: &str,
) -> SourceDeclarationId {
    assert_ne!(unique_id_or_ordinal, "");
    let mut hasher = DomainHasher::new("okf:source:v1");
    hasher.push_str(bundle_key.as_str());
    hasher.push_str(relative_path.as_str());
    hasher.push_str(unique_id_or_ordinal);
    let raw = format!("src_{}", hasher.finish_hex128());
    let Ok(id) = SourceDeclarationId::parse(raw) else {
        unreachable!("128-bit lowercase hex always satisfies SourceDeclarationId");
    };
    assert!(id.as_str().starts_with("src_"));
    assert_eq!(id.as_str().len(), 36);
    id
}

/// Computes the deterministic `fn_<32hex>` identifier for a `FootnoteDefinition`.
#[must_use]
pub fn footnote_definition_id(
    bundle_key: &BundleKey,
    relative_path: &RelativePath,
    label: &str,
    duplicate_ordinal: u32,
) -> FootnoteDefinitionId {
    assert_ne!(label, "");
    let mut hasher = DomainHasher::new("okf:fn:v1");
    hasher.push_str(bundle_key.as_str());
    hasher.push_str(relative_path.as_str());
    hasher.push_str(label);
    hasher.push_u64(u64::from(duplicate_ordinal));
    let raw = format!("fn_{}", hasher.finish_hex128());
    let Ok(id) = FootnoteDefinitionId::parse(raw) else {
        unreachable!("128-bit lowercase hex always satisfies FootnoteDefinitionId");
    };
    assert!(id.as_str().starts_with("fn_"));
    assert_eq!(id.as_str().len(), 35);
    id
}

/// Computes the deterministic `occ_<32hex>` identifier for a `ReferenceOccurrence`.
#[must_use]
pub fn occurrence_id(
    bundle_key: &BundleKey,
    relative_path: &RelativePath,
    source_hash: &ContentHash,
    byte_start: u64,
    byte_end: u64,
    kind: OccurrenceKind,
) -> OccurrenceId {
    assert!(byte_start <= byte_end);
    let mut hasher = DomainHasher::new("okf:occ:v1");
    hasher.push_str(bundle_key.as_str());
    hasher.push_str(relative_path.as_str());
    hasher.push_str(source_hash.as_str());
    hasher.push_u64(byte_start);
    hasher.push_u64(byte_end);
    hasher.push_str(kind.as_str());
    let raw = format!("occ_{}", hasher.finish_hex128());
    let Ok(id) = OccurrenceId::parse(raw) else {
        unreachable!("128-bit lowercase hex always satisfies OccurrenceId");
    };
    assert!(id.as_str().starts_with("occ_"));
    assert_eq!(id.as_str().len(), 36);
    id
}

/// Computes the deterministic `edg_<32hex>` identifier for a deduplicated `RelationEdge`.
#[must_use]
pub fn edge_id(
    from_id: &EntityId,
    kind: RelationKind,
    field_role: Option<FieldRole>,
    target_key: &str,
) -> EdgeId {
    assert_ne!(from_id.as_str(), "");
    let mut hasher = DomainHasher::new("okf:edge:v1");
    hasher.push_str(from_id.as_str());
    hasher.push_str(kind.as_str());
    hasher.push_str(field_role.map_or("", FieldRole::as_str));
    hasher.push_str(target_key);
    let raw = format!("edg_{}", hasher.finish_hex128());
    let Ok(id) = EdgeId::parse(raw) else {
        unreachable!("128-bit lowercase hex always satisfies EdgeId");
    };
    assert!(id.as_str().starts_with("edg_"));
    assert_eq!(id.as_str().len(), 36);
    id
}

/// Computes the deterministic power-of-two sharded bucket index for `(bundle_key, relative_path)`.
#[must_use]
pub fn shard_bucket(bundle_key: &BundleKey, relative_path: &RelativePath, shard_count: u32) -> u32 {
    assert!(shard_count >= 1);
    assert!(shard_count.is_power_of_two());
    let mut hasher = blake3::Hasher::new();
    hasher.update(bundle_key.as_str().as_bytes());
    hasher.update(&[0u8]);
    hasher.update(relative_path.as_str().as_bytes());
    let digest = hasher.finalize();
    let bytes = digest.as_bytes();
    let mut low = [0u8; 8];
    low.copy_from_slice(&bytes[0..8]);
    let value = u64::from_le_bytes(low);
    let mask = u64::from(shard_count.saturating_sub(1));
    let bucket_u64 = value & mask;
    let bucket = u32::try_from(bucket_u64).unwrap_or(0);
    assert!(bucket < shard_count);
    bucket
}

/// Constructs a valid `GenerationId` from epoch seconds, instance/process discriminator, and sequence.
#[must_use]
pub fn make_generation_id(epoch_secs: u64, discriminator: u32, seq: u64) -> GenerationId {
    let raw = format!("g-{epoch_secs:x}-{discriminator:x}-{seq:x}");
    let Ok(id) = GenerationId::parse(raw) else {
        unreachable!("lowercase hex components always satisfy GenerationId");
    };
    assert!(id.as_str().starts_with("g-"));
    assert!(id.as_str().len() >= 7);
    id
}

struct DomainHasher {
    inner: blake3::Hasher,
}

impl DomainHasher {
    fn new(domain_tag: &str) -> Self {
        assert_ne!(domain_tag, "");
        let mut inner = blake3::Hasher::new();
        let tag_len = u32::try_from(domain_tag.len()).unwrap_or(u32::MAX);
        inner.update(&tag_len.to_le_bytes());
        inner.update(domain_tag.as_bytes());
        Self { inner }
    }

    fn push_str(&mut self, value: &str) {
        let len = u32::try_from(value.len()).unwrap_or(u32::MAX);
        self.inner.update(&len.to_le_bytes());
        self.inner.update(value.as_bytes());
    }

    fn push_u64(&mut self, value: u64) {
        self.inner.update(&value.to_le_bytes());
    }

    fn finish_hex128(self) -> String {
        let hash = self.inner.finalize();
        let bytes = &hash.as_bytes()[0..16];
        let mut out = String::with_capacity(32);
        for &b in bytes {
            let _ = write!(&mut out, "{b:02x}");
        }
        assert_eq!(out.len(), 32);
        out
    }
}
