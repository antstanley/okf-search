//! Atomic file I/O helpers for `--snapshot`, `export`, and `import` (single-file `OSNP` and
//! sharded `OSNM`/`OSNS` directories).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use okf_search::{ErrorCode, ShardManifest, ShardedSnapshotBundle};

use crate::CliError;

static SNAP_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Atomically writes `bytes` to `dest` via a unique sibling temp file, `sync_all`, and rename.
pub(crate) fn write_file_atomic(dest: &Path, bytes: &[u8]) -> Result<(), CliError> {
    assert_ne!(dest.as_os_str().len(), 0);
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| {
        CliError::operational(
            ErrorCode::IoError,
            format!(
                "failed creating parent directory '{}': {e}",
                parent.display()
            ),
        )
    })?;

    let base = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("snapshot");
    let seq = SNAP_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{base}.{}.{seq}.tmp", std::process::id()));
    assert_ne!(tmp_path, dest);

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|e| {
            CliError::operational(
                ErrorCode::IoError,
                format!("failed creating temp file '{}': {e}", tmp_path.display()),
            )
        })?;

    if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(CliError::operational(
            ErrorCode::IoError,
            format!("failed writing '{}': {err}", dest.display()),
        ));
    }
    drop(file);

    if let Err(err) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CliError::operational(
            ErrorCode::IoError,
            format!(
                "failed renaming temp snapshot to '{}': {err}",
                dest.display()
            ),
        ));
    }
    Ok(())
}

/// Reads a single-file `OSNP` snapshot from disk.
pub(crate) fn read_snapshot_file(path: &Path) -> Result<Vec<u8>, CliError> {
    assert_ne!(path.as_os_str().len(), 0);
    fs::read(path).map_err(|e| {
        CliError::operational(
            ErrorCode::IoError,
            format!("failed reading snapshot '{}': {e}", path.display()),
        )
    })
}

/// Writes a sharded `OSNM`/`OSNS` bundle directory atomically (shards first, then `manifest.osnm`).
pub(crate) fn write_sharded_bundle(
    dir: &Path,
    bundle: &ShardedSnapshotBundle,
) -> Result<(), CliError> {
    assert_ne!(dir.as_os_str().len(), 0);
    fs::create_dir_all(dir).map_err(|e| {
        CliError::operational(
            ErrorCode::IoError,
            format!(
                "failed creating sharded export dir '{}': {e}",
                dir.display()
            ),
        )
    })?;
    for shard in &bundle.shards {
        let dest = safe_child_path(dir, shard.descriptor.file.as_str())?;
        write_file_atomic(&dest, &shard.bytes)?;
    }
    write_file_atomic(&dir.join("manifest.osnm"), &bundle.manifest_bytes)?;
    Ok(())
}

/// Reads `manifest.osnm` and every referenced `.osns` shard file from a sharded export directory.
pub(crate) fn read_sharded_bundle(dir: &Path) -> Result<(Vec<u8>, Vec<Vec<u8>>), CliError> {
    let manifest_path = if dir.is_file() {
        dir.to_path_buf()
    } else {
        dir.join("manifest.osnm")
    };
    let base_dir = manifest_path.parent().unwrap_or_else(|| Path::new("."));
    let manifest_bytes = fs::read(&manifest_path).map_err(|e| {
        CliError::operational(
            ErrorCode::IoError,
            format!("failed reading manifest '{}': {e}", manifest_path.display()),
        )
    })?;
    let manifest: ShardManifest = serde_json::from_slice(&manifest_bytes).map_err(|e| {
        CliError::operational(
            ErrorCode::CorruptSnapshot,
            format!("corrupt manifest.osnm JSON: {e}"),
        )
    })?;

    let mut frames = Vec::with_capacity(manifest.shards.len());
    for desc in &manifest.shards {
        let shard_path = safe_child_path(base_dir, desc.file.as_str())?;
        let bytes = fs::read(&shard_path).map_err(|e| {
            CliError::operational(
                ErrorCode::CorruptSnapshot,
                format!("missing shard file '{}': {e}", desc.file),
            )
        })?;
        frames.push(bytes);
    }
    assert_eq!(frames.len(), manifest.shards.len());
    Ok((manifest_bytes, frames))
}

fn safe_child_path(dir: &Path, file_name: &str) -> Result<PathBuf, CliError> {
    let has_osns_ext = Path::new(file_name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("osns"));
    if file_name.is_empty()
        || file_name.contains('/')
        || file_name.contains('\\')
        || file_name.contains(':')
        || file_name == "."
        || file_name == ".."
        || !has_osns_ext
    {
        return Err(CliError::operational(
            ErrorCode::CorruptSnapshot,
            format!("unsafe shard file name '{file_name}'"),
        ));
    }
    Ok(dir.join(file_name))
}
