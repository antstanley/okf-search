//! Validated opaque entity IDs, `BundleKey`, `RelativePath`, `ContentHash`, and `GenerationId`.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::TypeError;
use crate::limits::BUNDLE_KEY_BYTES_MAX;

/// Caller-assigned stable namespace key for a registered OKF bundle.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BundleKey(String);

impl BundleKey {
    /// Parses and validates a `BundleKey` (`^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$`).
    pub fn parse(raw: impl Into<String>) -> Result<Self, TypeError> {
        let s = raw.into();
        let bytes = s.as_bytes();
        if bytes.is_empty() || bytes.len() > BUNDLE_KEY_BYTES_MAX {
            return Err(TypeError::InvalidBundleKey {
                reason: "length must be between 1 and 128 bytes",
            });
        }
        if !bytes[0].is_ascii_alphanumeric() {
            return Err(TypeError::InvalidBundleKey {
                reason: "first character must be ASCII alphanumeric",
            });
        }
        for &b in &bytes[1..] {
            if !(b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) {
                return Err(TypeError::InvalidBundleKey {
                    reason: "characters must be ASCII alphanumeric or '.', '_', '-'",
                });
            }
        }
        assert_ne!(s, "");
        assert!(s.len() <= BUNDLE_KEY_BYTES_MAX);
        Ok(Self(s))
    }

    /// Returns the underlying string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        assert_ne!(self.0, "");
        assert!(self.0.len() <= BUNDLE_KEY_BYTES_MAX);
        &self.0
    }
}

impl fmt::Display for BundleKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for BundleKey {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for BundleKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(raw).map_err(serde::de::Error::custom)
    }
}

/// Normalized POSIX-style bundle-relative path without leading `/`, `..` segments, or NUL bytes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelativePath(String);

impl RelativePath {
    /// Parses and validates a normalized POSIX-style bundle-relative path.
    pub fn parse(raw: impl Into<String>) -> Result<Self, TypeError> {
        let s = raw.into();
        if s.is_empty() {
            return Err(TypeError::InvalidRelativePath {
                reason: "path must not be empty",
            });
        }
        if s.starts_with('/') || s.ends_with('/') {
            return Err(TypeError::InvalidRelativePath {
                reason: "path must not start or end with '/'",
            });
        }
        if s.as_bytes().contains(&0) || s.contains('\\') {
            return Err(TypeError::InvalidRelativePath {
                reason: "path must not contain NUL bytes or backslashes",
            });
        }
        for segment in s.split('/') {
            if segment.is_empty() || segment == "." || segment == ".." {
                return Err(TypeError::InvalidRelativePath {
                    reason: "path must not contain empty, '.', or '..' segments",
                });
            }
        }
        assert_ne!(s, "");
        assert!(!s.starts_with('/'));
        Ok(Self(s))
    }

    /// Returns the underlying normalized POSIX path slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        assert_ne!(self.0, "");
        assert!(!self.0.starts_with('/'));
        &self.0
    }

    /// Returns the filename (final path segment).
    #[must_use]
    pub fn file_name(&self) -> &str {
        assert_ne!(self.0, "");
        let name = match self.0.rsplit_once('/') {
            Some((_, tail)) => tail,
            None => &self.0,
        };
        assert_ne!(name, "");
        name
    }

    /// Returns the parent directory path, or `""` when the file sits at bundle root.
    #[must_use]
    pub fn parent_dir(&self) -> &str {
        assert_ne!(self.0, "");
        let parent = match self.0.rsplit_once('/') {
            Some((head, _)) => head,
            None => "",
        };
        assert!(!parent.ends_with('/'));
        parent
    }

    /// Returns the OKF §2 `concept_key` (relative path with trailing `.md` or `.markdown` stripped).
    #[must_use]
    pub fn concept_key(&self) -> &str {
        assert_ne!(self.0, "");
        let stripped = self
            .0
            .strip_suffix(".md")
            .or_else(|| self.0.strip_suffix(".markdown"));
        // Hidden dotfiles literally named `.md` or `dir/.md` have no non-empty stem before the dot.
        let key = match stripped {
            Some(prefix) if !prefix.is_empty() && !prefix.ends_with('/') => prefix,
            _ => &self.0,
        };
        assert_ne!(key, "");
        assert!(!key.ends_with('/'));
        key
    }

    /// Returns the filename stem (without trailing `.md` / `.markdown` or extension).
    #[must_use]
    pub fn file_stem(&self) -> &str {
        let name = self.file_name();
        let stem = match name.rsplit_once('.') {
            Some((s, _)) if !s.is_empty() => s,
            _ => name,
        };
        assert_ne!(stem, "");
        assert!(stem.len() <= name.len());
        stem
    }
}

impl fmt::Display for RelativePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for RelativePath {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for RelativePath {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(raw).map_err(serde::de::Error::custom)
    }
}

/// Composite lookup key uniquely naming one file across registered bundles.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentKey {
    /// Owning bundle namespace key.
    pub bundle_key: BundleKey,
    /// Normalized bundle-relative path.
    pub relative_path: RelativePath,
}

impl DocumentKey {
    /// Creates a new composite `DocumentKey`.
    #[must_use]
    pub fn new(bundle_key: BundleKey, relative_path: RelativePath) -> Self {
        assert_ne!(bundle_key.as_str(), "");
        assert_ne!(relative_path.as_str(), "");
        Self {
            bundle_key,
            relative_path,
        }
    }
}

/// Algorithm-qualified content hash formatted as `<alg>:<64 lowercase hex chars>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContentHash(String);

impl ContentHash {
    /// Parses and validates an algorithm-qualified `<alg>:<64 lowercase hex>` hash.
    pub fn parse(raw: impl Into<String>) -> Result<Self, TypeError> {
        let s = raw.into();
        let Some((alg, hex)) = s.split_once(':') else {
            return Err(TypeError::InvalidContentHash {
                reason: "missing ':' separator between algorithm and hex digest",
            });
        };
        validate_hash_algorithm(alg)?;
        if hex.len() != 64 || !is_lower_hex(hex) {
            return Err(TypeError::InvalidContentHash {
                reason: "digest must be exactly 64 lowercase hexadecimal characters",
            });
        }
        assert!(s.len() > 65);
        assert!(is_lower_hex(hex));
        Ok(Self(s))
    }

    /// Returns the full `<alg>:<hex>` string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        assert!(self.0.contains(':'));
        assert!(self.0.len() > 65);
        &self.0
    }

    /// Returns the 64-character lowercase hex digest portion without algorithm prefix.
    #[must_use]
    pub fn hex_digest(&self) -> &str {
        let Some((_, hex)) = self.0.split_once(':') else {
            unreachable!("ContentHash validated on construction");
        };
        assert_eq!(hex.len(), 64);
        assert!(is_lower_hex(hex));
        hex
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for ContentHash {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ContentHash {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(raw).map_err(serde::de::Error::custom)
    }
}

/// Opaque committed index generation identifier (`g-<hex-and-dashes>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GenerationId(String);

impl GenerationId {
    /// Parses and validates a `GenerationId` matching `^g-[0-9a-f-]+$`.
    pub fn parse(raw: impl Into<String>) -> Result<Self, TypeError> {
        let s = raw.into();
        let Some(rest) = s.strip_prefix("g-") else {
            return Err(TypeError::InvalidGenerationId {
                reason: "generation id must start with 'g-'",
            });
        };
        if rest.is_empty()
            || !rest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
        {
            return Err(TypeError::InvalidGenerationId {
                reason: "generation id suffix must contain only lowercase hex digits and '-'",
            });
        }
        assert!(s.starts_with("g-"));
        assert!(s.len() >= 3);
        Ok(Self(s))
    }

    /// Returns the underlying string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        assert!(self.0.starts_with("g-"));
        assert!(self.0.len() >= 3);
        &self.0
    }
}

impl fmt::Display for GenerationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for GenerationId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for GenerationId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(raw).map_err(serde::de::Error::custom)
    }
}

macro_rules! define_typed_id {
    ($(#[$meta:meta])* $name:ident, $prefix:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl $name {
            /// Parses and validates this typed entity identifier.
            pub fn parse(raw: impl Into<String>) -> Result<Self, TypeError> {
                let s = raw.into();
                validate_prefixed_hex(&s, $prefix)?;
                assert!(s.starts_with($prefix));
                assert_eq!(s.len(), $prefix.len().saturating_add(32));
                Ok(Self(s))
            }

            /// Returns the underlying identifier string.
            #[must_use]
            pub fn as_str(&self) -> &str {
                assert!(self.0.starts_with($prefix));
                assert_eq!(self.0.len(), $prefix.len().saturating_add(32));
                &self.0
            }

            /// Converts this typed identifier into a generic `EntityId`.
            #[must_use]
            pub fn into_entity_id(self) -> EntityId {
                EntityId(self.0)
            }

            /// Clones this typed identifier as a generic `EntityId`.
            #[must_use]
            pub fn to_entity_id(&self) -> EntityId {
                EntityId(self.0.clone())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<$name> for EntityId {
            fn from(value: $name) -> Self {
                Self(value.0)
            }
        }

        impl Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: Serializer,
            {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let raw = String::deserialize(deserializer)?;
                Self::parse(raw).map_err(serde::de::Error::custom)
            }
        }
    };
}

define_typed_id!(
    /// Opaque identifier for a `DocumentRecord` (`doc_<32hex>`).
    DocumentId,
    "doc_"
);
define_typed_id!(
    /// Opaque identifier for a `Concept` (`con_<32hex>`).
    ConceptId,
    "con_"
);
define_typed_id!(
    /// Opaque identifier for a `Section` (`sec_<32hex>`).
    SectionId,
    "sec_"
);
define_typed_id!(
    /// Opaque identifier for a `SourceDeclaration` (`src_<32hex>`).
    SourceDeclarationId,
    "src_"
);
define_typed_id!(
    /// Opaque identifier for a `FootnoteDefinition` (`fn_<32hex>`).
    FootnoteDefinitionId,
    "fn_"
);
define_typed_id!(
    /// Opaque identifier for a `ReferenceOccurrence` (`occ_<32hex>`).
    OccurrenceId,
    "occ_"
);
define_typed_id!(
    /// Opaque identifier for a `RelationEdge` (`edg_<32hex>`).
    EdgeId,
    "edg_"
);

/// Prefix category of a generic `EntityId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntityIdKind {
    /// `doc_` document record.
    Document,
    /// `con_` concept.
    Concept,
    /// `sec_` section.
    Section,
    /// `src_` source declaration.
    SourceDeclaration,
    /// `fn_` footnote definition.
    FootnoteDefinition,
    /// `occ_` reference occurrence.
    Occurrence,
    /// `edg_` relation edge.
    Edge,
}

/// Polymorphic opaque entity identifier (`(doc|con|sec|src|fn|occ|edg)_<32 lowercase hex>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntityId(String);

impl EntityId {
    /// Parses and validates an opaque `EntityId`.
    pub fn parse(raw: impl Into<String>) -> Result<Self, TypeError> {
        let s = raw.into();
        let Some((prefix, hex)) = s.split_once('_') else {
            return Err(TypeError::InvalidEntityId {
                reason: "missing '_' separator between prefix and hex digest",
            });
        };
        if !matches!(prefix, "doc" | "con" | "sec" | "src" | "fn" | "occ" | "edg") {
            return Err(TypeError::InvalidEntityId {
                reason: "unrecognized entity id prefix",
            });
        }
        if hex.len() != 32 || !is_lower_hex(hex) {
            return Err(TypeError::InvalidEntityId {
                reason: "entity id suffix must be 32 lowercase hex characters",
            });
        }
        assert!(s.len() >= 35);
        assert!(is_lower_hex(hex));
        Ok(Self(s))
    }

    /// Returns the underlying identifier string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        assert!(self.0.len() >= 35);
        assert!(self.0.contains('_'));
        &self.0
    }

    /// Returns the strongly-typed prefix kind of this `EntityId`.
    #[must_use]
    pub fn kind(&self) -> EntityIdKind {
        assert!(self.0.contains('_'));
        let kind = if self.0.starts_with("doc_") {
            EntityIdKind::Document
        } else if self.0.starts_with("con_") {
            EntityIdKind::Concept
        } else if self.0.starts_with("sec_") {
            EntityIdKind::Section
        } else if self.0.starts_with("src_") {
            EntityIdKind::SourceDeclaration
        } else if self.0.starts_with("fn_") {
            EntityIdKind::FootnoteDefinition
        } else if self.0.starts_with("occ_") {
            EntityIdKind::Occurrence
        } else if self.0.starts_with("edg_") {
            EntityIdKind::Edge
        } else {
            unreachable!("EntityId validated on construction");
        };
        assert!(self.0.len() >= 35);
        kind
    }

    /// Attempts to view this `EntityId` as a `DocumentId`.
    #[must_use]
    pub fn to_document_id(&self) -> Option<DocumentId> {
        (self.kind() == EntityIdKind::Document).then(|| DocumentId(self.0.clone()))
    }

    /// Attempts to view this `EntityId` as a `ConceptId`.
    #[must_use]
    pub fn to_concept_id(&self) -> Option<ConceptId> {
        (self.kind() == EntityIdKind::Concept).then(|| ConceptId(self.0.clone()))
    }

    /// Attempts to view this `EntityId` as a `SectionId`.
    #[must_use]
    pub fn to_section_id(&self) -> Option<SectionId> {
        (self.kind() == EntityIdKind::Section).then(|| SectionId(self.0.clone()))
    }

    /// Attempts to view this `EntityId` as a `SourceDeclarationId`.
    #[must_use]
    pub fn to_source_declaration_id(&self) -> Option<SourceDeclarationId> {
        (self.kind() == EntityIdKind::SourceDeclaration)
            .then(|| SourceDeclarationId(self.0.clone()))
    }

    /// Attempts to view this `EntityId` as a `FootnoteDefinitionId`.
    #[must_use]
    pub fn to_footnote_definition_id(&self) -> Option<FootnoteDefinitionId> {
        (self.kind() == EntityIdKind::FootnoteDefinition)
            .then(|| FootnoteDefinitionId(self.0.clone()))
    }
}

impl fmt::Display for EntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for EntityId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for EntityId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(raw).map_err(serde::de::Error::custom)
    }
}

fn validate_hash_algorithm(alg: &str) -> Result<(), TypeError> {
    let bytes = alg.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_lowercase() {
        return Err(TypeError::InvalidContentHash {
            reason: "hash algorithm must begin with a lowercase ASCII letter",
        });
    }
    for &b in &bytes[1..] {
        if !(b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')) {
            return Err(TypeError::InvalidContentHash {
                reason: "hash algorithm contains invalid characters",
            });
        }
    }
    assert_ne!(alg, "");
    assert!(bytes[0].is_ascii_lowercase());
    Ok(())
}

fn validate_prefixed_hex(raw: &str, prefix: &str) -> Result<(), TypeError> {
    assert!(prefix.ends_with('_'));
    let Some(hex) = raw.strip_prefix(prefix) else {
        return Err(TypeError::InvalidEntityId {
            reason: "entity id has wrong prefix",
        });
    };
    if hex.len() != 32 || !is_lower_hex(hex) {
        return Err(TypeError::InvalidEntityId {
            reason: "entity id suffix must be 32 lowercase hex characters",
        });
    }
    assert_eq!(hex.len(), 32);
    Ok(())
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
