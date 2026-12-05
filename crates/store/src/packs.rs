//! Content-addressed zstd-compressed `OSR1` object packs with pre-decompression BLAKE3 and
//! size-cap verification.

use std::fs;
use std::path::Path;

use okf_search_core::CoreError;
use okf_search_types::limits::{PACK_DECOMPRESSED_BYTES_MAX, STORE_FORMAT_VERSION};

use crate::durable::{sync_dir, write_staged_atomic};

/// Four-byte `OSR1` object pack magic.
const OSR1_MAGIC: [u8; 4] = *b"OSR1";
/// Fixed header size: magic (4) + `format_ver` (4) + `raw_len` (8) + `raw_blake3` (32).
const OSR1_HEADER_BYTES: usize = 48;
/// Trailing BLAKE3 checksum size in bytes.
const OSR1_TRAILER_BYTES: usize = 32;
/// Minimum valid frame size in bytes (header + trailer).
const OSR1_MIN_FRAME_BYTES: usize = OSR1_HEADER_BYTES + OSR1_TRAILER_BYTES;
/// Default zstd compression level for native packs.
const ZSTD_LEVEL: i32 = 3;

/// Object category subdirectory beneath `<store_dir>/objects/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ObjectCategory {
    /// Per-document entities, sections, occurrences, edges.
    Shards,
    /// Per-document `SourceRegion` windows and optional retained text.
    Sources,
    /// Cached `DocumentFacts` for incremental rebinding without reparsing.
    Facts,
    /// Per-document `DependencyRecord` packs.
    Deps,
    /// Immutable keyed base/delta segment tables.
    Segments,
}

impl ObjectCategory {
    /// All five canonical subdirectories under `objects/`.
    pub const ALL: [Self; 5] = [
        Self::Shards,
        Self::Sources,
        Self::Facts,
        Self::Deps,
        Self::Segments,
    ];

    /// Subdirectory name under `<store_dir>/objects/`.
    #[must_use]
    pub const fn dir_name(self) -> &'static str {
        match self {
            Self::Shards => "shards",
            Self::Sources => "sources",
            Self::Facts => "facts",
            Self::Deps => "deps",
            Self::Segments => "segments",
        }
    }
}

/// Ensures `objects/` and all five category subdirectories exist.
///
/// # Errors
///
/// Returns `CoreError::IoError` if directory creation fails.
pub fn ensure_object_dirs(objects_root: &Path) -> Result<(), CoreError> {
    assert_ne!(objects_root.as_os_str().len(), 0);
    for cat in ObjectCategory::ALL {
        let dir = objects_root.join(cat.dir_name());
        fs::create_dir_all(&dir).map_err(|e| CoreError::IoError {
            message: format!("failed creating object dir '{}': {e}", cat.dir_name()),
        })?;
    }
    assert!(objects_root.is_dir());
    Ok(())
}

/// Flushes all five object category directories to durable storage.
///
/// # Errors
///
/// Returns `CoreError::IoError` if any directory flush fails.
pub fn sync_object_dirs(objects_root: &Path) -> Result<(), CoreError> {
    assert!(objects_root.is_dir());
    for cat in ObjectCategory::ALL {
        let dir = objects_root.join(cat.dir_name());
        if dir.is_dir() {
            sync_dir(&dir).map_err(|e| CoreError::IoError {
                message: format!("failed syncing object dir '{}': {e}", cat.dir_name()),
            })?;
        }
    }
    sync_dir(objects_root).map_err(|e| CoreError::IoError {
        message: format!("failed syncing objects root: {e}"),
    })
}

/// Encodes `raw_bytes` into a verified `OSR1` zstd frame.
///
/// # Errors
///
/// Returns `CoreError::InvalidRequest` if `raw_bytes` exceeds `PACK_DECOMPRESSED_BYTES_MAX`, or
/// `CoreError::IoError` if zstd compression fails.
pub fn encode_osr1_frame(raw_bytes: &[u8]) -> Result<Vec<u8>, CoreError> {
    let raw_len = u64::try_from(raw_bytes.len()).unwrap_or(u64::MAX);
    if raw_len > PACK_DECOMPRESSED_BYTES_MAX {
        return Err(CoreError::InvalidRequest {
            message: format!(
                "pack payload ({raw_len} bytes) exceeds PACK_DECOMPRESSED_BYTES_MAX ({PACK_DECOMPRESSED_BYTES_MAX})"
            ),
        });
    }
    let raw_hash = blake3::hash(raw_bytes);
    let compressed =
        zstd::bulk::compress(raw_bytes, ZSTD_LEVEL).map_err(|e| CoreError::IoError {
            message: format!("zstd compression failed: {e}"),
        })?;

    let total_len = OSR1_HEADER_BYTES
        .saturating_add(compressed.len())
        .saturating_add(OSR1_TRAILER_BYTES);
    let mut frame = Vec::with_capacity(total_len);
    frame.extend_from_slice(&OSR1_MAGIC);
    frame.extend_from_slice(&STORE_FORMAT_VERSION.to_le_bytes());
    frame.extend_from_slice(&raw_len.to_le_bytes());
    frame.extend_from_slice(raw_hash.as_bytes());
    frame.extend_from_slice(&compressed);

    let trailer = blake3::hash(&frame);
    frame.extend_from_slice(trailer.as_bytes());

    assert_eq!(frame.len(), total_len);
    assert!(frame.len() >= OSR1_MIN_FRAME_BYTES);
    Ok(frame)
}

/// Verifies frame checksum, magic, version, and `raw_len <= PACK_DECOMPRESSED_BYTES_MAX` **before**
/// allocating or decompressing `frame`.
///
/// # Errors
///
/// Returns `CoreError::CorruptStore` if any integrity or framing check fails, or
/// `CoreError::IncompatibleIndex` if the pack's `STORE_FORMAT_VERSION` differs.
pub fn decode_osr1_frame(
    frame: &[u8],
    expected_frame_hex: Option<&str>,
) -> Result<Vec<u8>, CoreError> {
    if frame.len() < OSR1_MIN_FRAME_BYTES {
        return Err(CoreError::CorruptStore {
            message: format!("OSR1 pack truncated ({} bytes)", frame.len()),
        });
    }
    if let Some(expected_hex) = expected_frame_hex {
        let actual_hex = blake3::hash(frame).to_hex();
        if actual_hex.as_str() != expected_hex {
            return Err(CoreError::CorruptStore {
                message: format!(
                    "OSR1 pack content hash mismatch: expected {expected_hex}, got {actual_hex}"
                ),
            });
        }
    }

    let payload_end = frame.len().saturating_sub(OSR1_TRAILER_BYTES);
    let expected_trailer = &frame[payload_end..];
    let actual_trailer = blake3::hash(&frame[..payload_end]);
    if actual_trailer.as_bytes() != expected_trailer {
        return Err(CoreError::CorruptStore {
            message: "OSR1 pack trailer BLAKE3 verification failed".to_owned(),
        });
    }

    if frame[0..4] != OSR1_MAGIC {
        return Err(CoreError::CorruptStore {
            message: "OSR1 pack magic mismatch".to_owned(),
        });
    }
    let format_ver = u32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]);
    if format_ver != STORE_FORMAT_VERSION {
        return Err(CoreError::IncompatibleIndex {
            message: format!(
                "OSR1 pack version {format_ver} does not match expected {STORE_FORMAT_VERSION}"
            ),
        });
    }

    let raw_len = u64::from_le_bytes([
        frame[8], frame[9], frame[10], frame[11], frame[12], frame[13], frame[14], frame[15],
    ]);
    if raw_len > PACK_DECOMPRESSED_BYTES_MAX {
        return Err(CoreError::CorruptStore {
            message: format!(
                "OSR1 pack declared raw_len {raw_len} exceeds PACK_DECOMPRESSED_BYTES_MAX ({PACK_DECOMPRESSED_BYTES_MAX})"
            ),
        });
    }
    let capacity = usize::try_from(raw_len).map_err(|_| CoreError::CorruptStore {
        message: format!("OSR1 pack raw_len {raw_len} overflows host usize"),
    })?;
    let expected_raw_hash = &frame[16..48];
    let compressed = &frame[OSR1_HEADER_BYTES..payload_end];

    let decoded =
        zstd::bulk::decompress(compressed, capacity).map_err(|e| CoreError::CorruptStore {
            message: format!("OSR1 zstd decompression failed: {e}"),
        })?;
    if u64::try_from(decoded.len()).unwrap_or(u64::MAX) != raw_len {
        return Err(CoreError::CorruptStore {
            message: format!(
                "OSR1 decompressed length {} does not match header raw_len {raw_len}",
                decoded.len()
            ),
        });
    }
    let actual_raw_hash = blake3::hash(&decoded);
    if actual_raw_hash.as_bytes() != expected_raw_hash {
        return Err(CoreError::CorruptStore {
            message: "OSR1 decompressed payload BLAKE3 mismatch".to_owned(),
        });
    }
    assert_eq!(decoded.len(), capacity);
    Ok(decoded)
}

/// Content-addressed write of `raw_bytes` under `objects/<category>/<blake3_hex>`.
///
/// Returns `(relative_object_path, wrote_new_file)` where `relative_object_path` has the form
/// `"<category>/<64-char-hex>"`.
///
/// # Errors
///
/// Returns `CoreError` if encoding or atomic disk persistence fails.
pub fn write_pack(
    objects_root: &Path,
    category: ObjectCategory,
    raw_bytes: &[u8],
) -> Result<(String, bool), CoreError> {
    assert!(objects_root.is_dir());
    let frame = encode_osr1_frame(raw_bytes)?;
    let frame_hex = blake3::hash(&frame).to_hex().to_string();
    assert_eq!(frame_hex.len(), 64);

    let rel_path = format!("{}/{frame_hex}", category.dir_name());
    let full_path = objects_root.join(category.dir_name()).join(&frame_hex);
    if full_path.exists() {
        return Ok((rel_path, false));
    }
    write_staged_atomic(&full_path, &frame).map_err(|e| CoreError::IoError {
        message: format!("failed writing pack '{rel_path}': {e}"),
    })?;
    Ok((rel_path, true))
}

/// Reads and verifies an `OSR1` object pack by its relative path `"<category>/<64-char-hex>"`.
///
/// # Errors
///
/// Returns `CoreError::CorruptStore` on missing, tampered, or malformed packs.
pub fn read_pack(objects_root: &Path, object_rel_path: &str) -> Result<Vec<u8>, CoreError> {
    let (cat_str, hex) =
        object_rel_path
            .split_once('/')
            .ok_or_else(|| CoreError::CorruptStore {
                message: format!("invalid object path '{object_rel_path}'"),
            })?;
    if !is_valid_category(cat_str) || !is_hex_64(hex) {
        return Err(CoreError::CorruptStore {
            message: format!("malformed object path '{object_rel_path}'"),
        });
    }
    let full_path = objects_root.join(cat_str).join(hex);
    let frame = fs::read(&full_path).map_err(|e| CoreError::CorruptStore {
        message: format!("failed reading pack '{object_rel_path}': {e}"),
    })?;
    decode_osr1_frame(&frame, Some(hex))
}

/// Validates that `s` is one of the five canonical object category directory names.
#[must_use]
pub fn is_valid_category(s: &str) -> bool {
    ObjectCategory::ALL.iter().any(|c| c.dir_name() == s)
}

/// Validates that `s` is a 64-character lowercase hexadecimal BLAKE3 digest.
#[must_use]
pub fn is_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
