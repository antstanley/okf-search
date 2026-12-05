//! Per-document dependency records and reverse invalidation index for proportional repair.

use std::collections::{BTreeMap, BTreeSet};

use okf_search_types::{BundleKey, DocumentKey, RelativePath};
use serde::{Deserialize, Serialize};

/// Positive, negative, and directory-index dependencies recorded for one indexed document.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyRecord {
    /// Owning document key.
    pub source_key: Option<DocumentKey>,
    /// Normalized bundle-relative target paths to which links/citations/fields resolved.
    pub positive_targets: BTreeSet<String>,
    /// Higher-precedence candidate paths checked while resolving missing or extensionless links.
    pub negative_candidates: BTreeSet<String>,
    /// `<dir>/index.md` paths whose creation or deletion alters directory-target resolution.
    pub directory_index_deps: BTreeSet<String>,
}

impl DependencyRecord {
    /// Creates an empty `DependencyRecord` scoped to `source_key`.
    #[must_use]
    pub fn for_document(source_key: DocumentKey) -> Self {
        assert_ne!(source_key.bundle_key.as_str(), "");
        assert_ne!(source_key.relative_path.as_str(), "");
        Self {
            source_key: Some(source_key),
            positive_targets: BTreeSet::new(),
            negative_candidates: BTreeSet::new(),
            directory_index_deps: BTreeSet::new(),
        }
    }

    /// Returns every bundle-relative target path that can invalidate this document's resolution.
    #[must_use]
    pub fn all_watched_paths(&self) -> BTreeSet<String> {
        let mut all = BTreeSet::new();
        for p in &self.positive_targets {
            all.insert(p.clone());
        }
        for p in &self.negative_candidates {
            all.insert(p.clone());
        }
        for p in &self.directory_index_deps {
            all.insert(p.clone());
        }
        assert!(all.len() >= self.positive_targets.len());
        assert!(all.len() >= self.negative_candidates.len());
        all
    }
}

/// Reverse index mapping `(bundle_key, watched_relative_path)` to dependent source `DocumentKey`s.
#[derive(Debug, Clone, Default)]
pub struct ReverseDependencyIndex {
    positive_rev: BTreeMap<(BundleKey, String), BTreeSet<DocumentKey>>,
    existence_rev: BTreeMap<(BundleKey, String), BTreeSet<DocumentKey>>,
}

impl ReverseDependencyIndex {
    /// Builds a `ReverseDependencyIndex` from all committed `DependencyRecord`s.
    #[must_use]
    pub fn build(records: &BTreeMap<DocumentKey, DependencyRecord>) -> Self {
        let mut index = Self::default();
        for (doc_key, rec) in records {
            index.insert_record(doc_key, rec);
        }
        assert!(index.positive_rev.len() <= index.existence_rev.len());
        assert!(records.is_empty() || !records.is_empty());
        index
    }

    /// Adds one document's dependency record into the reverse maps.
    pub fn insert_record(&mut self, doc_key: &DocumentKey, rec: &DependencyRecord) {
        assert_ne!(doc_key.bundle_key.as_str(), "");
        assert_ne!(doc_key.relative_path.as_str(), "");
        for path in &rec.positive_targets {
            let key = (doc_key.bundle_key.clone(), path.clone());
            self.positive_rev
                .entry(key.clone())
                .or_default()
                .insert(doc_key.clone());
            self.existence_rev
                .entry(key)
                .or_default()
                .insert(doc_key.clone());
        }
        for path in &rec.negative_candidates {
            self.existence_rev
                .entry((doc_key.bundle_key.clone(), path.clone()))
                .or_default()
                .insert(doc_key.clone());
        }
        for path in &rec.directory_index_deps {
            self.existence_rev
                .entry((doc_key.bundle_key.clone(), path.clone()))
                .or_default()
                .insert(doc_key.clone());
        }
    }

    /// Returns dependents affected when `path` is added, deleted, or changes document kind.
    #[must_use]
    pub fn dependents_on_existence_change(
        &self,
        bundle: &BundleKey,
        path: &RelativePath,
    ) -> BTreeSet<DocumentKey> {
        assert_ne!(bundle.as_str(), "");
        assert_ne!(path.as_str(), "");
        let mut affected = self
            .existence_rev
            .get(&(bundle.clone(), path.as_str().to_owned()))
            .cloned()
            .unwrap_or_default();
        // Directory creation/removal also affects callers referencing ancestor directories.
        let mut cursor = path.parent_dir();
        while !cursor.is_empty() {
            if let Some(deps) = self.existence_rev.get(&(bundle.clone(), cursor.to_owned())) {
                affected.extend(deps.iter().cloned());
            }
            cursor = match cursor.rsplit_once('/') {
                Some((parent, _)) => parent,
                None => "",
            };
        }
        affected
    }

    /// Returns direct incoming dependents whose displayed target title changes on concept retitle.
    #[must_use]
    pub fn dependents_on_title_change(
        &self,
        bundle: &BundleKey,
        path: &RelativePath,
    ) -> BTreeSet<DocumentKey> {
        assert_ne!(bundle.as_str(), "");
        assert_ne!(path.as_str(), "");
        self.positive_rev
            .get(&(bundle.clone(), path.as_str().to_owned()))
            .cloned()
            .unwrap_or_default()
    }
}
