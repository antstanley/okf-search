//! No-symlink filesystem `SourceProvider` enforcing `AdmissionPolicy`, store-directory exclusion,
//! overlap rejection, `CORPUS_FILES_MAX`, `CORPUS_WALK_ENTRIES_MAX`, and bounded byte reads.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use okf_search_core::{
    CoreError, EnumeratedBundle, EnumeratedFile, FileStat, SourceProvider, SourceRead, WorkBudget,
};
use okf_search_types::limits::DOCUMENT_BYTES_HARD_MAX;
use okf_search_types::{
    AdmissionPolicy, BundleKey, Coverage, RelativePath, Timestamp, Truncation, TruncationKind,
};
use tracing::debug;

/// Filesystem-backed `SourceProvider` holding canonicalized, non-overlapping bundle roots.
#[derive(Debug, Clone)]
pub struct FsSourceProvider {
    bundles: BTreeMap<BundleKey, PathBuf>,
    store_dir_canonical: Option<PathBuf>,
    store_dir_raw: Option<PathBuf>,
}

impl FsSourceProvider {
    /// Creates an `FsSourceProvider` from `(BundleKey, root_dir)` pairs and an optional store dir.
    ///
    /// Rejects missing/non-directory roots, duplicate `BundleKey`s, and overlapping canonical
    /// filesystem roots with `CoreError::InvalidConfig`.
    ///
    /// # Errors
    ///
    /// Returns `CoreError::InvalidConfig` on duplicate keys, non-directory roots, or overlaps.
    pub fn new(
        roots: impl IntoIterator<Item = (BundleKey, PathBuf)>,
        store_dir: Option<PathBuf>,
    ) -> Result<Self, CoreError> {
        let mut bundles: BTreeMap<BundleKey, PathBuf> = BTreeMap::new();
        let mut canonical_list: Vec<(BundleKey, PathBuf)> = Vec::new();

        for (key, raw_root) in roots {
            if bundles.contains_key(&key) {
                return Err(CoreError::invalid_config(format!(
                    "duplicate bundle_key '{key}'"
                )));
            }
            let canonical = fs::canonicalize(&raw_root).map_err(|e| {
                CoreError::invalid_config(format!(
                    "bundle '{key}' root '{}' cannot be canonicalized: {e}",
                    raw_root.display()
                ))
            })?;
            if !canonical.is_dir() {
                return Err(CoreError::invalid_config(format!(
                    "bundle '{key}' root '{}' is not a directory",
                    canonical.display()
                )));
            }
            for (other_key, other_root) in &canonical_list {
                if canonical.starts_with(other_root) || other_root.starts_with(&canonical) {
                    return Err(CoreError::invalid_config(format!(
                        "bundle '{key}' root overlaps with bundle '{other_key}' root"
                    )));
                }
            }
            canonical_list.push((key.clone(), canonical.clone()));
            bundles.insert(key, canonical);
        }

        let store_dir_canonical = store_dir.as_deref().and_then(canonicalize_best_effort);
        assert_eq!(bundles.len(), canonical_list.len());
        Ok(Self {
            bundles,
            store_dir_canonical,
            store_dir_raw: store_dir,
        })
    }

    /// Returns the canonical root directory for `bundle`, if registered.
    #[must_use]
    pub fn root_for(&self, bundle: &BundleKey) -> Option<&Path> {
        self.bundles.get(bundle).map(PathBuf::as_path)
    }

    /// Returns an iterator over all `(BundleKey, canonical_root)` pairs.
    pub fn iter_roots(&self) -> impl Iterator<Item = (&BundleKey, &Path)> {
        self.bundles.iter().map(|(k, p)| (k, p.as_path()))
    }

    fn is_inside_store_dir(&self, candidate: &Path) -> bool {
        // Every candidate comes from an already-canonicalized bundle root with symlinks rejected,
        // so direct prefix comparison against `store_dir_canonical` / `store_dir_raw` is exact
        // without issuing a `realpath` syscall per file.
        if let Some(canon_store) = &self.store_dir_canonical
            && (candidate == canon_store || candidate.starts_with(canon_store))
        {
            return true;
        }
        if let Some(raw_store) = &self.store_dir_raw
            && (candidate == raw_store || candidate.starts_with(raw_store))
        {
            return true;
        }
        false
    }

    fn resolve_no_symlink(&self, bundle: &BundleKey, rel: &RelativePath) -> Option<PathBuf> {
        let root = self.bundles.get(bundle)?;
        let mut cursor = root.clone();
        for seg in rel.as_str().split('/') {
            if seg.is_empty() || seg == "." || seg == ".." {
                return None;
            }
            cursor.push(seg);
            let meta = fs::symlink_metadata(&cursor).ok()?;
            if meta.file_type().is_symlink() {
                return None;
            }
        }
        if self.is_inside_store_dir(&cursor) {
            return None;
        }
        Some(cursor)
    }
}

impl SourceProvider for FsSourceProvider {
    fn has_bundle(&self, bundle: &BundleKey) -> bool {
        self.bundles.contains_key(bundle)
    }

    fn enumerate_bundle(
        &self,
        bundle: &BundleKey,
        policy: &AdmissionPolicy,
        budget: &mut WorkBudget,
    ) -> Result<EnumeratedBundle, CoreError> {
        let root = self
            .bundles
            .get(bundle)
            .ok_or_else(|| CoreError::NotFound {
                message: format!("bundle '{bundle}' is not registered in FsSourceProvider"),
            })?;
        let exclude_set = build_exclude_globset(&policy.excludes)?;
        let max_doc_bytes = policy.max_document_bytes.min(DOCUMENT_BYTES_HARD_MAX);

        let mut builder = WalkBuilder::new(root);
        builder
            .follow_links(false)
            .hidden(!policy.include_hidden)
            .git_ignore(policy.respect_ignore)
            .ignore(policy.respect_ignore)
            .parents(policy.respect_ignore)
            .git_exclude(policy.respect_ignore)
            .git_global(false)
            .sort_by_file_name(Ord::cmp);

        let mut files: Vec<EnumeratedFile> = Vec::new();
        let mut excluded_paths: BTreeSet<String> = BTreeSet::new();
        let mut coverage = Coverage::default();
        let mut truncations: Vec<Truncation> = Vec::new();
        let mut walk_truncated = false;

        for entry_res in builder.build() {
            let Ok(entry) = entry_res else {
                coverage.unreadable_entries = coverage.unreadable_entries.saturating_add(1);
                continue;
            };
            let path = entry.path();
            if path == root || self.is_inside_store_dir(path) {
                continue;
            }
            if budget.walk_entries >= budget.limits.walk_entries_max {
                walk_truncated = true;
                truncations.push(Truncation::new(
                    TruncationKind::WalkEntries,
                    budget.limits.walk_entries_max,
                    None,
                    "bundle filesystem walk reached CORPUS_WALK_ENTRIES_MAX",
                ));
                break;
            }
            budget.walk_entries = budget.walk_entries.saturating_add(1);

            if !admit_walk_entry(
                root,
                path,
                policy,
                &exclude_set,
                max_doc_bytes,
                budget.limits.corpus_files_max,
                &mut files,
                &mut excluded_paths,
                &mut coverage,
                &mut truncations,
            ) {
                walk_truncated = true;
                break;
            }
        }

        files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        coverage.refresh_complete(walk_truncated);
        debug!(
            bundle = %bundle,
            admitted = files.len(),
            excluded = excluded_paths.len(),
            complete = coverage.complete,
            "enumerated filesystem bundle"
        );
        Ok(EnumeratedBundle {
            files,
            excluded_paths,
            coverage,
            truncations,
            walk_truncated,
        })
    }

    fn read_bytes_bounded(
        &self,
        bundle: &BundleKey,
        path: &RelativePath,
        max_bytes: u64,
        budget: &mut WorkBudget,
    ) -> Result<SourceRead, CoreError> {
        let effective_max = max_bytes.min(DOCUMENT_BYTES_HARD_MAX);
        let Some(full_path) = self.resolve_no_symlink(bundle, path) else {
            return Ok(SourceRead::NotFound);
        };
        let meta = match fs::symlink_metadata(&full_path) {
            Ok(m) if m.is_file() && !m.file_type().is_symlink() => m,
            Ok(_) => return Ok(SourceRead::NotFound),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(SourceRead::NotFound),
            Err(err) => {
                return Err(CoreError::IoError {
                    message: format!("failed stating '{bundle}:{path}': {err}"),
                });
            }
        };

        let stat_len = meta.len();
        if stat_len > effective_max {
            return Ok(SourceRead::Oversized { byte_len: stat_len });
        }
        if !budget.try_consume_source_file() || !budget.try_consume_source_bytes(stat_len) {
            return Ok(SourceRead::BudgetExceeded);
        }

        let file = match File::open(&full_path) {
            Ok(f) => f,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(SourceRead::NotFound),
            Err(err) => {
                return Err(CoreError::IoError {
                    message: format!("failed opening '{bundle}:{path}': {err}"),
                });
            }
        };

        // Guard against TOCTOU file growth beyond `effective_max` while reading.
        let cap_plus_one = effective_max.saturating_add(1);
        let mut bytes = Vec::with_capacity(usize::try_from(stat_len).unwrap_or(0));
        file.take(cap_plus_one)
            .read_to_end(&mut bytes)
            .map_err(|e| CoreError::IoError {
                message: format!("failed reading '{bundle}:{path}': {e}"),
            })?;
        let read_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if read_len > effective_max {
            return Ok(SourceRead::Oversized { byte_len: read_len });
        }

        let stat = FileStat {
            byte_len: read_len,
            modified_at: mtime_to_timestamp(&meta),
            is_markdown: is_markdown_extension(&full_path, true),
        };
        assert!(read_len <= effective_max);
        Ok(SourceRead::Bytes { bytes, stat })
    }

    fn stat_file(
        &self,
        bundle: &BundleKey,
        path: &RelativePath,
    ) -> Result<Option<FileStat>, CoreError> {
        let Some(full_path) = self.resolve_no_symlink(bundle, path) else {
            return Ok(None);
        };
        match fs::symlink_metadata(&full_path) {
            Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => Ok(Some(FileStat {
                byte_len: meta.len(),
                modified_at: mtime_to_timestamp(&meta),
                is_markdown: is_markdown_extension(&full_path, true),
            })),
            Ok(_) => Ok(None),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(CoreError::IoError {
                message: format!("failed stating '{bundle}:{path}': {err}"),
            }),
        }
    }
}

#[allow(clippy::too_many_arguments)] // Evaluates admission rules for a single walked filesystem entry.
fn admit_walk_entry(
    root: &Path,
    path: &Path,
    policy: &AdmissionPolicy,
    exclude_set: &GlobSet,
    max_doc_bytes: u64,
    corpus_files_max: u64,
    files: &mut Vec<EnumeratedFile>,
    excluded_paths: &mut BTreeSet<String>,
    coverage: &mut Coverage,
    truncations: &mut Vec<Truncation>,
) -> bool {
    let Ok(sym_meta) = fs::symlink_metadata(path) else {
        coverage.unreadable_entries = coverage.unreadable_entries.saturating_add(1);
        return true;
    };
    if sym_meta.file_type().is_symlink() {
        coverage.skipped_symlink_entries = coverage.skipped_symlink_entries.saturating_add(1);
        if let Some(rel_str) = to_posix_relative(root, path) {
            excluded_paths.insert(rel_str);
        }
        return true;
    }
    if sym_meta.is_dir() || !sym_meta.is_file() {
        return true;
    }
    let Some(rel_str) = to_posix_relative(root, path) else {
        return true;
    };
    if exclude_set.is_match(&rel_str) {
        excluded_paths.insert(rel_str);
        return true;
    }
    let Ok(relative_path) = RelativePath::parse(&rel_str) else {
        return true;
    };
    let ext_is_markdown = is_markdown_extension(path, policy.allow_markdown_extension);
    let is_disallowed_markdown_ext = !policy.allow_markdown_extension
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("markdown"));
    if is_disallowed_markdown_ext {
        excluded_paths.insert(rel_str);
        return true;
    }
    let byte_len = sym_meta.len();
    if ext_is_markdown && byte_len > max_doc_bytes {
        coverage.skipped_oversized_files = coverage.skipped_oversized_files.saturating_add(1);
        excluded_paths.insert(rel_str);
        return true;
    }
    let admitted_count = u64::try_from(files.len()).unwrap_or(u64::MAX);
    if admitted_count >= corpus_files_max {
        truncations.push(Truncation::new(
            TruncationKind::WalkEntries,
            corpus_files_max,
            None,
            "admitted bundle files reached CORPUS_FILES_MAX",
        ));
        return false;
    }
    files.push(EnumeratedFile {
        relative_path,
        stat: FileStat {
            byte_len,
            modified_at: mtime_to_timestamp(&sym_meta),
            is_markdown: ext_is_markdown,
        },
    });
    true
}

fn canonicalize_best_effort(path: &Path) -> Option<PathBuf> {
    if let Ok(canon) = fs::canonicalize(path) {
        return Some(canon);
    }
    // Resolve deepest existing ancestor (handles macOS `/var` -> `/private/var` for new store dirs).
    let mut tail = Vec::new();
    let mut cur = path;
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        if let Ok(mut canon_parent) = fs::canonicalize(parent) {
            for seg in tail.into_iter().rev() {
                canon_parent.push(seg);
            }
            return Some(canon_parent);
        }
        cur = parent;
    }
    None
}

fn build_exclude_globset(patterns: &[String]) -> Result<GlobSet, CoreError> {
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        let glob = GlobBuilder::new(pat)
            .literal_separator(true)
            .build()
            .map_err(|e| CoreError::invalid_config(format!("invalid exclude glob '{pat}': {e}")))?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|e| CoreError::invalid_config(format!("failed compiling exclude globs: {e}")))
}

fn to_posix_relative(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let mut parts: Vec<&str> = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(os) => parts.push(os.to_str()?),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn is_markdown_extension(path: &Path, allow_markdown_ext: bool) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    ext.eq_ignore_ascii_case("md") || (allow_markdown_ext && ext.eq_ignore_ascii_case("markdown"))
}

fn mtime_to_timestamp(meta: &fs::Metadata) -> Option<Timestamp> {
    let mtime = meta.modified().ok()?;
    let dur = mtime.duration_since(UNIX_EPOCH).ok()?;
    let secs = i64::try_from(dur.as_secs()).ok()?;
    Some(Timestamp::from_unix_secs(secs))
}
