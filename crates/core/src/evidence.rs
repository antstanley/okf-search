//! Request-local hash-verified source capture, structural excerpt assembly, overlap
//! deduplication, and per-claim `[^label]` attribution joining into `sources_table`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use okf_search_types::{
    ContentHash, DocumentKey, Excerpt, ExcerptRole, LineSpan, OccurrenceKind, SourceDeclaration,
    SourceIdentity, SourceSpan, SourceVerification, StalenessReport, Timestamp, TruncationKind,
    limits,
};

use crate::error::CoreError;
use crate::id_gen::content_hash_bytes;
use crate::ports::{IndexSnapshot, IndexedDocument, SourceProvider, SourceRead, WorkBudget};

type VerifiedTextAndLines = (Arc<str>, Arc<[usize]>);

/// Cached outcome of capturing and hash-verifying one document's source bytes within a request.
#[derive(Debug, Clone)]
pub enum CapturedSource {
    /// Bytes verified verbatim against `DocumentRecord.source_hash`.
    Verified {
        /// Exact UTF-8 source text (reference-counted to avoid cloning megabyte files per excerpt).
        text: Arc<str>,
        /// Precomputed 1-based line start byte offsets for O(1) line slicing.
        line_starts: Arc<[usize]>,
        /// Observed byte length for mid-request drift detection.
        observed_len: u64,
        /// Observed modification timestamp for mid-request drift detection.
        observed_mtime: Option<Timestamp>,
        /// Whether these bytes came from an external live `SourceProvider`.
        from_external: bool,
    },
    /// Verification failed or source could not be read; excerpts MUST be withheld.
    Withheld {
        /// Honest verification status.
        status: SourceVerification,
        /// Observed hash if bytes were read but differed from indexed hash.
        observed_hash: Option<ContentHash>,
    },
}

/// Request-local cache ensuring each document is read and hashed at most once per query,
/// detecting mid-request drift, and assembling deduplicated shared attribution tables.
pub struct EvidenceContext<'a> {
    snapshot: &'a dyn IndexSnapshot,
    source: &'a dyn SourceProvider,
    captures: BTreeMap<DocumentKey, CapturedSource>,
    source_identities: BTreeMap<String, SourceIdentity>,
    sources_table: BTreeMap<String, SourceDeclaration>,
    source_key_by_id: BTreeMap<String, String>,
    next_source_ordinal: u32,
    changed_paths: BTreeSet<String>,
    delivered_excerpts: BTreeSet<(String, String, String, u32, u32)>,
}

impl<'a> EvidenceContext<'a> {
    /// Creates an empty request-local `EvidenceContext`.
    #[must_use]
    pub fn new(snapshot: &'a dyn IndexSnapshot, source: &'a dyn SourceProvider) -> Self {
        Self {
            snapshot,
            source,
            captures: BTreeMap::new(),
            source_identities: BTreeMap::new(),
            sources_table: BTreeMap::new(),
            source_key_by_id: BTreeMap::new(),
            next_source_ordinal: 1,
            changed_paths: BTreeSet::new(),
            delivered_excerpts: BTreeSet::new(),
        }
    }

    /// Captures and BLAKE3-verifies the UTF-8 source text of `doc` once per request.
    ///
    /// Fails closed with `CoreError::SourceMismatch` if live metadata shifts mid-request.
    pub fn capture_verified_text(
        &mut self,
        key: &DocumentKey,
        doc: &IndexedDocument,
        budget: &mut WorkBudget,
    ) -> Result<Option<Arc<str>>, CoreError> {
        Ok(self
            .capture_verified_with_lines(key, doc, budget)?
            .map(|(text, _)| text))
    }

    fn capture_verified_with_lines(
        &mut self,
        key: &DocumentKey,
        doc: &IndexedDocument,
        budget: &mut WorkBudget,
    ) -> Result<Option<VerifiedTextAndLines>, CoreError> {
        let id_key = identity_map_key(key);
        if let Some(cached) = self.captures.get(key) {
            return match cached {
                CapturedSource::Verified {
                    text,
                    line_starts,
                    observed_len,
                    observed_mtime,
                    from_external,
                } => {
                    // Fail closed if a live external file disappears or shifts size/mtime mid-request.
                    if *from_external {
                        match self.source.stat_file(&key.bundle_key, &key.relative_path)? {
                            None => {
                                return Err(CoreError::SourceMismatch {
                                    message: format!(
                                        "source '{}' disappeared mid-request",
                                        key.relative_path
                                    ),
                                });
                            }
                            Some(stat)
                                if stat.byte_len != *observed_len
                                    || stat.modified_at != *observed_mtime =>
                            {
                                return Err(CoreError::SourceMismatch {
                                    message: format!(
                                        "source '{}' modified mid-request",
                                        key.relative_path
                                    ),
                                });
                            }
                            Some(_) => {}
                        }
                    }
                    Ok(Some((Arc::clone(text), Arc::clone(line_starts))))
                }
                CapturedSource::Withheld { .. } => Ok(None),
            };
        }

        // Prefer live filesystem verification when external provider has the file;
        // otherwise verify retained snapshot/memory source text against `source_hash`.
        let capture = self.load_and_verify(key, doc, budget)?;
        let (identity, result_pair) = match &capture {
            CapturedSource::Verified {
                text, line_starts, ..
            } => (
                SourceIdentity {
                    bundle_key: key.bundle_key.clone(),
                    relative_path: key.relative_path.clone(),
                    indexed_hash: Some(doc.record.source_hash.clone()),
                    observed_hash: Some(doc.record.source_hash.clone()),
                    verification: SourceVerification::Verified,
                },
                Some((Arc::clone(text), Arc::clone(line_starts))),
            ),
            CapturedSource::Withheld {
                status,
                observed_hash,
            } => {
                if *status == SourceVerification::Mismatch {
                    self.changed_paths.insert(id_key.clone());
                }
                (
                    SourceIdentity {
                        bundle_key: key.bundle_key.clone(),
                        relative_path: key.relative_path.clone(),
                        indexed_hash: Some(doc.record.source_hash.clone()),
                        observed_hash: observed_hash.clone(),
                        verification: *status,
                    },
                    None,
                )
            }
        };
        self.source_identities.insert(id_key, identity);
        self.captures.insert(key.clone(), capture);
        Ok(result_pair)
    }

    /// Assembles one hash-verified `Excerpt` covering `[start_line, end_line]` expanded by
    /// `context_lines`, attaching heading/table/fence context and joining `[^label]` citations.
    /// Returns `Ok(None)` if source is withheld or an identical excerpt was already delivered.
    #[allow(clippy::too_many_arguments)] // Combines verified source capture, span context, table/fence metadata, and attribution.
    pub fn build_excerpt(
        &mut self,
        key: &DocumentKey,
        doc: &IndexedDocument,
        role: ExcerptRole,
        target_lines: LineSpan,
        context_lines: u32,
        heading_ancestry: Vec<String>,
        table_header_span: Option<SourceSpan>,
        fence_info: Option<String>,
        budget: &mut WorkBudget,
    ) -> Result<Option<Excerpt>, CoreError> {
        if budget.context_windows >= budget.limits.context_windows_max {
            budget.record_truncation(
                TruncationKind::ContextWindows,
                u64::from(budget.limits.context_windows_max),
                Some(1),
                "excerpt context window evaluation cap reached",
            );
            return Ok(None);
        }
        budget.context_windows = budget.context_windows.saturating_add(1);

        let Some((full_text, line_starts)) = self.capture_verified_with_lines(key, doc, budget)?
        else {
            return Ok(None);
        };
        let total_lines = u32::try_from(line_starts.len()).unwrap_or(u32::MAX).max(1);
        let start_line = target_lines.start_line.saturating_sub(context_lines).max(1);
        let end_line = target_lines
            .end_line
            .saturating_add(context_lines)
            .min(total_lines);

        let dedup_key = (
            key.bundle_key.as_str().to_owned(),
            key.relative_path.as_str().to_owned(),
            doc.record.source_hash.as_str().to_owned(),
            start_line,
            end_line,
        );
        if !self.delivered_excerpts.insert(dedup_key) {
            return Ok(None);
        }

        let bstart = byte_offset_of_line(&line_starts, start_line);
        let bend = byte_end_of_line(&line_starts, full_text.len(), end_line);
        let slice_text = full_text[bstart..bend].to_owned();
        let span = SourceSpan::new(
            u64::try_from(bstart).unwrap_or(u64::MAX),
            u64::try_from(bend).unwrap_or(u64::MAX),
            start_line,
            end_line,
        )?;

        let table_header = table_header_span.and_then(|ths| {
            let ts = usize::try_from(ths.byte_start).unwrap_or(full_text.len());
            let te = usize::try_from(ths.byte_end).unwrap_or(full_text.len());
            (ts < te
                && te <= full_text.len()
                && full_text.is_char_boundary(ts)
                && full_text.is_char_boundary(te))
            .then(|| full_text[ts..te].trim_end().to_owned())
        });

        let (source_refs, attribution_complete) = self.join_citations_in_span(doc, span);
        assert_eq!(
            span.byte_len(),
            u64::try_from(slice_text.len()).unwrap_or(u64::MAX)
        );
        Ok(Some(Excerpt {
            role,
            bundle_key: key.bundle_key.clone(),
            relative_path: key.relative_path.clone(),
            source_hash: doc.record.source_hash.clone(),
            span,
            text: slice_text,
            heading_ancestry,
            table_header,
            fence_info,
            source_refs,
            attribution_complete,
        }))
    }

    /// Ensures a `NotRead` identity entry exists for referenced documents whose source wasn't opened.
    pub fn record_unopened_identity(&mut self, key: &DocumentKey, doc: &IndexedDocument) {
        let id_key = identity_map_key(key);
        self.source_identities
            .entry(id_key)
            .or_insert_with(|| SourceIdentity {
                bundle_key: key.bundle_key.clone(),
                relative_path: key.relative_path.clone(),
                indexed_hash: Some(doc.record.source_hash.clone()),
                observed_hash: None,
                verification: SourceVerification::NotRead,
            });
    }

    /// Consumes this context and returns `(source_identities, sources_table, extra_changed_paths)`.
    #[must_use]
    pub fn into_tables(
        self,
    ) -> (
        BTreeMap<String, SourceIdentity>,
        BTreeMap<String, SourceDeclaration>,
        BTreeSet<String>,
    ) {
        (
            self.source_identities,
            self.sources_table,
            self.changed_paths,
        )
    }

    fn load_and_verify(
        &self,
        key: &DocumentKey,
        doc: &IndexedDocument,
        budget: &mut WorkBudget,
    ) -> Result<CapturedSource, CoreError> {
        let max_bytes = limits::DOCUMENT_BYTES_HARD_MAX;
        // When an external filesystem root is attached for this bundle, NEVER fall back to stale
        // retained text if the file was deleted or modified on disk.
        if self.source.has_bundle(&key.bundle_key) {
            let read = self.source.read_bytes_bounded(
                &key.bundle_key,
                &key.relative_path,
                max_bytes,
                budget,
            )?;
            return Ok(verify_source_read(read, &doc.record.source_hash));
        }

        // Support custom/test providers that serve files without overriding `has_bundle`.
        if self
            .source
            .stat_file(&key.bundle_key, &key.relative_path)?
            .is_some()
        {
            let read = self.source.read_bytes_bounded(
                &key.bundle_key,
                &key.relative_path,
                max_bytes,
                budget,
            )?;
            return Ok(verify_source_read(read, &doc.record.source_hash));
        }

        // Fall back to generation-retained source text (MemoryStore, OSNP, loaded source shard).
        if let Some(retained) = self.snapshot.stored_source_text(key) {
            let observed = content_hash_bytes(retained.as_bytes());
            if observed == doc.record.source_hash {
                let line_starts = Arc::from(compute_line_starts(retained));
                return Ok(CapturedSource::Verified {
                    text: Arc::from(retained),
                    line_starts,
                    observed_len: u64::try_from(retained.len()).unwrap_or(u64::MAX),
                    observed_mtime: None,
                    from_external: false,
                });
            }
            return Ok(CapturedSource::Withheld {
                status: SourceVerification::Mismatch,
                observed_hash: Some(observed),
            });
        }

        Ok(CapturedSource::Withheld {
            status: SourceVerification::Unavailable,
            observed_hash: None,
        })
    }

    fn join_citations_in_span(
        &mut self,
        doc: &IndexedDocument,
        span: SourceSpan,
    ) -> (Vec<String>, bool) {
        let mut refs = Vec::new();
        let mut seen_local = BTreeSet::new();
        let mut complete = true;

        for occ in &doc.occurrences {
            if occ.kind != OccurrenceKind::Cites {
                continue;
            }
            if occ.span.byte_start < span.byte_start || occ.span.byte_end > span.byte_end {
                continue;
            }
            let Some(ref target_id) = occ.resolution.target_id else {
                complete = false;
                continue;
            };
            let Some(decl) = doc
                .sources
                .iter()
                .find(|s| s.id.as_str() == target_id.as_str())
            else {
                complete = false;
                continue;
            };
            let local_key = self.intern_source_declaration(decl);
            if seen_local.insert(local_key.clone()) {
                refs.push(local_key);
            }
        }
        assert_eq!(refs.len(), seen_local.len());
        (refs, complete)
    }

    fn intern_source_declaration(&mut self, decl: &SourceDeclaration) -> String {
        if let Some(existing) = self.source_key_by_id.get(decl.id.as_str()) {
            return existing.clone();
        }
        let key = format!("s{}", self.next_source_ordinal);
        self.next_source_ordinal = self.next_source_ordinal.saturating_add(1);
        self.source_key_by_id
            .insert(decl.id.as_str().to_owned(), key.clone());
        self.sources_table.insert(key.clone(), decl.clone());
        assert!(self.sources_table.contains_key(&key));
        key
    }
}

/// Merges newly detected mismatch paths into a `StalenessReport` without exceeding `STALENESS_CHANGED_PATHS_MAX`.
pub fn merge_changed_paths(report: &mut StalenessReport, extra: &BTreeSet<String>) {
    let mut existing: BTreeSet<String> = report.changed_paths.iter().cloned().collect();
    for path in extra {
        if existing.insert(path.clone()) {
            report.changed_count = report.changed_count.saturating_add(1);
            if report.changed_paths.len() < limits::STALENESS_CHANGED_PATHS_MAX {
                report.changed_paths.push(path.clone());
            } else {
                let omitted = report.omitted_changed_paths.unwrap_or(0).saturating_add(1);
                report.omitted_changed_paths = Some(omitted);
            }
        }
    }
    report.changed_paths.sort();
    assert!(report.changed_paths.len() <= limits::STALENESS_CHANGED_PATHS_MAX);
}

/// Formats the canonical `source_identities` map key `<bundle_key>:<relative_path>`.
#[must_use]
pub fn identity_map_key(key: &DocumentKey) -> String {
    format!("{}:{}", key.bundle_key, key.relative_path)
}

fn verify_source_read(read: SourceRead, expected_hash: &ContentHash) -> CapturedSource {
    match read {
        SourceRead::NotFound => CapturedSource::Withheld {
            status: SourceVerification::Unavailable,
            observed_hash: None,
        },
        SourceRead::Oversized { .. } | SourceRead::BudgetExceeded => CapturedSource::Withheld {
            status: SourceVerification::BudgetExceeded,
            observed_hash: None,
        },
        SourceRead::Bytes { bytes, stat } => {
            if bytes.contains(&0) {
                return CapturedSource::Withheld {
                    status: SourceVerification::Binary,
                    observed_hash: Some(content_hash_bytes(&bytes)),
                };
            }
            let observed = content_hash_bytes(&bytes);
            let Ok(text) = String::from_utf8(bytes) else {
                return CapturedSource::Withheld {
                    status: SourceVerification::InvalidEncoding,
                    observed_hash: Some(observed),
                };
            };
            if observed == *expected_hash {
                let line_starts = Arc::from(compute_line_starts(&text));
                CapturedSource::Verified {
                    text: Arc::from(text),
                    line_starts,
                    observed_len: stat.byte_len,
                    observed_mtime: stat.modified_at,
                    from_external: true,
                }
            } else {
                CapturedSource::Withheld {
                    status: SourceVerification::Mismatch,
                    observed_hash: Some(observed),
                }
            }
        }
    }
}

fn compute_line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, &b) in text.as_bytes().iter().enumerate() {
        if b == b'\n' && idx.saturating_add(1) < text.len() {
            starts.push(idx.saturating_add(1));
        }
    }
    starts
}

fn byte_offset_of_line(line_starts: &[usize], one_based_line: u32) -> usize {
    let idx = usize::try_from(one_based_line.saturating_sub(1)).unwrap_or(0);
    line_starts.get(idx).copied().unwrap_or(0)
}

fn byte_end_of_line(line_starts: &[usize], total_len: usize, one_based_line: u32) -> usize {
    let next_idx = usize::try_from(one_based_line).unwrap_or(usize::MAX);
    line_starts.get(next_idx).copied().unwrap_or(total_len)
}
