//! Platform durability primitives (`fsync` / `F_FULLFSYNC`), atomic file replacement, and advisory
//! file locks for `okf-search-store`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fs4::fs_std::FileExt;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Flushes file data and metadata to durable storage.
///
/// On Apple platforms (`target_vendor = "apple"`), uses `F_FULLFSYNC` via `rustix` when available,
/// falling back to `fsync` on other Unix platforms and `File::sync_all` elsewhere.
///
/// # Errors
///
/// Returns any underlying OS `io::Error`.
pub fn sync_file(file: &File) -> io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        match rustix::fs::fcntl_fullfsync(file) {
            Ok(()) => Ok(()),
            Err(errno) => Err(io::Error::from_raw_os_error(errno.raw_os_error())),
        }
    }
    #[cfg(all(unix, not(target_vendor = "apple")))]
    {
        match rustix::fs::fsync(file) {
            Ok(()) => Ok(()),
            Err(errno) => Err(io::Error::from_raw_os_error(errno.raw_os_error())),
        }
    }
    #[cfg(not(unix))]
    {
        file.sync_all()
    }
}

/// Flushes a directory entry barrier to durable storage.
///
/// # Errors
///
/// Returns any underlying OS `io::Error`.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    assert_ne!(dir.as_os_str().len(), 0);
    #[cfg(unix)]
    {
        let handle = File::open(dir)?;
        sync_file(&handle)
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// Writes `bytes` to a unique sibling temporary file, flushes it, atomically renames it onto
/// `dest`, and flushes the parent directory.
///
/// # Errors
///
/// Returns an `io::Error` if creation, writing, flushing, or renaming fails.
pub fn write_atomic(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = dest
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination has no parent"))?;
    assert!(parent.exists());
    let tmp_path = stage_temp_file(parent, dest, bytes, true)?;
    if let Err(err) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    sync_dir(parent)
}

/// Atomically writes an immutable staged object or generation artifact (`write` + `rename`)
/// without issuing a per-file `F_FULLFSYNC` barrier.
///
/// Callers **must** invoke [`sync_dir`] (`F_FULLFSYNC` on Apple platforms, `fsync` on POSIX) on
/// the containing directories before committing the `CURRENT` generation pointer. On non-Apple
/// POSIX platforms, per-file `fsync` still flushes file data prior to rename.
///
/// # Errors
///
/// Returns an `io::Error` if creation, writing, flushing, or renaming fails.
pub fn write_staged_atomic(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = dest
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination has no parent"))?;
    assert!(parent.exists());
    let tmp_path = stage_temp_file(parent, dest, bytes, false)?;
    if let Err(err) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

/// Stages a temporary file and atomically renames it onto `dest`, returning a distinct flag when
/// the rename itself succeeded before the final parent-directory `fsync` failed.
///
/// Returns `Ok(())` on full durable commit, `Err((false, err))` if preparation/rename failed
/// (`dest` untouched), or `Err((true, err))` if rename succeeded but post-rename durability failed
/// (requiring `indeterminate_commit`).
pub fn write_atomic_checked_commit(
    dest: &Path,
    bytes: &[u8],
    fail_post_rename_sync: bool,
) -> Result<(), (bool, io::Error)> {
    let parent = dest.parent().ok_or_else(|| {
        (
            false,
            io::Error::new(io::ErrorKind::InvalidInput, "destination has no parent"),
        )
    })?;
    assert!(parent.exists());
    let tmp_path = stage_temp_file(parent, dest, bytes, true).map_err(|e| (false, e))?;
    if let Err(err) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err((false, err));
    }
    if fail_post_rename_sync {
        return Err((
            true,
            io::Error::other("simulated post-rename directory fsync failure"),
        ));
    }
    sync_dir(parent).map_err(|e| (true, e))
}

fn stage_temp_file(
    parent: &Path,
    dest: &Path,
    bytes: &[u8],
    full_barrier: bool,
) -> io::Result<PathBuf> {
    let base_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("staged");
    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{base_name}.{pid}.{seq}.tmp"));
    assert_ne!(tmp_path, dest);

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;
    let write_res = file.write_all(bytes).and_then(|()| {
        if full_barrier {
            sync_file(&file)
        } else {
            sync_staged_file(&file)
        }
    });
    if let Err(err) = write_res {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    drop(file);
    Ok(tmp_path)
}

#[cfg_attr(target_vendor = "apple", allow(clippy::unnecessary_wraps))]
fn sync_staged_file(file: &File) -> io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        // On APFS, the batch's subsequent `sync_object_dirs` / `sync_dir` `F_FULLFSYNC` flushes
        // all staged file data and renames in one volume-wide barrier prior to `CURRENT` commit.
        let _ = file;
        Ok(())
    }
    #[cfg(all(unix, not(target_vendor = "apple")))]
    {
        match rustix::fs::fsync(file) {
            Ok(()) => Ok(()),
            Err(errno) => Err(io::Error::from_raw_os_error(errno.raw_os_error())),
        }
    }
    #[cfg(not(unix))]
    {
        file.sync_all()
    }
}

/// Exclusive advisory writer lock guard held on `<store_dir>/lock`.
#[derive(Debug)]
pub struct ExclusiveLockGuard {
    file: File,
}

impl ExclusiveLockGuard {
    /// Creates or opens `path` and blocks until an exclusive advisory lock is acquired.
    ///
    /// # Errors
    ///
    /// Returns any I/O error opening or locking the file.
    pub fn acquire(path: &Path) -> io::Result<Self> {
        assert_ne!(path.as_os_str().len(), 0);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        FileExt::lock_exclusive(&file)?;
        Ok(Self { file })
    }
}

impl Drop for ExclusiveLockGuard {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

/// Shared advisory reader lease guard held on `<store_dir>/generations/<gen_id>/lease`.
#[derive(Debug)]
pub struct SharedLeaseGuard {
    file: File,
}

impl SharedLeaseGuard {
    /// Opens an existing `lease` file read-only (creating zero files) and acquires a shared flock.
    ///
    /// # Errors
    ///
    /// Returns any I/O error opening or locking `path`.
    pub fn acquire_existing(path: &Path) -> io::Result<Self> {
        assert_ne!(path.as_os_str().len(), 0);
        let file = File::open(path)?;
        FileExt::lock_shared(&file)?;
        Ok(Self { file })
    }
}

impl Drop for SharedLeaseGuard {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

/// Attempts a non-blocking exclusive lock on a generation `lease` file before reclaiming it.
///
/// Returns `Ok(Some(file))` if the generation has zero active readers, or `Ok(None)` if a shared
/// reader lease is currently active (or the file does not exist).
///
/// # Errors
///
/// Returns non-contention OS I/O errors.
pub fn try_lock_lease_for_reclaim(path: &Path) -> io::Result<Option<File>> {
    assert_ne!(path.as_os_str().len(), 0);
    let file = match OpenOptions::new().read(true).write(true).open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    match FileExt::try_lock_exclusive(&file) {
        Ok(true) => Ok(Some(file)),
        Ok(false) => Ok(None),
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(err) => Err(err),
    }
}
