//! Unified indexing and direct mutation projector with proportional incremental repair.
//!
//! Routes filesystem `reindex`/`sync` and programmatic `upsert`/`remove`/`replace_bundle`/
//! `apply_batch` mutations through one deterministic pipeline so native and WASM builds
//! produce byte-identical entities, dependencies, regions, and counts.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use okf_search_types::{
    BundleKey, BundleRegistration, Concept, ContentHash, Coverage, Diagnostic, DocumentInput,
    DocumentKey, DocumentKind, DocumentRecord, EntityId, FieldRole, FootnoteDefinition,
    GenerationId, IndexGeneration, MutationOp, OccurrenceKind, ReferenceOccurrence, RelationEdge,
    RelationKind, RelativePath, ResourceKind, Section, ShardRole, SourceDeclaration, SourceRegion,
    SourceSpan, StoreCounts, SyncReport, TargetResolution, TargetState, Timestamp, Truncation,
    TruncationKind, VersionVector, limits,
};

use crate::body_index::analyze_regions;
use crate::dependencies::{DependencyRecord, ReverseDependencyIndex};
use crate::error::CoreError;
use crate::id_gen::{
    concept_id, content_hash_bytes, document_id, edge_id, footnote_definition_id,
    make_generation_id, occurrence_id, section_id, source_declaration_id,
};
use crate::ports::{
    Clock, DocumentFacts, DocumentParser, FactRetention, GenerationState, IndexStore,
    IndexedDocument, ParseInput, ParseLimits, ParsedDocument, SourceProvider, SourceRead,
    WorkBudget, WorkLimits, WriteBatch,
};
use crate::resolve::{
    AdmittedTarget, BundleTargetIndex, ResolveContext, classify_resource, resolve_reference,
};

/// Projector policy flags governing resolution, date strictness, and text retention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectorConfig {
    /// Retain raw UTF-8 text inside the committed generation (always true for WASM/memory).
    pub retain_source_text: bool,
    /// Allow bundle-root fallback for relative path-valued frontmatter fields.
    pub compat_root_fallback: bool,
    /// Accept date-only / naive UTC timestamps in `stale_after` with a diagnostic.
    pub lenient_dates: bool,
}

impl Default for ProjectorConfig {
    fn default() -> Self {
        Self {
            retain_source_text: true,
            compat_root_fallback: true,
            lenient_dates: false,
        }
    }
}

/// Shared projection engine driving `reindex`, `sync`, and direct mutations against any `IndexStore`.
pub struct Projector<'a> {
    parser: &'a dyn DocumentParser,
    clock: &'a dyn Clock,
    config: ProjectorConfig,
    seq_counter: u64,
}

impl<'a> Projector<'a> {
    /// Creates a new `Projector` wired with a parser, deterministic clock, and policy config.
    #[must_use]
    pub fn new(
        parser: &'a dyn DocumentParser,
        clock: &'a dyn Clock,
        config: ProjectorConfig,
    ) -> Self {
        assert!(parser.parser_version() >= 1);
        assert_ne!(clock.now_utc().as_str(), "");
        Self {
            parser,
            clock,
            config,
            seq_counter: 0,
        }
    }

    /// Runs a clean full rebuild of all registered bundles from `source`.
    pub fn reindex(
        &mut self,
        store: &mut dyn IndexStore,
        source: &dyn SourceProvider,
        bundles: &[BundleRegistration],
        work_limits: WorkLimits,
    ) -> Result<SyncReport, CoreError> {
        validate_bundle_registrations(bundles)?;
        let mut budget = WorkBudget::new(work_limits);
        let mut inputs: BTreeMap<DocumentKey, PendingFile> = BTreeMap::new();
        let mut excluded_paths: BTreeMap<BundleKey, BTreeSet<String>> = BTreeMap::new();
        let mut coverage = Coverage::default();
        let mut truncations = Vec::new();
        let mut walk_truncated = false;

        for reg in bundles {
            let enumerated = source.enumerate_bundle(&reg.bundle_key, &reg.policy, &mut budget)?;
            merge_coverage(&mut coverage, &enumerated.coverage);
            if enumerated.walk_truncated || !enumerated.truncations.is_empty() {
                walk_truncated = true;
                truncations.extend(enumerated.truncations);
            }
            excluded_paths.insert(reg.bundle_key.clone(), enumerated.excluded_paths);
            for file in enumerated.files {
                let key = DocumentKey::new(reg.bundle_key.clone(), file.relative_path);
                if file.stat.is_markdown {
                    let read = source.read_bytes_bounded(
                        &key.bundle_key,
                        &key.relative_path,
                        reg.policy.max_document_bytes,
                        &mut budget,
                    )?;
                    ingest_source_read(key, read, &mut inputs, &mut coverage);
                } else {
                    inputs.insert(
                        key,
                        PendingFile::Artifact {
                            stat_len: file.stat.byte_len,
                            modified_at: file.stat.modified_at,
                        },
                    );
                }
            }
        }
        coverage.refresh_complete(walk_truncated || budget.is_truncated());
        truncations.extend(budget.truncations());

        self.build_and_publish_clean(
            store,
            bundles,
            inputs,
            excluded_paths,
            coverage,
            truncations,
        )
    }

    /// Runs an incremental proportional sync over `bundles` using cached `DocumentFacts` and
    /// `DependencyLookup` so unchanged, unaffected documents are never reparsed or rebound.
    pub fn sync(
        &mut self,
        store: &mut dyn IndexStore,
        source: &dyn SourceProvider,
        bundles: &[BundleRegistration],
        work_limits: WorkLimits,
    ) -> Result<SyncReport, CoreError> {
        validate_bundle_registrations(bundles)?;
        let Some(prev_state) = load_previous_state(store)? else {
            return self.reindex(store, source, bundles, work_limits);
        };
        if !VersionVector::current().is_store_compatible(&prev_state.generation.versions) {
            return Err(CoreError::IncompatibleIndex {
                message: "persisted generation version vector is incompatible; run reindex"
                    .to_owned(),
            });
        }
        let mut budget = WorkBudget::new(work_limits);
        let mut enum_res = enumerate_all_bundles(source, bundles, &mut budget)?;

        // Never treat unread subtrees as deleted files when the walk itself was truncated or unreadable.
        // Skipped symlinks/oversized files are intentional policy skips and must NOT disable deletion detection.
        let mut removed_keys = BTreeSet::new();
        if !enum_res.walk_truncated
            && enum_res.coverage.unreadable_entries == 0
            && !budget.is_truncated()
        {
            for prev_key in prev_state.documents.keys() {
                if !enum_res.files.contains_key(prev_key) {
                    removed_keys.insert(prev_key.clone());
                }
            }
        }

        let changed_pending = collect_changed_pending(
            source,
            bundles,
            &prev_state,
            &enum_res.files,
            &mut removed_keys,
            &mut enum_res.coverage,
            &mut budget,
        )?;
        enum_res
            .coverage
            .refresh_complete(enum_res.walk_truncated || budget.is_truncated());
        enum_res.truncations.extend(budget.truncations());

        self.apply_incremental_delta(
            store,
            &prev_state,
            bundles,
            changed_pending,
            removed_keys,
            enum_res.excluded_paths,
            enum_res.coverage,
            enum_res.truncations,
        )
    }

    /// Applies one or more direct programmatic `MutationOp`s atomically in a single generation.
    pub fn apply_mutations(
        &mut self,
        store: &mut dyn IndexStore,
        initial_bundles: &[BundleRegistration],
        ops: &[MutationOp],
    ) -> Result<SyncReport, CoreError> {
        let prev_state = load_previous_state(store)?;
        if prev_state.as_ref().is_some_and(|s| {
            s.shard_state
                .as_ref()
                .is_some_and(|sh| sh.unloaded_roles.contains(&ShardRole::Meta))
        }) {
            return Err(CoreError::SourceUnavailable {
                message:
                    "cannot mutate a partially hydrated sharded index with unloaded meta shards"
                        .to_owned(),
            });
        }
        let mut bundles: BTreeMap<BundleKey, BundleRegistration> = BTreeMap::new();
        if let Some(ref prev) = prev_state {
            for b in &prev.generation.bundles {
                bundles.insert(b.bundle_key.clone(), b.clone());
            }
        }
        for b in initial_bundles {
            bundles
                .entry(b.bundle_key.clone())
                .or_insert_with(|| b.clone());
        }

        let mut changed_pending: BTreeMap<DocumentKey, PendingFile> = BTreeMap::new();
        let mut removed_keys: BTreeSet<DocumentKey> = BTreeSet::new();
        let mut excluded_paths = prev_state
            .as_ref()
            .map(|s| s.excluded_paths.clone())
            .unwrap_or_default();

        for op in ops {
            apply_single_mutation_op(
                op,
                &mut bundles,
                prev_state.as_ref(),
                &mut changed_pending,
                &mut removed_keys,
                &mut excluded_paths,
            )?;
        }

        let bundle_vec: Vec<BundleRegistration> = bundles.into_values().collect();
        validate_bundle_registrations(&bundle_vec)?;

        if let Some(prev) = prev_state {
            self.apply_incremental_delta(
                store,
                &prev,
                &bundle_vec,
                changed_pending,
                removed_keys,
                excluded_paths,
                Coverage::default(),
                Vec::new(),
            )
        } else {
            self.build_and_publish_clean(
                store,
                &bundle_vec,
                changed_pending,
                excluded_paths,
                Coverage::default(),
                Vec::new(),
            )
        }
    }

    #[allow(clippy::too_many_arguments)] // Internal clean-build coordinator bundling pre-collected inputs and coverage.
    fn build_and_publish_clean(
        &mut self,
        store: &mut dyn IndexStore,
        bundles: &[BundleRegistration],
        inputs: BTreeMap<DocumentKey, PendingFile>,
        excluded_paths: BTreeMap<BundleKey, BTreeSet<String>>,
        mut coverage: Coverage,
        mut truncations: Vec<Truncation>,
    ) -> Result<SyncReport, CoreError> {
        let (parsed_map, quarantined, _quarantined_keys) =
            self.parse_pending_map(inputs, &mut coverage);

        coverage.refresh_complete(!truncations.is_empty());
        let bundle_targets = build_target_indexes(&parsed_map, &BTreeMap::new(), &excluded_paths);
        let mut updated_bundles = bundles.to_vec();

        let mut documents = BTreeMap::new();
        let mut facts = BTreeMap::new();
        let mut changed_keys = BTreeSet::new();
        let mut region_truncated = false;

        for (key, entry) in parsed_map {
            let bundle_index = bundle_targets
                .get(&key.bundle_key)
                .cloned()
                .unwrap_or_default();
            let (indexed, doc_facts, hit_region_cap) =
                self.materialize_document(&key, entry, &bundle_index);
            if hit_region_cap {
                region_truncated = true;
            }
            if let Some(f) = doc_facts {
                facts.insert(key.clone(), Arc::new(f));
            }
            changed_keys.insert(key.clone());
            documents.insert(key, indexed);
        }
        update_bundle_okf_versions(&mut updated_bundles, &documents);
        if region_truncated {
            truncations.push(Truncation::new(
                TruncationKind::SourceRegions,
                u64::try_from(limits::SOURCE_REGIONS_PER_FILE_MAX).unwrap_or(u64::MAX),
                Some(1),
                "document exceeded maximum source regions per file",
            ));
        }

        let parsed_count = u64::try_from(documents.len()).unwrap_or(u64::MAX);
        let state = self.finalize_generation_state(
            updated_bundles,
            excluded_paths,
            documents,
            facts,
            coverage.clone(),
        );
        let counts = state.generation.counts.clone();
        let outcome = store.publish(WriteBatch {
            state,
            changed_keys,
            removed_keys: BTreeSet::new(),
        })?;

        assert_eq!(counts.documents, parsed_count);
        assert!(outcome.generation_id.as_str().starts_with("g-"));
        Ok(SyncReport {
            generation_id: outcome.generation_id,
            parsed_documents: parsed_count,
            rebound_documents: 0,
            retained_documents: 0,
            removed_documents: 0,
            quarantined_documents: quarantined,
            counts,
            coverage,
            elapsed_ms: 0,
            truncations,
        })
    }

    #[allow(clippy::too_many_arguments)] // Coordinates incremental delta parsing, reverse-dependency rebinding, and publication.
    fn apply_incremental_delta(
        &mut self,
        store: &mut dyn IndexStore,
        prev_state: &GenerationState,
        bundles: &[BundleRegistration],
        changed_pending: BTreeMap<DocumentKey, PendingFile>,
        removed_keys: BTreeSet<DocumentKey>,
        excluded_paths: BTreeMap<BundleKey, BTreeSet<String>>,
        mut coverage: Coverage,
        mut truncations: Vec<Truncation>,
    ) -> Result<SyncReport, CoreError> {
        let (newly_parsed, quarantined, quarantined_keys) =
            self.parse_pending_map(changed_pending, &mut coverage);
        let removed_keys = normalize_removed_keys(prev_state, removed_keys, quarantined_keys);
        let rebound_keys = select_rebound_keys(
            store,
            prev_state,
            &newly_parsed,
            &removed_keys,
            &excluded_paths,
        )?;
        let rebound_facts = if rebound_keys.is_empty() {
            BTreeMap::new()
        } else {
            store.extraction_facts(&rebound_keys)?
        };
        let retained_docs =
            collect_retained_docs(prev_state, &newly_parsed, &removed_keys, &rebound_keys);
        let clean_targets =
            build_clean_target_indexes(&newly_parsed, prev_state, &removed_keys, &excluded_paths);

        let mut updated_bundles = bundles.to_vec();
        let (mut new_documents, mut new_facts, retention) =
            seed_retained_maps(&retained_docs, prev_state);
        let mut changed_keys = BTreeSet::new();
        let mut region_truncated = false;

        let rebound_count = self.materialize_rebound_docs(
            &rebound_keys,
            &rebound_facts,
            prev_state,
            &clean_targets,
            &mut new_documents,
            &mut new_facts,
            &mut changed_keys,
            &mut region_truncated,
        )?;
        let parsed_count = self.materialize_parsed_docs(
            newly_parsed,
            &clean_targets,
            &mut new_documents,
            &mut new_facts,
            &mut changed_keys,
            &mut region_truncated,
        );
        update_bundle_okf_versions(&mut updated_bundles, &new_documents);

        if region_truncated {
            truncations.push(Truncation::new(
                TruncationKind::SourceRegions,
                u64::try_from(limits::SOURCE_REGIONS_PER_FILE_MAX).unwrap_or(u64::MAX),
                Some(1),
                "document exceeded maximum source regions per file",
            ));
        }
        coverage.refresh_complete(!truncations.is_empty());

        let retained_count = u64::try_from(retained_docs.len()).unwrap_or(u64::MAX);
        let removed_count = u64::try_from(removed_keys.len()).unwrap_or(u64::MAX);
        let state = self.finalize_generation_state(
            updated_bundles,
            excluded_paths,
            new_documents,
            new_facts,
            coverage.clone(),
        );
        let counts = state.generation.counts.clone();
        let outcome = store.publish_retaining(
            WriteBatch {
                state,
                changed_keys,
                removed_keys,
            },
            &retention,
        )?;

        assert_eq!(
            counts.documents,
            retained_count
                .saturating_add(rebound_count)
                .saturating_add(parsed_count)
        );
        tracing::debug!(
            generation_id = %outcome.generation_id,
            parsed = parsed_count,
            rebound = rebound_count,
            retained = retained_count,
            removed = removed_count,
            "published incremental OKF generation"
        );
        Ok(SyncReport {
            generation_id: outcome.generation_id,
            parsed_documents: parsed_count,
            rebound_documents: rebound_count,
            retained_documents: retained_count,
            removed_documents: removed_count,
            quarantined_documents: quarantined,
            counts,
            coverage,
            elapsed_ms: 0,
            truncations,
        })
    }

    fn parse_pending_map(
        &self,
        pending_map: BTreeMap<DocumentKey, PendingFile>,
        coverage: &mut Coverage,
    ) -> (
        BTreeMap<DocumentKey, ParsedEntry>,
        u64,
        BTreeSet<DocumentKey>,
    ) {
        let mut parsed_map = BTreeMap::new();
        let mut quarantined: u64 = 0;
        let mut quarantined_keys = BTreeSet::new();
        for (key, pending) in pending_map {
            match pending {
                PendingFile::Markdown {
                    text,
                    hash,
                    modified_at,
                } => {
                    if let Ok(parsed) = self.parse_one(&key, &text, &hash) {
                        parsed_map.insert(
                            key,
                            ParsedEntry::Markdown {
                                text,
                                hash,
                                modified_at,
                                parsed: Box::new(parsed),
                            },
                        );
                    } else {
                        quarantined = quarantined.saturating_add(1);
                        coverage.quarantined_files = coverage.quarantined_files.saturating_add(1);
                        quarantined_keys.insert(key);
                    }
                }
                PendingFile::Artifact {
                    stat_len,
                    modified_at,
                } => {
                    parsed_map.insert(
                        key,
                        ParsedEntry::Artifact {
                            byte_len: stat_len,
                            modified_at,
                        },
                    );
                }
            }
        }
        (parsed_map, quarantined, quarantined_keys)
    }

    #[allow(clippy::too_many_arguments)] // Re-materializes rebound dependent docs from cached DocumentFacts.
    fn materialize_rebound_docs(
        &self,
        rebound_keys: &BTreeSet<DocumentKey>,
        rebound_facts: &BTreeMap<DocumentKey, Arc<DocumentFacts>>,
        prev_state: &GenerationState,
        clean_targets: &BTreeMap<BundleKey, BundleTargetIndex>,
        new_documents: &mut BTreeMap<DocumentKey, IndexedDocument>,
        new_facts: &mut BTreeMap<DocumentKey, Arc<DocumentFacts>>,
        changed_keys: &mut BTreeSet<DocumentKey>,
        region_truncated: &mut bool,
    ) -> Result<u64, CoreError> {
        let mut rebound_count: u64 = 0;
        for key in rebound_keys {
            let bundle_index = clean_targets
                .get(&key.bundle_key)
                .cloned()
                .unwrap_or_default();
            let entry = if let Some(fact) = rebound_facts.get(key) {
                let stored_text = prev_state
                    .documents
                    .get(key)
                    .and_then(|d| d.source_text.clone())
                    .unwrap_or_default();
                ParsedEntry::Markdown {
                    text: stored_text,
                    hash: fact.source_hash.clone(),
                    modified_at: fact.modified_at.clone(),
                    parsed: Box::new(fact.parsed.clone()),
                }
            } else if let Some(prev_doc) = prev_state.documents.get(key) {
                if prev_doc.record.kind == DocumentKind::Artifact {
                    ParsedEntry::Artifact {
                        byte_len: prev_doc.record.byte_len,
                        modified_at: prev_doc.modified_at.clone(),
                    }
                } else if let Some(ref text) = prev_doc.source_text {
                    let parsed = self.parse_one(key, text, &prev_doc.record.source_hash)?;
                    ParsedEntry::Markdown {
                        text: text.clone(),
                        hash: prev_doc.record.source_hash.clone(),
                        modified_at: prev_doc.modified_at.clone(),
                        parsed: Box::new(parsed),
                    }
                } else {
                    return Err(CoreError::SourceUnavailable {
                        message: format!(
                            "cannot rebind '{}:{}' without cached extraction facts or retained source text",
                            key.bundle_key, key.relative_path
                        ),
                    });
                }
            } else {
                continue;
            };

            let (mut indexed, doc_facts, hit_cap) =
                self.materialize_document(key, entry, &bundle_index);
            if hit_cap {
                *region_truncated = true;
            }
            if let Some(prev_doc) = prev_state.documents.get(key)
                && indexed.source_text.as_deref().unwrap_or("").is_empty()
                && prev_doc.source_text.is_none()
            {
                indexed.regions.clone_from(&prev_doc.regions);
                indexed.region_terms.clone_from(&prev_doc.region_terms);
                indexed.source_text = None;
            }
            if let Some(f) = doc_facts {
                new_facts.insert(key.clone(), Arc::new(f));
            }
            new_documents.insert(key.clone(), indexed);
            changed_keys.insert(key.clone());
            rebound_count = rebound_count.saturating_add(1);
        }
        Ok(rebound_count)
    }

    #[allow(clippy::too_many_arguments)] // Materializes newly parsed documents into generation maps.
    fn materialize_parsed_docs(
        &self,
        newly_parsed: BTreeMap<DocumentKey, ParsedEntry>,
        clean_targets: &BTreeMap<BundleKey, BundleTargetIndex>,
        new_documents: &mut BTreeMap<DocumentKey, IndexedDocument>,
        new_facts: &mut BTreeMap<DocumentKey, Arc<DocumentFacts>>,
        changed_keys: &mut BTreeSet<DocumentKey>,
        region_truncated: &mut bool,
    ) -> u64 {
        let parsed_count = u64::try_from(newly_parsed.len()).unwrap_or(u64::MAX);
        for (key, entry) in newly_parsed {
            let bundle_index = clean_targets
                .get(&key.bundle_key)
                .cloned()
                .unwrap_or_default();
            let (indexed, doc_facts, hit_cap) =
                self.materialize_document(&key, entry, &bundle_index);
            if hit_cap {
                *region_truncated = true;
            }
            if let Some(f) = doc_facts {
                new_facts.insert(key.clone(), Arc::new(f));
            }
            new_documents.insert(key.clone(), indexed);
            changed_keys.insert(key);
        }
        parsed_count
    }

    fn parse_one(
        &self,
        key: &DocumentKey,
        text: &str,
        hash: &ContentHash,
    ) -> Result<ParsedDocument, CoreError> {
        let is_bundle_root = key.relative_path.as_str() == "index.md";
        let is_reserved = matches!(key.relative_path.file_name(), "index.md" | "log.md");
        let limits = ParseLimits {
            links_per_document_max: if is_reserved {
                limits::LINKS_PER_DOCUMENT_HARD_MAX
            } else {
                limits::LINKS_PER_DOCUMENT_DEFAULT_MAX
            },
            ..ParseLimits::default()
        };
        let input = ParseInput {
            bundle_key: &key.bundle_key,
            relative_path: &key.relative_path,
            text,
            source_hash: hash,
            is_bundle_root,
            lenient_dates: self.config.lenient_dates,
        };
        let parsed =
            self.parser
                .parse(&input, &limits)
                .map_err(|err| CoreError::InvalidRequest {
                    message: err.to_string(),
                })?;
        assert_eq!(
            parsed.byte_len,
            u64::try_from(text.len()).unwrap_or(u64::MAX)
        );
        Ok(parsed)
    }

    fn materialize_document(
        &self,
        key: &DocumentKey,
        entry: ParsedEntry,
        bundle_index: &BundleTargetIndex,
    ) -> (IndexedDocument, Option<DocumentFacts>, bool) {
        match entry {
            ParsedEntry::Artifact {
                byte_len,
                modified_at,
            } => {
                let hash = content_hash_bytes(key.relative_path.as_str().as_bytes());
                let doc_id =
                    document_id(&key.bundle_key, &key.relative_path, DocumentKind::Artifact);
                let record = DocumentRecord {
                    id: doc_id,
                    bundle_key: key.bundle_key.clone(),
                    relative_path: key.relative_path.clone(),
                    kind: DocumentKind::Artifact,
                    source_hash: hash,
                    byte_len,
                    line_count: 0,
                    concept_id: None,
                    frontmatter: None,
                    diagnostics: Vec::new(),
                };
                let indexed = IndexedDocument {
                    record,
                    concept: None,
                    sections: Vec::new(),
                    sources: Vec::new(),
                    footnotes: Vec::new(),
                    occurrences: Vec::new(),
                    edges: Vec::new(),
                    regions: Vec::new(),
                    region_terms: Vec::new(),
                    dependencies: DependencyRecord::for_document(key.clone()),
                    source_text: None,
                    modified_at,
                };
                (indexed, None, false)
            }
            ParsedEntry::Markdown {
                text,
                hash,
                modified_at,
                parsed,
            } => materialize_markdown_document(
                key,
                text,
                hash,
                modified_at,
                *parsed,
                bundle_index,
                self.config,
            ),
        }
    }

    fn finalize_generation_state(
        &mut self,
        bundles: Vec<BundleRegistration>,
        excluded_paths: BTreeMap<BundleKey, BTreeSet<String>>,
        documents: BTreeMap<DocumentKey, IndexedDocument>,
        facts: BTreeMap<DocumentKey, Arc<DocumentFacts>>,
        coverage: Coverage,
    ) -> GenerationState {
        self.seq_counter = self.seq_counter.saturating_add(1);
        let now = self.clock.now_utc();
        let epoch_u64 = u64::try_from(now.unix_secs().max(0)).unwrap_or(0);
        let gen_id: GenerationId = make_generation_id(epoch_u64, 1, self.seq_counter);
        let counts = compute_store_counts(&bundles, &documents);
        let mut versions = VersionVector::current();
        versions.parser_extraction = self.parser.parser_version();

        assert_eq!(counts.bundles, u64::try_from(bundles.len()).unwrap_or(0));
        assert_eq!(
            counts.documents,
            u64::try_from(documents.len()).unwrap_or(0)
        );
        GenerationState {
            generation: IndexGeneration {
                generation_id: gen_id,
                created_at: now,
                versions,
                bundles,
                counts,
                coverage,
            },
            excluded_paths,
            documents,
            facts,
            shard_state: None,
        }
    }
}

trait ContainsKeyHelper {
    fn contains_key_or_contains(&self, k: &DocumentKey) -> bool;
}

impl ContainsKeyHelper for BTreeSet<DocumentKey> {
    fn contains_key_or_contains(&self, k: &DocumentKey) -> bool {
        self.contains(k)
    }
}

enum PendingFile {
    Markdown {
        text: String,
        hash: ContentHash,
        modified_at: Option<Timestamp>,
    },
    Artifact {
        stat_len: u64,
        modified_at: Option<Timestamp>,
    },
}

enum ParsedEntry {
    Markdown {
        text: String,
        hash: ContentHash,
        modified_at: Option<Timestamp>,
        parsed: Box<ParsedDocument>,
    },
    Artifact {
        byte_len: u64,
        modified_at: Option<Timestamp>,
    },
}

type EnumeratedMap = BTreeMap<DocumentKey, (bool, u64, Option<Timestamp>)>;

struct EnumeratedAll {
    files: EnumeratedMap,
    excluded_paths: BTreeMap<BundleKey, BTreeSet<String>>,
    coverage: Coverage,
    truncations: Vec<Truncation>,
    walk_truncated: bool,
}

fn enumerate_all_bundles(
    source: &dyn SourceProvider,
    bundles: &[BundleRegistration],
    budget: &mut WorkBudget,
) -> Result<EnumeratedAll, CoreError> {
    let mut files: EnumeratedMap = BTreeMap::new();
    let mut excluded_paths: BTreeMap<BundleKey, BTreeSet<String>> = BTreeMap::new();
    let mut coverage = Coverage::default();
    let mut truncations = Vec::new();
    let mut walk_truncated = false;
    for reg in bundles {
        let enumerated = source.enumerate_bundle(&reg.bundle_key, &reg.policy, budget)?;
        merge_coverage(&mut coverage, &enumerated.coverage);
        if enumerated.walk_truncated || !enumerated.truncations.is_empty() {
            walk_truncated = true;
            truncations.extend(enumerated.truncations);
        }
        excluded_paths.insert(reg.bundle_key.clone(), enumerated.excluded_paths);
        for file in enumerated.files {
            let key = DocumentKey::new(reg.bundle_key.clone(), file.relative_path);
            files.insert(
                key,
                (
                    file.stat.is_markdown,
                    file.stat.byte_len,
                    file.stat.modified_at,
                ),
            );
        }
    }
    coverage.refresh_complete(walk_truncated || budget.is_truncated());
    truncations.extend(budget.truncations());
    Ok(EnumeratedAll {
        files,
        excluded_paths,
        coverage,
        truncations,
        walk_truncated,
    })
}

#[allow(clippy::too_many_arguments)] // Collects newly modified or added pending files during sync.
fn collect_changed_pending(
    source: &dyn SourceProvider,
    bundles: &[BundleRegistration],
    prev_state: &GenerationState,
    enumerated_all: &EnumeratedMap,
    removed_keys: &mut BTreeSet<DocumentKey>,
    coverage: &mut Coverage,
    budget: &mut WorkBudget,
) -> Result<BTreeMap<DocumentKey, PendingFile>, CoreError> {
    let policy_map: BTreeMap<&BundleKey, &BundleRegistration> =
        bundles.iter().map(|b| (&b.bundle_key, b)).collect();
    let mut changed_pending: BTreeMap<DocumentKey, PendingFile> = BTreeMap::new();
    for (key, (is_md, byte_len, mtime)) in enumerated_all {
        let Some(reg) = policy_map.get(&key.bundle_key) else {
            continue;
        };
        if !*is_md {
            let unchanged = prev_state.documents.get(key).is_some_and(|d| {
                d.record.kind == DocumentKind::Artifact
                    && d.record.byte_len == *byte_len
                    && d.modified_at == *mtime
            });
            if !unchanged {
                changed_pending.insert(
                    key.clone(),
                    PendingFile::Artifact {
                        stat_len: *byte_len,
                        modified_at: mtime.clone(),
                    },
                );
            }
            continue;
        }
        let read = source.read_bytes_bounded(
            &key.bundle_key,
            &key.relative_path,
            reg.policy.max_document_bytes,
            budget,
        )?;
        // Never treat a budget-exceeded file as deleted from the index.
        if matches!(read, SourceRead::BudgetExceeded) {
            continue;
        }
        let mut single = BTreeMap::new();
        ingest_source_read(key.clone(), read, &mut single, coverage);
        if let Some(pending) = single.remove(key) {
            let unchanged = match (&pending, prev_state.documents.get(key)) {
                (PendingFile::Markdown { hash, .. }, Some(prev)) => {
                    prev.record.source_hash == *hash && prev.record.kind != DocumentKind::Artifact
                }
                _ => false,
            };
            if !unchanged {
                changed_pending.insert(key.clone(), pending);
            }
        } else if prev_state.documents.contains_key(key) {
            removed_keys.insert(key.clone());
        }
    }
    Ok(changed_pending)
}

fn normalize_removed_keys(
    prev_state: &GenerationState,
    removed_keys: BTreeSet<DocumentKey>,
    quarantined_keys: BTreeSet<DocumentKey>,
) -> BTreeSet<DocumentKey> {
    let mut out: BTreeSet<DocumentKey> = removed_keys
        .into_iter()
        .filter(|k| prev_state.documents.contains_key(k))
        .collect();
    for qkey in quarantined_keys {
        if prev_state.documents.contains_key(&qkey) {
            out.insert(qkey);
        }
    }
    out
}

fn select_rebound_keys(
    store: &dyn IndexStore,
    prev_state: &GenerationState,
    newly_parsed: &BTreeMap<DocumentKey, ParsedEntry>,
    removed_keys: &BTreeSet<DocumentKey>,
    excluded_paths: &BTreeMap<BundleKey, BTreeSet<String>>,
) -> Result<BTreeSet<DocumentKey>, CoreError> {
    let affected = compute_affected_dependents(
        store,
        prev_state,
        newly_parsed,
        removed_keys,
        excluded_paths,
    )?;
    Ok(affected
        .into_iter()
        .filter(|k| {
            prev_state.documents.contains_key(k)
                && !newly_parsed.contains_key(k)
                && !removed_keys.contains_key_or_contains(k)
        })
        .collect())
}

fn collect_retained_docs(
    prev_state: &GenerationState,
    newly_parsed: &BTreeMap<DocumentKey, ParsedEntry>,
    removed_keys: &BTreeSet<DocumentKey>,
    rebound_keys: &BTreeSet<DocumentKey>,
) -> BTreeMap<DocumentKey, IndexedDocument> {
    let mut retained = BTreeMap::new();
    for (key, doc) in &prev_state.documents {
        if !newly_parsed.contains_key(key)
            && !removed_keys.contains(key)
            && !rebound_keys.contains(key)
        {
            retained.insert(key.clone(), doc.clone());
        }
    }
    retained
}

fn build_clean_target_indexes(
    newly_parsed: &BTreeMap<DocumentKey, ParsedEntry>,
    prev_state: &GenerationState,
    removed_keys: &BTreeSet<DocumentKey>,
    excluded_paths: &BTreeMap<BundleKey, BTreeSet<String>>,
) -> BTreeMap<BundleKey, BundleTargetIndex> {
    let mut clean_targets =
        build_target_indexes(newly_parsed, &prev_state.documents, excluded_paths);
    for rem in removed_keys {
        if let Some(bt) = clean_targets.get_mut(&rem.bundle_key) {
            bt.targets.remove(rem.relative_path.as_str());
        }
    }
    rebuild_directory_sets(&mut clean_targets);
    clean_targets
}

fn seed_retained_maps(
    retained_docs: &BTreeMap<DocumentKey, IndexedDocument>,
    prev_state: &GenerationState,
) -> (
    BTreeMap<DocumentKey, IndexedDocument>,
    BTreeMap<DocumentKey, Arc<DocumentFacts>>,
    FactRetention,
) {
    let new_documents = retained_docs.clone();
    let mut new_facts = BTreeMap::new();
    let mut retention = FactRetention::default();
    for key in retained_docs.keys() {
        retention.retained_keys.insert(key.clone());
        if let Some(f) = prev_state.facts.get(key) {
            new_facts.insert(key.clone(), Arc::clone(f));
        }
    }
    (new_documents, new_facts, retention)
}

fn validate_bundle_registrations(bundles: &[BundleRegistration]) -> Result<(), CoreError> {
    let mut seen = BTreeSet::new();
    for b in bundles {
        if !seen.insert(&b.bundle_key) {
            return Err(CoreError::invalid_config(format!(
                "duplicate bundle key '{}'",
                b.bundle_key
            )));
        }
        if b.policy.max_document_bytes == 0
            || b.policy.max_document_bytes > limits::DOCUMENT_BYTES_HARD_MAX
        {
            return Err(CoreError::invalid_config(format!(
                "bundle '{}' max_document_bytes {} outside 1..={}",
                b.bundle_key,
                b.policy.max_document_bytes,
                limits::DOCUMENT_BYTES_HARD_MAX
            )));
        }
    }
    assert_eq!(seen.len(), bundles.len());
    Ok(())
}

fn load_previous_state(store: &dyn IndexStore) -> Result<Option<GenerationState>, CoreError> {
    if store.generation()?.is_none() {
        return Ok(None);
    }
    let snap = store.snapshot()?;
    Ok(Some(snap.state().clone()))
}

fn merge_coverage(dst: &mut Coverage, src: &Coverage) {
    dst.skipped_oversized_files = dst
        .skipped_oversized_files
        .saturating_add(src.skipped_oversized_files);
    dst.skipped_binary_files = dst
        .skipped_binary_files
        .saturating_add(src.skipped_binary_files);
    dst.skipped_invalid_utf8_files = dst
        .skipped_invalid_utf8_files
        .saturating_add(src.skipped_invalid_utf8_files);
    dst.skipped_symlink_entries = dst
        .skipped_symlink_entries
        .saturating_add(src.skipped_symlink_entries);
    dst.quarantined_files = dst.quarantined_files.saturating_add(src.quarantined_files);
    dst.unreadable_entries = dst
        .unreadable_entries
        .saturating_add(src.unreadable_entries);
    if !src.complete {
        dst.complete = false;
    }
}

fn ingest_source_read(
    key: DocumentKey,
    read: SourceRead,
    out: &mut BTreeMap<DocumentKey, PendingFile>,
    coverage: &mut Coverage,
) {
    match read {
        SourceRead::Oversized { .. } => {
            coverage.skipped_oversized_files = coverage.skipped_oversized_files.saturating_add(1);
        }
        SourceRead::NotFound | SourceRead::BudgetExceeded => {}
        SourceRead::Bytes { bytes, stat } => {
            if bytes.contains(&0) {
                coverage.skipped_binary_files = coverage.skipped_binary_files.saturating_add(1);
                return;
            }
            let Ok(text) = String::from_utf8(bytes) else {
                coverage.skipped_invalid_utf8_files =
                    coverage.skipped_invalid_utf8_files.saturating_add(1);
                return;
            };
            let hash = content_hash_bytes(text.as_bytes());
            out.insert(
                key,
                PendingFile::Markdown {
                    text,
                    hash,
                    modified_at: stat.modified_at,
                },
            );
        }
    }
}

fn apply_single_mutation_op(
    op: &MutationOp,
    bundles: &mut BTreeMap<BundleKey, BundleRegistration>,
    prev_state: Option<&GenerationState>,
    changed_pending: &mut BTreeMap<DocumentKey, PendingFile>,
    removed_keys: &mut BTreeSet<DocumentKey>,
    excluded_paths: &mut BTreeMap<BundleKey, BTreeSet<String>>,
) -> Result<(), CoreError> {
    match op {
        MutationOp::RegisterBundle { bundle } => {
            if bundles.contains_key(&bundle.bundle_key) {
                return Err(CoreError::invalid_config(format!(
                    "bundle '{}' already registered",
                    bundle.bundle_key
                )));
            }
            bundles.insert(bundle.bundle_key.clone(), bundle.clone());
        }
        MutationOp::UnregisterBundle { bundle_key } => {
            if bundles.remove(bundle_key).is_none() {
                return Err(CoreError::NotFound {
                    message: format!("bundle '{bundle_key}' is not registered"),
                });
            }
            excluded_paths.remove(bundle_key);
            changed_pending.retain(|k, _| &k.bundle_key != bundle_key);
            if let Some(prev) = prev_state {
                for key in prev.documents.keys() {
                    if &key.bundle_key == bundle_key {
                        removed_keys.insert(key.clone());
                    }
                }
            }
        }
        MutationOp::UpsertDocument {
            bundle_key,
            relative_path,
            content,
        } => {
            let reg = bundles.get(bundle_key).ok_or_else(|| CoreError::NotFound {
                message: format!("bundle '{bundle_key}' is not registered"),
            })?;
            validate_direct_document_content(content, reg.policy.max_document_bytes)?;
            let key = DocumentKey::new(bundle_key.clone(), relative_path.clone());
            removed_keys.remove(&key);
            let hash = content_hash_bytes(content.as_bytes());
            changed_pending.insert(
                key,
                PendingFile::Markdown {
                    text: content.clone(),
                    hash,
                    modified_at: None,
                },
            );
        }
        MutationOp::RemoveDocument {
            bundle_key,
            relative_path,
        }
        | MutationOp::RemoveArtifact {
            bundle_key,
            relative_path,
        } => {
            if !bundles.contains_key(bundle_key) {
                return Err(CoreError::NotFound {
                    message: format!("bundle '{bundle_key}' is not registered"),
                });
            }
            let key = DocumentKey::new(bundle_key.clone(), relative_path.clone());
            changed_pending.remove(&key);
            removed_keys.insert(key);
        }
        MutationOp::UpsertArtifact {
            bundle_key,
            relative_path,
        } => {
            if !bundles.contains_key(bundle_key) {
                return Err(CoreError::NotFound {
                    message: format!("bundle '{bundle_key}' is not registered"),
                });
            }
            let key = DocumentKey::new(bundle_key.clone(), relative_path.clone());
            removed_keys.remove(&key);
            changed_pending.insert(
                key,
                PendingFile::Artifact {
                    stat_len: 0,
                    modified_at: None,
                },
            );
        }
        MutationOp::ReplaceBundle {
            bundle_key,
            documents,
        } => {
            replace_bundle_docs(
                bundle_key,
                documents,
                bundles,
                prev_state,
                changed_pending,
                removed_keys,
            )?;
        }
    }
    Ok(())
}

fn replace_bundle_docs(
    bundle_key: &BundleKey,
    documents: &[DocumentInput],
    bundles: &BTreeMap<BundleKey, BundleRegistration>,
    prev_state: Option<&GenerationState>,
    changed_pending: &mut BTreeMap<DocumentKey, PendingFile>,
    removed_keys: &mut BTreeSet<DocumentKey>,
) -> Result<(), CoreError> {
    let reg = bundles.get(bundle_key).ok_or_else(|| CoreError::NotFound {
        message: format!("bundle '{bundle_key}' is not registered"),
    })?;
    let mut new_paths = BTreeSet::new();
    for doc in documents {
        validate_direct_document_content(&doc.content, reg.policy.max_document_bytes)?;
        let key = DocumentKey::new(bundle_key.clone(), doc.relative_path.clone());
        new_paths.insert(key.clone());
        removed_keys.remove(&key);
        let hash = content_hash_bytes(doc.content.as_bytes());
        let unchanged = prev_state
            .and_then(|s| s.documents.get(&key))
            .is_some_and(|prev| {
                prev.record.source_hash == hash && prev.record.kind != DocumentKind::Artifact
            });
        if unchanged {
            changed_pending.remove(&key);
        } else {
            changed_pending.insert(
                key,
                PendingFile::Markdown {
                    text: doc.content.clone(),
                    hash,
                    modified_at: None,
                },
            );
        }
    }
    if let Some(prev) = prev_state {
        for key in prev.documents.keys() {
            if &key.bundle_key == bundle_key && !new_paths.contains(key) {
                changed_pending.remove(key);
                removed_keys.insert(key.clone());
            }
        }
    }
    Ok(())
}

fn validate_direct_document_content(content: &str, max_bytes: u64) -> Result<(), CoreError> {
    let len = u64::try_from(content.len()).unwrap_or(u64::MAX);
    if len > max_bytes {
        return Err(CoreError::invalid_request(format!(
            "document byte length {len} exceeds policy limit {max_bytes}"
        )));
    }
    if content.as_bytes().contains(&0) {
        return Err(CoreError::invalid_request(
            "document contains NUL bytes and cannot be indexed as UTF-8 text",
        ));
    }
    assert!(len <= max_bytes);
    Ok(())
}

fn compute_affected_dependents(
    store: &dyn IndexStore,
    prev_state: &GenerationState,
    newly_parsed: &BTreeMap<DocumentKey, ParsedEntry>,
    removed_keys: &BTreeSet<DocumentKey>,
    new_excluded_paths: &BTreeMap<BundleKey, BTreeSet<String>>,
) -> Result<BTreeSet<DocumentKey>, CoreError> {
    let fallback_rev;
    let dep_lookup: &dyn crate::ports::DependencyLookup =
        if let Some(lookup) = store.dependency_index()? {
            lookup
        } else {
            let deps_map: BTreeMap<DocumentKey, DependencyRecord> = prev_state
                .documents
                .iter()
                .map(|(k, d)| (k.clone(), d.dependencies.clone()))
                .collect();
            fallback_rev = ReverseDependencyIndex::build(&deps_map);
            &fallback_rev
        };

    let mut affected = BTreeSet::new();
    for rem in removed_keys {
        affected
            .extend(dep_lookup.dependents_on_existence_change(&rem.bundle_key, &rem.relative_path));
    }
    // Any path entering or leaving `excluded_paths` changes resolution between Excluded and Missing/Resolved.
    let all_bundles: BTreeSet<&BundleKey> = prev_state
        .excluded_paths
        .keys()
        .chain(new_excluded_paths.keys())
        .collect();
    for bk in all_bundles {
        let prev_ex = prev_state.excluded_paths.get(bk);
        let next_ex = new_excluded_paths.get(bk);
        if prev_ex != next_ex {
            let empty = BTreeSet::new();
            let p_set = prev_ex.unwrap_or(&empty);
            let n_set = next_ex.unwrap_or(&empty);
            for path_str in p_set.symmetric_difference(n_set) {
                if let Ok(rp) = RelativePath::parse(path_str) {
                    affected.extend(dep_lookup.dependents_on_existence_change(bk, &rp));
                }
            }
        }
    }
    for (key, entry) in newly_parsed {
        let prev = prev_state.documents.get(key);
        let new_kind = match entry {
            ParsedEntry::Artifact { .. } => DocumentKind::Artifact,
            ParsedEntry::Markdown { parsed, .. } => parsed.kind,
        };
        let new_title = match entry {
            ParsedEntry::Markdown { parsed, .. } if parsed.kind == DocumentKind::Concept => {
                parsed.title.as_str()
            }
            ParsedEntry::Artifact { .. } | ParsedEntry::Markdown { .. } => {
                key.relative_path.as_str()
            }
        };
        match prev {
            None => {
                affected.extend(
                    dep_lookup.dependents_on_existence_change(&key.bundle_key, &key.relative_path),
                );
            }
            Some(prev_doc) if prev_doc.record.kind != new_kind => {
                affected.extend(
                    dep_lookup.dependents_on_existence_change(&key.bundle_key, &key.relative_path),
                );
            }
            Some(prev_doc) => {
                let prev_title = prev_doc
                    .concept
                    .as_ref()
                    .map_or(prev_doc.record.relative_path.as_str(), |c| c.title.as_str());
                if prev_title != new_title {
                    affected.extend(
                        dep_lookup.dependents_on_title_change(&key.bundle_key, &key.relative_path),
                    );
                }
            }
        }
    }
    Ok(affected)
}

fn build_target_indexes(
    newly_parsed: &BTreeMap<DocumentKey, ParsedEntry>,
    prev_docs: &BTreeMap<DocumentKey, IndexedDocument>,
    excluded_paths: &BTreeMap<BundleKey, BTreeSet<String>>,
) -> BTreeMap<BundleKey, BundleTargetIndex> {
    let mut map: BTreeMap<BundleKey, BundleTargetIndex> = BTreeMap::new();
    for (bk, ex) in excluded_paths {
        map.entry(bk.clone())
            .or_default()
            .excluded_paths
            .clone_from(ex);
    }
    for (key, doc) in prev_docs {
        if newly_parsed.contains_key(key) {
            continue;
        }
        let target = target_from_indexed(doc);
        map.entry(key.bundle_key.clone())
            .or_default()
            .insert_admitted(&key.relative_path, target);
    }
    for (key, entry) in newly_parsed {
        let target = target_from_parsed(key, entry);
        map.entry(key.bundle_key.clone())
            .or_default()
            .insert_admitted(&key.relative_path, target);
    }
    map
}

fn rebuild_directory_sets(map: &mut BTreeMap<BundleKey, BundleTargetIndex>) {
    for idx in map.values_mut() {
        idx.directories.clear();
        for path in idx.targets.keys() {
            let mut dir = match path.rsplit_once('/') {
                Some((head, _)) => head,
                None => "",
            };
            while !dir.is_empty() {
                idx.directories.insert(dir.to_owned());
                dir = match dir.rsplit_once('/') {
                    Some((parent, _)) => parent,
                    None => "",
                };
            }
        }
    }
}

fn target_from_indexed(doc: &IndexedDocument) -> AdmittedTarget {
    if let Some(ref c) = doc.concept {
        AdmittedTarget {
            entity_id: c.id.to_entity_id(),
            document_id: doc.record.id.clone(),
            kind: doc.record.kind,
            display: c.title.clone(),
        }
    } else {
        AdmittedTarget {
            entity_id: doc.record.id.to_entity_id(),
            document_id: doc.record.id.clone(),
            kind: doc.record.kind,
            display: doc.record.relative_path.as_str().to_owned(),
        }
    }
}

fn target_from_parsed(key: &DocumentKey, entry: &ParsedEntry) -> AdmittedTarget {
    match entry {
        ParsedEntry::Artifact { .. } => {
            let doc_id = document_id(&key.bundle_key, &key.relative_path, DocumentKind::Artifact);
            AdmittedTarget {
                entity_id: doc_id.to_entity_id(),
                document_id: doc_id,
                kind: DocumentKind::Artifact,
                display: key.relative_path.as_str().to_owned(),
            }
        }
        ParsedEntry::Markdown { parsed, .. } => {
            let doc_id = document_id(&key.bundle_key, &key.relative_path, parsed.kind);
            if parsed.kind == DocumentKind::Concept {
                let cid = concept_id(&key.bundle_key, key.relative_path.concept_key());
                AdmittedTarget {
                    entity_id: cid.to_entity_id(),
                    document_id: doc_id,
                    kind: parsed.kind,
                    display: parsed.title.clone(),
                }
            } else {
                AdmittedTarget {
                    entity_id: doc_id.to_entity_id(),
                    document_id: doc_id,
                    kind: parsed.kind,
                    display: key.relative_path.as_str().to_owned(),
                }
            }
        }
    }
}

fn update_bundle_okf_versions(
    bundles: &mut [BundleRegistration],
    documents: &BTreeMap<DocumentKey, IndexedDocument>,
) {
    let Ok(root_index) = RelativePath::parse("index.md") else {
        unreachable!("index.md is always a valid RelativePath");
    };
    for reg in bundles {
        let key = DocumentKey::new(reg.bundle_key.clone(), root_index.clone());
        reg.okf_version = documents.get(&key).and_then(|doc| {
            doc.record
                .frontmatter
                .as_ref()
                .and_then(|fm| fm.raw_fields.get("okf_version"))
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned)
        });
    }
}

#[allow(clippy::too_many_arguments)] // Materializes all entities, edges, regions, and facts for one parsed Markdown doc.
fn materialize_markdown_document(
    key: &DocumentKey,
    text: String,
    hash: ContentHash,
    modified_at: Option<Timestamp>,
    parsed: ParsedDocument,
    bundle_index: &BundleTargetIndex,
    config: ProjectorConfig,
) -> (IndexedDocument, Option<DocumentFacts>, bool) {
    let doc_id = document_id(&key.bundle_key, &key.relative_path, parsed.kind);
    let mut diagnostics = parsed.diagnostics.clone();
    let concept = build_concept_record(
        key,
        &doc_id,
        &parsed,
        modified_at.as_ref(),
        config.lenient_dates,
    );
    let root_owner = concept
        .as_ref()
        .map_or_else(|| doc_id.to_entity_id(), Concept::id_as_entity);

    let sections = build_sections(key, &doc_id, &root_owner, &parsed.headings);
    let mut deps = DependencyRecord::for_document(key.clone());
    let (sources, footnotes, occurrences) = resolve_document_references(
        key,
        &doc_id,
        &root_owner,
        &hash,
        &parsed,
        &sections,
        bundle_index,
        config,
        &mut deps,
        &mut diagnostics,
    );

    let edges = build_edges(
        &doc_id,
        concept.as_ref(),
        &sections,
        &occurrences,
        &sources,
        bundle_index,
    );
    let (regions, hit_region_cap) =
        build_source_regions(&doc_id, &root_owner, &hash, &text, &parsed, &sections);
    let region_terms = analyze_regions(&regions, &text);
    stamp_and_cap_diagnostics(&mut diagnostics, key, &doc_id);

    let record = DocumentRecord {
        id: doc_id,
        bundle_key: key.bundle_key.clone(),
        relative_path: key.relative_path.clone(),
        kind: parsed.kind,
        source_hash: hash.clone(),
        byte_len: parsed.byte_len,
        line_count: parsed.line_count,
        concept_id: concept.as_ref().map(|c| c.id.clone()),
        frontmatter: parsed.frontmatter.clone(),
        diagnostics,
    };
    let facts = DocumentFacts {
        key: key.clone(),
        source_hash: hash,
        modified_at: modified_at.clone(),
        parsed,
    };
    let indexed = IndexedDocument {
        record,
        concept,
        sections,
        sources,
        footnotes,
        occurrences,
        edges,
        regions,
        region_terms,
        dependencies: deps,
        source_text: config.retain_source_text.then_some(text),
        modified_at,
    };
    (indexed, Some(facts), hit_region_cap)
}

#[allow(clippy::too_many_arguments)] // Resolves sources, footnotes, field_refs, links, and citations for one document.
fn resolve_document_references(
    key: &DocumentKey,
    doc_id: &okf_search_types::DocumentId,
    root_owner: &EntityId,
    hash: &ContentHash,
    parsed: &ParsedDocument,
    sections: &[Section],
    bundle_index: &BundleTargetIndex,
    config: ProjectorConfig,
    deps: &mut DependencyRecord,
    diagnostics: &mut Vec<Diagnostic>,
) -> (
    Vec<SourceDeclaration>,
    Vec<FootnoteDefinition>,
    Vec<ReferenceOccurrence>,
) {
    let (sources, unique_source_by_label, mut occurrences) = build_sources(
        key,
        doc_id,
        root_owner,
        hash,
        parsed,
        bundle_index,
        config,
        deps,
        diagnostics,
    );
    let (mut footnotes, fn_id_by_label) =
        build_footnotes(key, doc_id, parsed, &unique_source_by_label);
    append_field_ref_occurrences(
        key,
        doc_id,
        root_owner,
        hash,
        parsed,
        bundle_index,
        config,
        deps,
        diagnostics,
        &mut occurrences,
    );
    append_link_occurrences(
        key,
        doc_id,
        root_owner,
        hash,
        parsed,
        sections,
        &mut footnotes,
        &fn_id_by_label,
        bundle_index,
        config,
        deps,
        diagnostics,
        &mut occurrences,
    );
    append_citation_occurrences(
        key,
        doc_id,
        root_owner,
        hash,
        parsed,
        sections,
        &unique_source_by_label,
        &sources,
        &mut occurrences,
    );
    (sources, footnotes, occurrences)
}

fn stamp_and_cap_diagnostics(
    diagnostics: &mut Vec<Diagnostic>,
    key: &DocumentKey,
    doc_id: &okf_search_types::DocumentId,
) {
    diagnostics.truncate(limits::DIAGNOSTICS_PER_DOCUMENT_MAX);
    for diag in diagnostics.iter_mut() {
        diag.bundle_key = Some(key.bundle_key.clone());
        diag.document_id = Some(doc_id.clone());
        diag.relative_path = Some(key.relative_path.clone());
    }
}

fn build_concept_record(
    key: &DocumentKey,
    doc_id: &okf_search_types::DocumentId,
    parsed: &ParsedDocument,
    modified_at: Option<&Timestamp>,
    lenient_dates: bool,
) -> Option<Concept> {
    if parsed.kind != DocumentKind::Concept {
        return None;
    }
    let doc_span = SourceSpan::new(0, parsed.byte_len, 1, parsed.line_count.max(1))
        .unwrap_or_else(|_| unreachable!("byte_len >= 0 and line_count.max(1) >= 1"));
    let mut trust = parsed.trust.clone();
    if let Some(mtime) = modified_at
        && edited_after_verified(&trust, mtime, lenient_dates)
    {
        trust.edited_after_verification = true;
    }
    let ckey = key.relative_path.concept_key().to_owned();
    let cid = concept_id(&key.bundle_key, &ckey);
    Some(Concept {
        id: cid,
        bundle_key: key.bundle_key.clone(),
        document_id: doc_id.clone(),
        relative_path: key.relative_path.clone(),
        concept_key: ckey,
        title: parsed.title.clone(),
        concept_type: parsed.concept_type.clone(),
        description: parsed.description.clone(),
        resource: parsed.resource.clone(),
        tags: parsed.tags.clone(),
        trust,
        lifecycle: parsed.lifecycle.clone(),
        computation: parsed.computation.clone(),
        span: doc_span,
    })
}

trait ConceptExt {
    fn id_as_entity(&self) -> EntityId;
}

impl ConceptExt for Concept {
    fn id_as_entity(&self) -> EntityId {
        self.id.to_entity_id()
    }
}

fn edited_after_verified(
    trust: &okf_search_types::TrustSummary,
    mtime: &Timestamp,
    lenient_dates: bool,
) -> bool {
    let mut newest: Option<Timestamp> = None;
    for entry in &trust.verified_entries {
        if !entry.valid {
            continue;
        }
        if let Some(ref at_str) = entry.at {
            let parsed_ts = Timestamp::parse(at_str).ok().or_else(|| {
                lenient_dates
                    .then(|| Timestamp::parse_lenient(at_str).ok().map(|(ts, _)| ts))
                    .flatten()
            });
            if let Some(ts) = parsed_ts {
                newest = match newest {
                    Some(prev) if prev >= ts => Some(prev),
                    _ => Some(ts),
                };
            }
        }
    }
    newest.is_some_and(|latest| mtime > &latest)
}

fn build_sections(
    key: &DocumentKey,
    doc_id: &okf_search_types::DocumentId,
    root_owner: &EntityId,
    headings: &[crate::ports::ParsedHeading],
) -> Vec<Section> {
    let mut sections = Vec::with_capacity(headings.len());
    let mut stack: Vec<(u8, EntityId, String)> = Vec::new();
    let mut dup_counts: BTreeMap<Vec<String>, u32> = BTreeMap::new();

    for heading in headings {
        while stack
            .last()
            .is_some_and(|(lvl, _, _)| *lvl >= heading.level)
        {
            stack.pop();
        }
        let parent_id = stack
            .last()
            .map_or_else(|| root_owner.clone(), |(_, id, _)| id.clone());
        let mut ancestry: Vec<String> = stack.iter().map(|(_, _, t)| t.clone()).collect();
        ancestry.push(heading.text.clone());
        let ordinal_ref = dup_counts.entry(ancestry.clone()).or_insert(0);
        let duplicate_ordinal = *ordinal_ref;
        *ordinal_ref = ordinal_ref.saturating_add(1);

        let sec_id = section_id(
            &key.bundle_key,
            &key.relative_path,
            &ancestry,
            duplicate_ordinal,
        );
        stack.push((heading.level, sec_id.to_entity_id(), heading.text.clone()));
        sections.push(Section {
            id: sec_id,
            bundle_key: key.bundle_key.clone(),
            document_id: doc_id.clone(),
            relative_path: key.relative_path.clone(),
            parent_id,
            heading_level: heading.level,
            heading_text: heading.text.clone(),
            heading_ancestry: ancestry,
            duplicate_ordinal,
            span: heading.section_span,
            heading_span: heading.heading_span,
        });
    }
    assert_eq!(sections.len(), headings.len());
    sections
}

#[allow(clippy::too_many_arguments)] // Connects parsed sources to target index, dependency records, and diagnostics.
fn build_sources(
    key: &DocumentKey,
    doc_id: &okf_search_types::DocumentId,
    root_owner: &EntityId,
    hash: &ContentHash,
    parsed: &ParsedDocument,
    bundle_index: &BundleTargetIndex,
    config: ProjectorConfig,
    deps: &mut DependencyRecord,
    diagnostics: &mut Vec<Diagnostic>,
) -> (
    Vec<SourceDeclaration>,
    BTreeMap<String, okf_search_types::SourceDeclarationId>,
    Vec<ReferenceOccurrence>,
) {
    let mut sources = Vec::with_capacity(parsed.source_decls.len());
    let mut unique_map = BTreeMap::new();
    let mut occs = Vec::new();

    for decl in &parsed.source_decls {
        let id_key = match &decl.source_id {
            Some(sid) if !decl.duplicate_id && !sid.is_empty() => sid.clone(),
            _ => format!("ord:{}", decl.declaration_ordinal),
        };
        let src_id = source_declaration_id(&key.bundle_key, &key.relative_path, &id_key);
        if let Some(ref sid) = decl.source_id
            && !decl.duplicate_id
            && !sid.is_empty()
        {
            unique_map.insert(sid.clone(), src_id.clone());
        }
        let resource_kind = classify_resource(&decl.resource);
        let resolved_target = if resource_kind == ResourceKind::LocalPath {
            let ctx = ResolveContext {
                bundle_key: &key.bundle_key,
                document_id: doc_id,
                self_entity_id: root_owner,
                source_path: &key.relative_path,
                span: decl.span,
                is_frontmatter_path: true,
                compat_root_fallback: config.compat_root_fallback,
            };
            let outcome = resolve_reference(&ctx, &decl.resource, bundle_index);
            record_deps(deps, &outcome);
            if let Some(diag) = outcome.diagnostic {
                diagnostics.push(diag);
            }
            let occ_id = occurrence_id(
                &key.bundle_key,
                &key.relative_path,
                hash,
                decl.span.byte_start,
                decl.span.byte_end,
                OccurrenceKind::FieldRef,
            );
            occs.push(ReferenceOccurrence {
                id: occ_id,
                document_id: doc_id.clone(),
                owner_id: root_owner.clone(),
                source_hash: hash.clone(),
                span: decl.span,
                kind: OccurrenceKind::FieldRef,
                field_role: Some(FieldRole::SourceResource),
                raw_destination: decl.resource.clone(),
                decoded_path: outcome.decoded_path,
                query: outcome.query,
                fragment: outcome.fragment,
                footnote_label: None,
                resolution: outcome.resolution.clone(),
            });
            Some(outcome.resolution)
        } else {
            None
        };

        sources.push(SourceDeclaration {
            id: src_id,
            document_id: doc_id.clone(),
            source_id: decl.source_id.clone(),
            declaration_ordinal: decl.declaration_ordinal,
            duplicate_id: decl.duplicate_id,
            resource: decl.resource.clone(),
            resource_kind,
            title: decl.title.clone(),
            author: decl.author.clone(),
            usage_count: decl.usage_count,
            usage_count_raw: decl.usage_count_raw.clone(),
            modified_at: decl.modified_at.clone(),
            usage_window: decl.usage_window.clone(),
            resolved_target,
            span: decl.span,
        });
    }
    assert_eq!(sources.len(), parsed.source_decls.len());
    (sources, unique_map, occs)
}

fn build_footnotes(
    key: &DocumentKey,
    doc_id: &okf_search_types::DocumentId,
    parsed: &ParsedDocument,
    unique_source_by_label: &BTreeMap<String, okf_search_types::SourceDeclarationId>,
) -> (Vec<FootnoteDefinition>, BTreeMap<String, usize>) {
    let mut defs = Vec::with_capacity(parsed.footnote_defs.len());
    let mut by_label = BTreeMap::new();
    for (idx, def) in parsed.footnote_defs.iter().enumerate() {
        let fn_id = footnote_definition_id(
            &key.bundle_key,
            &key.relative_path,
            &def.label,
            def.duplicate_ordinal,
        );
        let matched = unique_source_by_label.get(&def.label).cloned();
        by_label.entry(def.label.clone()).or_insert(idx);
        defs.push(FootnoteDefinition {
            id: fn_id,
            document_id: doc_id.clone(),
            label: def.label.clone(),
            span: def.span,
            matched_source_id: matched,
            outbound_occurrence_ids: Vec::new(),
        });
    }
    assert_eq!(defs.len(), parsed.footnote_defs.len());
    (defs, by_label)
}

#[allow(clippy::too_many_arguments)] // Resolves computation/executor/attester path fields with dependency recording.
fn append_field_ref_occurrences(
    key: &DocumentKey,
    doc_id: &okf_search_types::DocumentId,
    root_owner: &EntityId,
    hash: &ContentHash,
    parsed: &ParsedDocument,
    bundle_index: &BundleTargetIndex,
    config: ProjectorConfig,
    deps: &mut DependencyRecord,
    diagnostics: &mut Vec<Diagnostic>,
    occurrences: &mut Vec<ReferenceOccurrence>,
) {
    for fref in &parsed.field_refs {
        let ctx = ResolveContext {
            bundle_key: &key.bundle_key,
            document_id: doc_id,
            self_entity_id: root_owner,
            source_path: &key.relative_path,
            span: fref.span,
            is_frontmatter_path: true,
            compat_root_fallback: config.compat_root_fallback,
        };
        let outcome = resolve_reference(&ctx, &fref.raw_value, bundle_index);
        record_deps(deps, &outcome);
        if let Some(diag) = outcome.diagnostic {
            diagnostics.push(diag);
        }
        let occ_id = occurrence_id(
            &key.bundle_key,
            &key.relative_path,
            hash,
            fref.span.byte_start,
            fref.span.byte_end,
            OccurrenceKind::FieldRef,
        );
        occurrences.push(ReferenceOccurrence {
            id: occ_id,
            document_id: doc_id.clone(),
            owner_id: root_owner.clone(),
            source_hash: hash.clone(),
            span: fref.span,
            kind: OccurrenceKind::FieldRef,
            field_role: Some(fref.field_role),
            raw_destination: fref.raw_value.clone(),
            decoded_path: outcome.decoded_path,
            query: outcome.query,
            fragment: outcome.fragment,
            footnote_label: None,
            resolution: outcome.resolution,
        });
    }
}

#[allow(clippy::too_many_arguments)] // Resolves body and footnote Markdown links with owner attachment and deps.
fn append_link_occurrences(
    key: &DocumentKey,
    doc_id: &okf_search_types::DocumentId,
    root_owner: &EntityId,
    hash: &ContentHash,
    parsed: &ParsedDocument,
    sections: &[Section],
    footnotes: &mut [FootnoteDefinition],
    fn_id_by_label: &BTreeMap<String, usize>,
    bundle_index: &BundleTargetIndex,
    config: ProjectorConfig,
    deps: &mut DependencyRecord,
    diagnostics: &mut Vec<Diagnostic>,
    occurrences: &mut Vec<ReferenceOccurrence>,
) {
    for link in &parsed.links {
        // Match the enclosing footnote definition by byte span first (handles duplicate labels).
        let fn_slot = link.in_footnote_label.as_ref().and_then(|lbl| {
            footnotes
                .iter()
                .position(|f| {
                    f.label == *lbl
                        && f.span.byte_start <= link.span.byte_start
                        && link.span.byte_end <= f.span.byte_end
                })
                .or_else(|| fn_id_by_label.get(lbl).copied())
        });
        let owner_id = if let Some(idx) = fn_slot {
            footnotes[idx].id.to_entity_id()
        } else {
            innermost_section_owner(sections, link.span.byte_start)
                .unwrap_or_else(|| root_owner.clone())
        };
        let ctx = ResolveContext {
            bundle_key: &key.bundle_key,
            document_id: doc_id,
            self_entity_id: root_owner,
            source_path: &key.relative_path,
            span: link.span,
            is_frontmatter_path: false,
            compat_root_fallback: config.compat_root_fallback,
        };
        let outcome = resolve_reference(&ctx, &link.raw_destination, bundle_index);
        record_deps(deps, &outcome);
        if let Some(diag) = outcome.diagnostic {
            diagnostics.push(diag);
        }
        let occ_id = occurrence_id(
            &key.bundle_key,
            &key.relative_path,
            hash,
            link.span.byte_start,
            link.span.byte_end,
            OccurrenceKind::LinksTo,
        );
        if let Some(idx) = fn_slot {
            footnotes[idx].outbound_occurrence_ids.push(occ_id.clone());
        }
        occurrences.push(ReferenceOccurrence {
            id: occ_id,
            document_id: doc_id.clone(),
            owner_id,
            source_hash: hash.clone(),
            span: link.span,
            kind: OccurrenceKind::LinksTo,
            field_role: None,
            raw_destination: link.raw_destination.clone(),
            decoded_path: outcome.decoded_path,
            query: outcome.query,
            fragment: outcome.fragment,
            footnote_label: None,
            resolution: outcome.resolution,
        });
    }
}

#[allow(clippy::too_many_arguments)] // Joins body footnote references to unique source declarations.
fn append_citation_occurrences(
    key: &DocumentKey,
    doc_id: &okf_search_types::DocumentId,
    root_owner: &EntityId,
    hash: &ContentHash,
    parsed: &ParsedDocument,
    sections: &[Section],
    unique_source_by_label: &BTreeMap<String, okf_search_types::SourceDeclarationId>,
    sources: &[SourceDeclaration],
    occurrences: &mut Vec<ReferenceOccurrence>,
) {
    let dup_labels: BTreeSet<&str> = sources
        .iter()
        .filter(|s| s.duplicate_id)
        .filter_map(|s| s.source_id.as_deref())
        .collect();
    for fref in &parsed.footnote_refs {
        let owner_id = innermost_section_owner(sections, fref.span.byte_start)
            .unwrap_or_else(|| root_owner.clone());
        let resolution = if let Some(src_id) = unique_source_by_label.get(&fref.label) {
            TargetResolution {
                state: TargetState::Resolved,
                method: None,
                target_id: Some(src_id.to_entity_id()),
                target_path: None,
                fragment_unverified: None,
            }
        } else if dup_labels.contains(fref.label.as_str()) {
            TargetResolution {
                state: TargetState::Ambiguous,
                method: None,
                target_id: None,
                target_path: None,
                fragment_unverified: None,
            }
        } else {
            TargetResolution {
                state: TargetState::Missing,
                method: None,
                target_id: None,
                target_path: None,
                fragment_unverified: None,
            }
        };
        let occ_id = occurrence_id(
            &key.bundle_key,
            &key.relative_path,
            hash,
            fref.span.byte_start,
            fref.span.byte_end,
            OccurrenceKind::Cites,
        );
        occurrences.push(ReferenceOccurrence {
            id: occ_id,
            document_id: doc_id.clone(),
            owner_id,
            source_hash: hash.clone(),
            span: fref.span,
            kind: OccurrenceKind::Cites,
            field_role: None,
            raw_destination: fref.label.clone(),
            decoded_path: None,
            query: None,
            fragment: None,
            footnote_label: Some(fref.label.clone()),
            resolution,
        });
    }
}

fn innermost_section_owner(sections: &[Section], byte_pos: u64) -> Option<EntityId> {
    sections
        .iter()
        .filter(|s| s.span.byte_start <= byte_pos && byte_pos < s.span.byte_end)
        .max_by_key(|s| (s.heading_level, s.span.byte_start))
        .map(|s| s.id.to_entity_id())
}

fn record_deps(deps: &mut DependencyRecord, outcome: &crate::resolve::ResolutionOutcome) {
    for p in &outcome.positive_targets {
        deps.positive_targets.insert(p.clone());
    }
    for p in &outcome.negative_candidates {
        deps.negative_candidates.insert(p.clone());
    }
    for p in &outcome.directory_index_deps {
        deps.directory_index_deps.insert(p.clone());
    }
}

fn build_edges(
    doc_id: &okf_search_types::DocumentId,
    concept: Option<&Concept>,
    sections: &[Section],
    occurrences: &[ReferenceOccurrence],
    sources: &[SourceDeclaration],
    bundle_index: &BundleTargetIndex,
) -> Vec<RelationEdge> {
    let mut edges = Vec::new();
    if let Some(c) = concept {
        let from = doc_id.to_entity_id();
        let to = c.id.to_entity_id();
        edges.push(RelationEdge {
            id: edge_id(&from, RelationKind::Contains, None, to.as_str()),
            from_id: from,
            kind: RelationKind::Contains,
            field_role: None,
            target_state: TargetState::Resolved,
            to_id: Some(to),
            to_display: c.title.clone(),
            occurrence_count: 1,
        });
    }
    for sec in sections {
        let to = sec.id.to_entity_id();
        edges.push(RelationEdge {
            id: edge_id(&sec.parent_id, RelationKind::Contains, None, to.as_str()),
            from_id: sec.parent_id.clone(),
            kind: RelationKind::Contains,
            field_role: None,
            target_state: TargetState::Resolved,
            to_id: Some(to),
            to_display: sec.heading_text.clone(),
            occurrence_count: 1,
        });
    }

    let source_display: BTreeMap<&str, String> = sources
        .iter()
        .map(|s| {
            let label = s
                .title
                .clone()
                .or_else(|| s.source_id.clone())
                .unwrap_or_else(|| s.resource.clone());
            (s.id.as_str(), label)
        })
        .collect();

    let mut aggregated: BTreeMap<
        (EntityId, RelationKind, Option<FieldRole>, String),
        RelationEdge,
    > = BTreeMap::new();
    for occ in occurrences {
        let rel_kind = crate::ports::relation_kind_for_occurrence(occ.kind);
        let target_key = occ.resolution.target_id.as_ref().map_or_else(
            || format!("{:?}:{}", occ.resolution.state, occ.raw_destination),
            |id| id.as_str().to_owned(),
        );
        let display = if occ.resolution.state == TargetState::Resolved {
            occ.resolution
                .target_id
                .as_ref()
                .and_then(|tid| source_display.get(tid.as_str()).cloned())
                .or_else(|| {
                    occ.resolution
                        .target_path
                        .as_deref()
                        .and_then(|tp| bundle_index.targets.get(tp))
                        .map(|t| t.display.clone())
                })
                .or_else(|| occ.resolution.target_path.clone())
                .unwrap_or_else(|| occ.raw_destination.clone())
        } else {
            occ.raw_destination.clone()
        };
        let map_key = (
            occ.owner_id.clone(),
            rel_kind,
            occ.field_role,
            target_key.clone(),
        );
        if let Some(existing) = aggregated.get_mut(&map_key) {
            existing.occurrence_count = existing.occurrence_count.saturating_add(1);
        } else {
            let eid = edge_id(&occ.owner_id, rel_kind, occ.field_role, &target_key);
            aggregated.insert(
                map_key,
                RelationEdge {
                    id: eid,
                    from_id: occ.owner_id.clone(),
                    kind: rel_kind,
                    field_role: occ.field_role,
                    target_state: occ.resolution.state,
                    to_id: occ.resolution.target_id.clone(),
                    to_display: display,
                    occurrence_count: 1,
                },
            );
        }
    }
    edges.extend(aggregated.into_values());
    edges
}

fn build_source_regions(
    doc_id: &okf_search_types::DocumentId,
    root_owner: &EntityId,
    hash: &ContentHash,
    text: &str,
    parsed: &ParsedDocument,
    sections: &[Section],
) -> (Vec<SourceRegion>, bool) {
    let body_start = usize::try_from(parsed.body_byte_start).unwrap_or(text.len());
    if body_start >= text.len() {
        return (Vec::new(), false);
    }
    let line_starts = compute_line_starts(text);
    let mut regions = Vec::new();
    let mut capped = false;

    // Partition body into non-overlapping owner intervals: preamble + each section body up to next heading.
    let mut intervals: Vec<(usize, usize, EntityId, Vec<String>)> = Vec::new();
    let first_heading_start = sections.first().map_or(text.len(), |s| {
        usize::try_from(s.span.byte_start).unwrap_or(text.len())
    });
    if body_start < first_heading_start {
        intervals.push((
            body_start,
            first_heading_start,
            root_owner.clone(),
            Vec::new(),
        ));
    }
    for (idx, sec) in sections.iter().enumerate() {
        let start = usize::try_from(sec.span.byte_start).unwrap_or(text.len());
        let next_start = sections.get(idx.saturating_add(1)).map_or(text.len(), |s| {
            usize::try_from(s.span.byte_start).unwrap_or(text.len())
        });
        let end = next_start.min(usize::try_from(sec.span.byte_end).unwrap_or(text.len()));
        if start < end {
            intervals.push((
                start,
                end,
                sec.id.to_entity_id(),
                sec.heading_ancestry.clone(),
            ));
        }
    }

    for (byte_start, byte_end, owner_id, ancestry) in intervals {
        let slice_start_line = line_for_offset(&line_starts, byte_start);
        let slice_end_line = line_for_offset(&line_starts, byte_end.saturating_sub(1));
        let step = limits::SOURCE_UNIT_LINES_MAX.saturating_sub(limits::SOURCE_UNIT_LINES_OVERLAP);
        assert!(step >= 1);
        let mut cur_line = slice_start_line;
        while cur_line <= slice_end_line {
            if regions.len() >= limits::SOURCE_REGIONS_PER_FILE_MAX {
                capped = true;
                break;
            }
            let win_end_line = cur_line
                .saturating_add(limits::SOURCE_UNIT_LINES_MAX.saturating_sub(1))
                .min(slice_end_line);
            let win_bstart = byte_offset_of_line(&line_starts, cur_line).max(byte_start);
            let win_bend = byte_end_of_line(&line_starts, text.len(), win_end_line).min(byte_end);
            if win_bstart < win_bend && !text[win_bstart..win_bend].trim().is_empty() {
                let bstart_u64 = u64::try_from(win_bstart).unwrap_or(u64::MAX);
                let bend_u64 = u64::try_from(win_bend).unwrap_or(u64::MAX);
                let table_header_span = parsed
                    .tables
                    .iter()
                    .find(|t| t.span.byte_start < bend_u64 && t.span.byte_end > bstart_u64)
                    .map(|t| t.header_span);
                let fence_info = parsed
                    .code_blocks
                    .iter()
                    .find(|c| c.span.byte_start < bend_u64 && c.span.byte_end > bstart_u64)
                    .and_then(|c| c.fence_info.clone());
                if let Ok(span) = SourceSpan::new(bstart_u64, bend_u64, cur_line, win_end_line) {
                    regions.push(SourceRegion {
                        document_id: doc_id.clone(),
                        owner_id: owner_id.clone(),
                        source_hash: hash.clone(),
                        span,
                        heading_ancestry: ancestry.clone(),
                        table_header_span,
                        fence_info,
                    });
                }
            }
            if win_end_line >= slice_end_line {
                break;
            }
            cur_line = cur_line.saturating_add(step);
        }
        if capped {
            break;
        }
    }
    assert!(regions.len() <= limits::SOURCE_REGIONS_PER_FILE_MAX);
    (regions, capped)
}

fn compute_line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, &b) in text.as_bytes().iter().enumerate() {
        if b == b'\n' && idx.saturating_add(1) < text.len() {
            starts.push(idx.saturating_add(1));
        }
    }
    assert_ne!(starts.len(), 0);
    starts
}

fn line_for_offset(line_starts: &[usize], offset: usize) -> u32 {
    let idx = line_starts.partition_point(|&start| start <= offset);
    let one_based = idx.max(1);
    u32::try_from(one_based).unwrap_or(u32::MAX)
}

fn byte_offset_of_line(line_starts: &[usize], one_based_line: u32) -> usize {
    let idx = usize::try_from(one_based_line.saturating_sub(1)).unwrap_or(0);
    line_starts.get(idx).copied().unwrap_or(0)
}

fn byte_end_of_line(line_starts: &[usize], total_len: usize, one_based_line: u32) -> usize {
    let next_idx = usize::try_from(one_based_line).unwrap_or(usize::MAX);
    line_starts.get(next_idx).copied().unwrap_or(total_len)
}

fn compute_store_counts(
    bundles: &[BundleRegistration],
    documents: &BTreeMap<DocumentKey, IndexedDocument>,
) -> StoreCounts {
    let mut counts = StoreCounts {
        bundles: u64::try_from(bundles.len()).unwrap_or(u64::MAX),
        documents: u64::try_from(documents.len()).unwrap_or(u64::MAX),
        ..StoreCounts::default()
    };
    for doc in documents.values() {
        if doc.concept.is_some() {
            counts.concepts = counts.concepts.saturating_add(1);
        }
        if doc.record.kind == DocumentKind::Artifact {
            counts.artifacts = counts.artifacts.saturating_add(1);
        }
        counts.sections = counts
            .sections
            .saturating_add(u64::try_from(doc.sections.len()).unwrap_or(u64::MAX));
        counts.sources = counts
            .sources
            .saturating_add(u64::try_from(doc.sources.len()).unwrap_or(u64::MAX));
        counts.footnotes = counts
            .footnotes
            .saturating_add(u64::try_from(doc.footnotes.len()).unwrap_or(u64::MAX));
        counts.occurrences = counts
            .occurrences
            .saturating_add(u64::try_from(doc.occurrences.len()).unwrap_or(u64::MAX));
        counts.edges = counts
            .edges
            .saturating_add(u64::try_from(doc.edges.len()).unwrap_or(u64::MAX));
        counts.diagnostics = counts
            .diagnostics
            .saturating_add(u64::try_from(doc.record.diagnostics.len()).unwrap_or(u64::MAX));
    }
    counts
}
