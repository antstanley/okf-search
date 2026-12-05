//! Keyed exact/prefix lookup tables and 7-field OKF BM25/BM25F metadata inverted index.
//!
//! M0 seed weights (`04-retrieval-and-evidence.md`):
//! `title: 8.0`, `concept_key: 6.0`, `resource: 5.0`, `tags: 4.0`,
//! `description: 3.0`, `heading_ancestry: 3.0`, `concept_type: 2.0` (`k1 = 1.2`, `b = 0.75`).

use std::collections::{BTreeMap, BTreeSet};

use okf_search_types::{
    AnalysisMode, DocumentKey, EntityId, FieldNormalization, TermMatch, TruncationKind,
};

use crate::analyzer::{tokenize_identifiers, tokenize_split};
use crate::ports::{GenerationState, IndexedDocument, WorkBudget};

const FIELD_COUNT: usize = 7;
const FIELD_TITLE: usize = 0;
const FIELD_CONCEPT_KEY: usize = 1;
const FIELD_RESOURCE: usize = 2;
const FIELD_TAGS: usize = 3;
const FIELD_DESCRIPTION: usize = 4;
const FIELD_HEADING_ANCESTRY: usize = 5;
const FIELD_CONCEPT_TYPE: usize = 6;

/// Frozen M0 OKF metadata field weights from `04-retrieval-and-evidence.md`.
pub const FIELD_WEIGHTS: [f64; FIELD_COUNT] = [8.0, 6.0, 5.0, 4.0, 3.0, 3.0, 2.0];
const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;

/// Posting entry storing per-field term frequencies for one indexed document ordinal.
#[derive(Debug, Clone)]
pub struct MetadataPosting {
    /// Index into `MetadataIndex::docs`.
    pub doc_idx: u32,
    /// Term frequency across the 7 OKF metadata fields.
    pub field_tf: [u16; FIELD_COUNT],
}

/// Scored metadata candidate returned by `MetadataIndex::score_terms`.
#[derive(Debug, Clone)]
pub struct MetadataHit {
    /// Owning document key.
    pub doc_key: DocumentKey,
    /// Computed BM25 or BM25F score.
    pub score: f64,
    /// Number of distinct query terms matched.
    pub matched_terms: u32,
}

/// In-memory keyed lookup maps and fielded BM25/BM25F postings built lazily per generation.
#[derive(Debug, Default)]
pub struct MetadataIndex {
    docs: Vec<DocumentKey>,
    field_lens: Vec<[u32; FIELD_COUNT]>,
    avg_field_lens: [f64; FIELD_COUNT],
    split_postings: BTreeMap<String, Vec<MetadataPosting>>,
    ident_postings: BTreeMap<String, Vec<MetadataPosting>>,
    entity_to_doc: BTreeMap<EntityId, DocumentKey>,
    concept_key_to_docs: BTreeMap<String, Vec<DocumentKey>>,
    path_to_docs: BTreeMap<String, Vec<DocumentKey>>,
    title_exact: BTreeMap<String, Vec<DocumentKey>>,
    title_folded: BTreeMap<String, Vec<DocumentKey>>,
    resource_exact: BTreeMap<String, Vec<DocumentKey>>,
    prefix_dictionary: BTreeMap<String, Vec<DocumentKey>>,
}

impl MetadataIndex {
    /// Builds a complete `MetadataIndex` deterministically from `state`.
    #[must_use]
    pub fn build(state: &GenerationState) -> Self {
        let mut idx = Self::default();
        let mut total_lens = [0u64; FIELD_COUNT];

        for (doc_key, doc) in &state.documents {
            let doc_idx = u32::try_from(idx.docs.len()).unwrap_or(u32::MAX);
            idx.docs.push(doc_key.clone());
            idx.register_exact_keys(doc_key, doc);
            let lens = idx.index_document_fields(doc_idx, doc);
            for (slot, &len) in total_lens.iter_mut().zip(lens.iter()) {
                *slot = slot.saturating_add(u64::from(len));
            }
            idx.field_lens.push(lens);
        }

        let n = u32::try_from(idx.docs.len()).unwrap_or(u32::MAX).max(1);
        let n_f64 = f64::from(n);
        for (avg, &tot) in idx.avg_field_lens.iter_mut().zip(total_lens.iter()) {
            let tot_u32 = u32::try_from(tot.min(u64::from(u32::MAX))).unwrap_or(u32::MAX);
            *avg = (f64::from(tot_u32) / n_f64).max(1.0);
        }
        assert_eq!(idx.docs.len(), state.documents.len());
        assert_eq!(idx.field_lens.len(), idx.docs.len());
        idx
    }

    /// Looks up the owning `DocumentKey` for an exact opaque `EntityId`.
    #[must_use]
    pub fn doc_by_entity_id(&self, id: &EntityId) -> Option<&DocumentKey> {
        self.entity_to_doc.get(id)
    }

    /// Looks up documents matching an exact OKF `concept_key`.
    #[must_use]
    pub fn docs_by_concept_key(&self, concept_key: &str) -> &[DocumentKey] {
        self.concept_key_to_docs
            .get(concept_key)
            .map_or(&[], Vec::as_slice)
    }

    /// Looks up documents matching an exact normalized `relative_path`.
    #[must_use]
    pub fn docs_by_path(&self, relative_path: &str) -> &[DocumentKey] {
        self.path_to_docs
            .get(relative_path)
            .map_or(&[], Vec::as_slice)
    }

    /// Looks up concepts matching an exact title (case-sensitive first, else case-folded).
    #[must_use]
    pub fn docs_by_title(&self, title: &str) -> &[DocumentKey] {
        if let Some(exact) = self.title_exact.get(title) {
            return exact.as_slice();
        }
        let folded = title.to_lowercase();
        self.title_folded.get(&folded).map_or(&[], Vec::as_slice)
    }

    /// Looks up concepts matching an exact frontmatter `resource` value.
    #[must_use]
    pub fn docs_by_resource(&self, resource: &str) -> &[DocumentKey] {
        self.resource_exact.get(resource).map_or(&[], Vec::as_slice)
    }

    /// Performs a bounded B-tree range scan over lowercased titles and concept keys.
    pub fn docs_by_prefix(&self, prefix: &str, budget: &mut WorkBudget) -> Vec<DocumentKey> {
        let needle = prefix.to_lowercase();
        assert_ne!(needle, "");
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        let mut scanned: u32 = 0;

        for (dict_key, keys) in self.prefix_dictionary.range(needle.clone()..) {
            if !dict_key.starts_with(&needle) {
                break;
            }
            if scanned >= budget.limits.dictionary_entries_max {
                budget.record_truncation(
                    TruncationKind::DictionaryEntries,
                    u64::from(budget.limits.dictionary_entries_max),
                    Some(1),
                    "prefix dictionary expansion limit reached",
                );
                break;
            }
            scanned = scanned.saturating_add(1);
            for k in keys {
                if seen.insert(k.clone()) {
                    out.push(k.clone());
                }
            }
        }
        assert!(scanned <= budget.limits.dictionary_entries_max);
        out
    }

    /// Scores metadata candidates for `terms` under `analysis`, `normalization`, and `term_match`.
    pub fn score_terms(
        &self,
        terms: &[String],
        analysis: AnalysisMode,
        normalization: FieldNormalization,
        term_match: TermMatch,
        budget: &mut WorkBudget,
    ) -> Vec<MetadataHit> {
        if terms.is_empty() || self.docs.is_empty() {
            return Vec::new();
        }
        let table = match analysis {
            AnalysisMode::Split => &self.split_postings,
            AnalysisMode::Identifiers => &self.ident_postings,
        };
        let unique_terms: Vec<&str> = dedup_terms(terms);
        let doc_count_f64 = f64::from(u32::try_from(self.docs.len()).unwrap_or(u32::MAX));
        let mut accum: BTreeMap<u32, (f64, u32)> = BTreeMap::new();

        for term in &unique_terms {
            let Some(postings) = table.get(*term) else {
                continue;
            };
            let df_f64 = f64::from(u32::try_from(postings.len()).unwrap_or(u32::MAX));
            // Clipped positive IDF so ubiquitous terms remain non-negative and bounded.
            let idf = (((doc_count_f64 - df_f64 + 0.5) / (df_f64 + 0.5)) + 1.0)
                .ln()
                .max(0.01);

            for posting in postings {
                if budget.postings >= budget.limits.postings_max {
                    budget.record_truncation(
                        TruncationKind::Postings,
                        u64::from(budget.limits.postings_max),
                        Some(1),
                        "lexical postings budget reached",
                    );
                    break;
                }
                budget.postings = budget.postings.saturating_add(1);
                let doc_i = usize::try_from(posting.doc_idx).unwrap_or(0);
                let lens = self.field_lens[doc_i];
                let term_score = match normalization {
                    FieldNormalization::Combined => {
                        score_combined_bm25(&posting.field_tf, &lens, &self.avg_field_lens, idf)
                    }
                    FieldNormalization::Bm25f => {
                        score_bm25f(&posting.field_tf, &lens, &self.avg_field_lens, idf)
                    }
                };
                if term_score > 0.0 {
                    if !accum.contains_key(&posting.doc_idx)
                        && u32::try_from(accum.len()).unwrap_or(u32::MAX)
                            >= budget.limits.candidates_max
                    {
                        budget.record_truncation(
                            TruncationKind::Candidates,
                            u64::from(budget.limits.candidates_max),
                            Some(1),
                            "metadata candidate limit reached",
                        );
                        continue;
                    }
                    let entry = accum.entry(posting.doc_idx).or_insert((0.0, 0));
                    entry.0 += term_score;
                    entry.1 = entry.1.saturating_add(1);
                }
            }
        }

        let min_terms = required_term_count(term_match, unique_terms.len());
        let mut hits: Vec<MetadataHit> = accum
            .into_iter()
            .filter(|(_, (_, matched))| *matched >= min_terms)
            .map(|(doc_idx, (score, matched_terms))| MetadataHit {
                doc_key: self.docs[usize::try_from(doc_idx).unwrap_or(0)].clone(),
                score,
                matched_terms,
            })
            .collect();
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.doc_key.cmp(&b.doc_key))
        });
        assert!(hits.windows(2).all(|w| w[0].score >= w[1].score));
        hits
    }

    fn register_exact_keys(&mut self, doc_key: &DocumentKey, doc: &IndexedDocument) {
        self.entity_to_doc
            .insert(doc.record.id.to_entity_id(), doc_key.clone());
        self.path_to_docs
            .entry(doc.record.relative_path.as_str().to_owned())
            .or_default()
            .push(doc_key.clone());

        if let Some(ref c) = doc.concept {
            self.entity_to_doc
                .insert(c.id.to_entity_id(), doc_key.clone());
            self.concept_key_to_docs
                .entry(c.concept_key.clone())
                .or_default()
                .push(doc_key.clone());
            self.title_exact
                .entry(c.title.clone())
                .or_default()
                .push(doc_key.clone());
            let folded_title = c.title.to_lowercase();
            self.title_folded
                .entry(folded_title.clone())
                .or_default()
                .push(doc_key.clone());
            self.prefix_dictionary
                .entry(folded_title)
                .or_default()
                .push(doc_key.clone());
            self.prefix_dictionary
                .entry(c.concept_key.to_lowercase())
                .or_default()
                .push(doc_key.clone());
            if let Some(ref res) = c.resource {
                self.resource_exact
                    .entry(res.clone())
                    .or_default()
                    .push(doc_key.clone());
            }
        }
        for sec in &doc.sections {
            self.entity_to_doc
                .insert(sec.id.to_entity_id(), doc_key.clone());
        }
        for src in &doc.sources {
            self.entity_to_doc
                .insert(src.id.to_entity_id(), doc_key.clone());
        }
        for fnd in &doc.footnotes {
            self.entity_to_doc
                .insert(fnd.id.to_entity_id(), doc_key.clone());
        }
        for occ in &doc.occurrences {
            self.entity_to_doc
                .insert(occ.id.to_entity_id(), doc_key.clone());
        }
    }

    fn index_document_fields(&mut self, doc_idx: u32, doc: &IndexedDocument) -> [u32; FIELD_COUNT] {
        let mut field_texts: [String; FIELD_COUNT] = Default::default();
        if let Some(ref c) = doc.concept {
            field_texts[FIELD_TITLE].clone_from(&c.title);
            field_texts[FIELD_CONCEPT_KEY].clone_from(&c.concept_key);
            if let Some(ref res) = c.resource {
                field_texts[FIELD_RESOURCE].clone_from(res);
            }
            field_texts[FIELD_TAGS] = c.tags.join(" ");
            if let Some(ref desc) = c.description {
                field_texts[FIELD_DESCRIPTION].clone_from(desc);
            }
            if let Some(ref ct) = c.concept_type {
                field_texts[FIELD_CONCEPT_TYPE].clone_from(ct);
            }
        } else {
            doc.record
                .relative_path
                .file_stem()
                .clone_into(&mut field_texts[FIELD_TITLE]);
            doc.record
                .relative_path
                .concept_key()
                .clone_into(&mut field_texts[FIELD_CONCEPT_KEY]);
        }
        let headings_joined: Vec<&str> = doc
            .sections
            .iter()
            .map(|s| s.heading_text.as_str())
            .collect();
        field_texts[FIELD_HEADING_ANCESTRY] = headings_joined.join(" ");

        let mut lens = [0u32; FIELD_COUNT];
        let mut split_acc: BTreeMap<String, [u16; FIELD_COUNT]> = BTreeMap::new();
        let mut ident_acc: BTreeMap<String, [u16; FIELD_COUNT]> = BTreeMap::new();

        for (field_i, text) in field_texts.iter().enumerate() {
            if text.is_empty() {
                continue;
            }
            let split_tokens = tokenize_split(text);
            lens[field_i] = u32::try_from(split_tokens.len()).unwrap_or(u32::MAX);
            for tok in split_tokens {
                let counts = split_acc.entry(tok.text).or_insert([0u16; FIELD_COUNT]);
                counts[field_i] = counts[field_i].saturating_add(1);
            }
            for tok in tokenize_identifiers(text) {
                let counts = ident_acc.entry(tok.text).or_insert([0u16; FIELD_COUNT]);
                counts[field_i] = counts[field_i].saturating_add(1);
            }
        }

        for (term, field_tf) in split_acc {
            self.split_postings
                .entry(term)
                .or_default()
                .push(MetadataPosting { doc_idx, field_tf });
        }
        for (term, field_tf) in ident_acc {
            self.ident_postings
                .entry(term)
                .or_default()
                .push(MetadataPosting { doc_idx, field_tf });
        }
        lens
    }
}

fn score_combined_bm25(
    tf: &[u16; FIELD_COUNT],
    lens: &[u32; FIELD_COUNT],
    avg_lens: &[f64; FIELD_COUNT],
    idf: f64,
) -> f64 {
    let mut sum = 0.0;
    for i in 0..FIELD_COUNT {
        if tf[i] == 0 {
            continue;
        }
        let tf_f = f64::from(tf[i]);
        let dl = f64::from(lens[i].max(1));
        let avg = avg_lens[i].max(1.0);
        let denom = tf_f + BM25_K1 * (1.0 - BM25_B + BM25_B * (dl / avg));
        sum += FIELD_WEIGHTS[i] * idf * ((tf_f * (BM25_K1 + 1.0)) / denom);
    }
    sum
}

fn score_bm25f(
    tf: &[u16; FIELD_COUNT],
    lens: &[u32; FIELD_COUNT],
    avg_lens: &[f64; FIELD_COUNT],
    idf: f64,
) -> f64 {
    let mut pseudo_tf = 0.0;
    for i in 0..FIELD_COUNT {
        if tf[i] == 0 {
            continue;
        }
        let dl = f64::from(lens[i].max(1));
        let avg = avg_lens[i].max(1.0);
        let norm = 1.0 - BM25_B + BM25_B * (dl / avg);
        pseudo_tf += FIELD_WEIGHTS[i] * (f64::from(tf[i]) / norm);
    }
    if pseudo_tf <= 0.0 {
        return 0.0;
    }
    idf * ((pseudo_tf * (BM25_K1 + 1.0)) / (pseudo_tf + BM25_K1))
}

fn dedup_terms(terms: &[String]) -> Vec<&str> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(terms.len());
    for t in terms {
        if seen.insert(t.as_str()) {
            out.push(t.as_str());
        }
    }
    out
}

pub(crate) fn required_term_count(term_match: TermMatch, total_terms: usize) -> u32 {
    let total_u32 = u32::try_from(total_terms).unwrap_or(u32::MAX);
    match term_match {
        TermMatch::Any => 1,
        TermMatch::All => total_u32.max(1),
        TermMatch::AtLeast(n) => n.max(1),
    }
}
