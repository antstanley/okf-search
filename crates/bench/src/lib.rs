//! Benchmark corpus loader, deterministic stratified subset selector (`scale_100`, `scale_1k`,
//! `scale_5k`, `full`), independent parser-free oracle, and IR/attribution evaluation metrics.

pub mod metrics;
pub mod oracle;

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use thiserror::Error;

/// Crate-level error type for `okf-search-bench`.
#[derive(Debug, Error)]
pub enum BenchError {
    /// Domain or library error from `okf-search`.
    #[error(transparent)]
    Search(#[from] okf_search::Error),
    /// Validation error from `okf-search-types`.
    #[error(transparent)]
    Type(#[from] okf_search::TypeError),
    /// JSON decode or encode failure.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// Filesystem I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Invalid benchmark configuration or missing corpus.
    #[error("{0}")]
    Invalid(String),
}

/// Result alias for `okf-search-bench`.
pub type Result<T> = std::result::Result<T, BenchError>;

/// Deterministic stratified scale tier for `inkling-research-graph` benchmarks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorpusScale {
    /// 100 documents.
    Scale100,
    /// 1,000 documents.
    Scale1k,
    /// 5,000 documents.
    Scale5k,
    /// Complete corpus (23,818 documents on `inkling-research-graph`).
    Full,
}

impl CorpusScale {
    /// Target document count ceiling (`None` for [`Self::Full`]).
    #[must_use]
    pub const fn max_docs(self) -> Option<usize> {
        match self {
            Self::Scale100 => Some(100),
            Self::Scale1k => Some(1_000),
            Self::Scale5k => Some(5_000),
            Self::Full => None,
        }
    }

    /// Canonical CLI/benchmark label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Scale100 => "scale_100",
            Self::Scale1k => "scale_1k",
            Self::Scale5k => "scale_5k",
            Self::Full => "full",
        }
    }

    /// Parses a scale label (`100`, `scale_100`, `1k`, `scale_1k`, `5k`, `scale_5k`, `full`).
    ///
    /// # Errors
    ///
    /// Returns [`BenchError::Invalid`] if `raw` does not match a known scale tier.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "100" | "scale_100" => Ok(Self::Scale100),
            "1k" | "1000" | "scale_1k" => Ok(Self::Scale1k),
            "5k" | "5000" | "scale_5k" => Ok(Self::Scale5k),
            "full" | "all" => Ok(Self::Full),
            other => Err(BenchError::Invalid(format!(
                "unknown corpus scale '{other}' (expected 100, 1k, 5k, or full)"
            ))),
        }
    }

    /// Recommended Criterion `sample_size` and `measurement_time` seconds per Spec 08.
    ///
    /// Multi-second full/5k corpus operations use `sample_size(10)` and `30s` measurement time;
    /// sub-millisecond query groups use `sample_size(100)`.
    #[must_use]
    pub fn criterion_timing(self, sub_millisecond: bool) -> (usize, u64) {
        let override_secs = std::env::var("OKF_BENCH_MEASURE_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&v| v >= 1);
        if sub_millisecond {
            return (100, override_secs.unwrap_or(5));
        }
        match self {
            Self::Scale100 => (20, override_secs.unwrap_or(5)),
            Self::Scale1k => (10, override_secs.unwrap_or(10)),
            Self::Scale5k | Self::Full => (10, override_secs.unwrap_or(30)),
        }
    }
}

/// Resolves the benchmark scale list from `OKF_BENCH_SCALES` (comma-separated) or
/// `OKF_BENCH_SCALE`, falling back to `defaults`.
#[must_use]
pub fn resolve_bench_scales(defaults: &[CorpusScale]) -> Vec<CorpusScale> {
    if let Ok(raw) = std::env::var("OKF_BENCH_SCALES") {
        let parsed: Vec<CorpusScale> = raw
            .split(',')
            .filter_map(|part| CorpusScale::parse(part).ok())
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    if let Ok(raw) = std::env::var("OKF_BENCH_SCALE")
        && let Ok(scale) = CorpusScale::parse(&raw)
    {
        return vec![scale];
    }
    defaults.to_vec()
}

/// Resolves a single target scale from `OKF_BENCH_SCALE` (or the last entry of
/// `OKF_BENCH_SCALES`), falling back to `default_scale`.
#[must_use]
pub fn resolve_single_bench_scale(default_scale: CorpusScale) -> CorpusScale {
    resolve_bench_scales(&[default_scale])
        .into_iter()
        .last()
        .unwrap_or(default_scale)
}

/// Computes total regular-file bytes recursively under `root`, ignoring symlinks.
///
/// # Errors
///
/// Returns [`BenchError::Io`] on directory read failures.
pub fn directory_disk_bytes(root: &Path) -> Result<u64> {
    if !root.exists() {
        return Ok(0);
    }
    let mut total: u64 = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Ok(total)
}

/// Resolves the compiled `okf-search` CLI binary honoring `OKF_BENCH_CLI_BIN`,
/// `CARGO_TARGET_DIR`, and the default workspace `target/` directory.
#[must_use]
pub fn resolve_cli_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("OKF_BENCH_CLI_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let target_root = std::env::var("CARGO_TARGET_DIR").map_or_else(
        |_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"),
        PathBuf::from,
    );
    let release = target_root.join("release/okf-search");
    if release.is_file() {
        return Some(release);
    }
    let debug = target_root.join("debug/okf-search");
    debug.is_file().then_some(debug)
}

/// Emits a structured resource-counter line to stderr alongside Criterion output.
pub fn log_resource_line(label: &str, detail: &str) {
    let _ = writeln!(io::stderr().lock(), "[bench-resource] {label}: {detail}");
}

/// Resolves the benchmark corpus directory from `OKF_BENCH_CORPUS`, falling back to
/// `../inkling-research-graph` if present, or finally the pinned `acme_retail` fixture bundle.
#[must_use]
pub fn resolve_corpus_root() -> (String, PathBuf) {
    if let Ok(env_path) = std::env::var("OKF_BENCH_CORPUS") {
        let p = PathBuf::from(&env_path);
        if p.is_dir() {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("custom-corpus")
                .to_owned();
            return (name, p);
        }
    }
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let sibling = repo_root.join("../inkling-research-graph");
    if sibling.is_dir() {
        return ("inkling-research-graph".to_owned(), sibling);
    }
    let fallback = repo_root.join("fixtures/tree-sitter-okf/bundles/acme_retail");
    ("acme_retail".to_owned(), fallback)
}

/// Deterministic stratified Markdown subset selector over `root`.
///
/// Always retains root `index.md` plus curated directories (`notes/article/`, `notes/papers/`,
/// `notes/quantization/`, `notes/github/`), filling the remaining budget proportionally from
/// `notes/expanded/` and `notes/web/` (or remaining `.md` files) via a deterministic stride.
///
/// # Errors
///
/// Returns [`BenchError::Invalid`] if `root` is not a readable directory or [`BenchError::Io`]
/// if traversing `root` fails.
pub fn select_stratified_subset(root: &Path, scale: CorpusScale) -> Result<Vec<String>> {
    if !root.is_dir() {
        return Err(BenchError::Invalid(format!(
            "corpus root is not a readable directory: {}",
            root.display()
        )));
    }
    let mut all_md = Vec::new();
    collect_md_relative(root, root, &mut all_md)?;
    all_md.sort();

    let Some(target) = scale.max_docs() else {
        return Ok(all_md);
    };
    if all_md.len() <= target {
        return Ok(all_md);
    }

    let mut chosen: BTreeSet<String> = BTreeSet::new();
    let mut expanded: Vec<String> = Vec::new();
    let mut web: Vec<String> = Vec::new();
    let mut other: Vec<String> = Vec::new();

    for rel in &all_md {
        if is_pinned_priority_doc(rel) {
            chosen.insert(rel.clone());
        } else if rel.starts_with("notes/expanded/") {
            expanded.push(rel.clone());
        } else if rel.starts_with("notes/web/") {
            web.push(rel.clone());
        } else {
            other.push(rel.clone());
        }
    }

    let remaining = target.saturating_sub(chosen.len());
    let pool_total = expanded
        .len()
        .saturating_add(web.len())
        .saturating_add(other.len());
    if remaining > 0 && pool_total > 0 {
        let exp_quota = proportion_quota(remaining, expanded.len(), pool_total);
        let web_quota = proportion_quota(remaining, web.len(), pool_total);
        let other_quota = remaining.saturating_sub(exp_quota.saturating_add(web_quota));
        pick_deterministic_stride(&expanded, exp_quota, &mut chosen);
        pick_deterministic_stride(&web, web_quota, &mut chosen);
        pick_deterministic_stride(&other, other_quota, &mut chosen);
    }
    // Fill any rounding remainder deterministically from sorted pool.
    for rel in &all_md {
        if chosen.len() >= target {
            break;
        }
        chosen.insert(rel.clone());
    }

    let out: Vec<String> = chosen.into_iter().collect();
    assert!(out.len() <= target || out.len() <= all_md.len());
    Ok(out)
}

/// Copies only `relative_paths` from `source_root` into an isolated `TempDir` so the reference
/// corpus checkout is never mutated during write/sync benchmarks.
///
/// # Errors
///
/// Returns [`BenchError::Invalid`] if `source_root` is not a readable directory or
/// [`BenchError::Io`] if directory creation or file copy fails.
pub fn stage_subset_tempdir(source_root: &Path, relative_paths: &[String]) -> Result<TempDir> {
    if !source_root.is_dir() {
        return Err(BenchError::Invalid(format!(
            "source corpus root is not a readable directory: {}",
            source_root.display()
        )));
    }
    let dir = TempDir::new()?;
    for rel in relative_paths {
        let src = source_root.join(rel);
        let dst = dir.path().join(rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&src, &dst)?;
    }
    Ok(dir)
}

fn is_pinned_priority_doc(rel: &str) -> bool {
    rel == "index.md"
        || rel.starts_with("notes/article/")
        || rel.starts_with("notes/papers/")
        || rel.starts_with("notes/quantization/")
        || rel.starts_with("notes/github/")
        || rel == "notes/expanded/W2626778328.md"
        || rel == "notes/expanded/W2792643794.md"
        || rel == "notes/expanded/W2792643794-e609152ecb09.md"
        || rel == "notes/web/sol/source-bbc76866b234f6fa.md"
}

fn proportion_quota(remaining: usize, bucket_len: usize, total_len: usize) -> usize {
    if bucket_len == 0 || total_len == 0 {
        return 0;
    }
    let num = u128::try_from(remaining)
        .unwrap_or(0)
        .saturating_mul(u128::try_from(bucket_len).unwrap_or(0));
    let den = u128::try_from(total_len).unwrap_or(1);
    let q = num.checked_div(den).unwrap_or(0);
    usize::try_from(q).unwrap_or(bucket_len).min(bucket_len)
}

fn pick_deterministic_stride(pool: &[String], count: usize, out: &mut BTreeSet<String>) {
    if count == 0 || pool.is_empty() {
        return;
    }
    let take = count.min(pool.len());
    let step = pool.len().checked_div(take).unwrap_or(1).max(1);
    let mut idx = 0usize;
    let mut picked = 0usize;
    while picked < take && idx < pool.len() {
        out.insert(pool[idx].clone());
        picked = picked.saturating_add(1);
        idx = idx.saturating_add(step);
    }
}

fn collect_md_relative(dir: &Path, root: &Path, out: &mut Vec<String>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with('.'))
            {
                continue;
            }
            collect_md_relative(&path, root, out)?;
        } else if meta.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("md"))
            && let Ok(rel) = path.strip_prefix(root)
        {
            let posix = rel.to_string_lossy().replace('\\', "/");
            out.push(posix);
        }
    }
    Ok(())
}
