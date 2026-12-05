//! `SourceRegion` body inverted postings (split-term and whole-lexeme streams) and
//! per-owner complementary region selection (`REGIONS_PER_OWNER_MAX = 4`).

use std::collections::{BTreeMap, BTreeSet};

use okf_search_types::{
    AnalysisMode, DocumentKey, EntityId, SourceRegion, TermMatch, TruncationKind, limits,
};

use crate::analyzer::{tokenize_identifiers, tokenize_split};
use crate::metadata_index::required_term_count;
use crate::ports::{GenerationState, RegionTerms, WorkBudget};

const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;

/// Posting entry referencing one indexed `SourceRegion`.
#[derive(Debug, Clone, Copy)]
pub struct RegionPosting {
    /// Index into `BodyIndex::regions`.
    pub region_idx: u32,
    /// Term frequency inside this region.
    pub tf: u16,
}

/// Stored metadata for one indexed body region.
#[derive(Debug, Clone)]
pub struct IndexedRegionMeta {
    /// Owning document key.
    pub doc_key: DocumentKey,
    /// Owning entity (`sec_`, `con_`, or `doc_`).
    pub owner_id: EntityId,
    /// Region descriptor.
    pub region: SourceRegion,
    /// Split-token length of this region.
    pub token_len: u32,
}

/// Ranked body region hit returned by `BodyIndex::score_regions`.
#[derive(Debug, Clone)]
pub struct BodyRegionHit {
    /// Owning document key.
    pub doc_key: DocumentKey,
    /// Owning section/concept/document entity ID.
    pub owner_id: EntityId,
    /// Matched source region.
    pub region: SourceRegion,
    /// BM25 score of this region.
    pub score: f64,
    /// Distinct query terms matched in this region.
    pub matched_terms: u32,
}

/// In-memory `SourceRegion` inverted index supporting both split terms and whole lexemes.
#[derive(Debug, Default)]
pub struct BodyIndex {
    regions: Vec<IndexedRegionMeta>,
    avg_region_len: f64,
    split_postings: BTreeMap<String, Vec<RegionPosting>>,
    ident_postings: BTreeMap<String, Vec<RegionPosting>>,
}

/// Pre-analyzes every `SourceRegion` slice in `text` into compact split and identifier term maps.
#[must_use]
pub fn analyze_regions(regions: &[SourceRegion], text: &str) -> Vec<RegionTerms> {
    let mut out = Vec::with_capacity(regions.len());
    for region in regions {
        let start = usize::try_from(region.span.byte_start).unwrap_or(text.len());
        let end = usize::try_from(region.span.byte_end).unwrap_or(text.len());
        if start >= end
            || end > text.len()
            || !text.is_char_boundary(start)
            || !text.is_char_boundary(end)
        {
            out.push(RegionTerms::default());
            continue;
        }
        out.push(analyze_region_slice(&text[start..end]));
    }
    assert_eq!(out.len(), regions.len());
    out
}

fn analyze_region_slice(slice: &str) -> RegionTerms {
    let split_tokens = tokenize_split(slice);
    let token_len = u32::try_from(split_tokens.len()).unwrap_or(u32::MAX);
    let mut split_tf: BTreeMap<String, u16> = BTreeMap::new();
    for tok in split_tokens {
        let count = split_tf.entry(tok.text).or_insert(0);
        *count = count.saturating_add(1);
    }
    let mut ident_tf: BTreeMap<String, u16> = BTreeMap::new();
    for tok in tokenize_identifiers(slice) {
        let count = ident_tf.entry(tok.text).or_insert(0);
        *count = count.saturating_add(1);
    }
    RegionTerms {
        token_len,
        split_tf,
        ident_tf,
    }
}

impl BodyIndex {
    /// Builds a `BodyIndex` from pre-analyzed `region_terms` (falling back to `source_text` when
    /// `region_terms` was not populated), enabling Stage-2 sharded search without `source` shards.
    #[must_use]
    pub fn build(state: &GenerationState) -> Self {
        let mut idx = Self::default();
        let mut total_tokens: u64 = 0;

        for (doc_key, doc) in &state.documents {
            if doc.regions.is_empty() {
                continue;
            }
            if doc.region_terms.len() == doc.regions.len() {
                for (region, terms) in doc.regions.iter().zip(&doc.region_terms) {
                    idx.insert_region_terms(doc_key, region, terms, &mut total_tokens);
                }
            } else if let Some(ref text) = doc.source_text {
                let computed = analyze_regions(&doc.regions, text);
                for (region, terms) in doc.regions.iter().zip(&computed) {
                    idx.insert_region_terms(doc_key, region, terms, &mut total_tokens);
                }
            }
        }

        let n = u32::try_from(idx.regions.len()).unwrap_or(u32::MAX).max(1);
        let tot_u32 = u32::try_from(total_tokens.min(u64::from(u32::MAX))).unwrap_or(u32::MAX);
        idx.avg_region_len = (f64::from(tot_u32) / f64::from(n)).max(1.0);
        assert!(idx.avg_region_len >= 1.0);
        idx
    }

    fn insert_region_terms(
        &mut self,
        doc_key: &DocumentKey,
        region: &SourceRegion,
        terms: &RegionTerms,
        total_tokens: &mut u64,
    ) {
        if terms.token_len == 0 && terms.split_tf.is_empty() && terms.ident_tf.is_empty() {
            return;
        }
        let region_idx = u32::try_from(self.regions.len()).unwrap_or(u32::MAX);
        *total_tokens = total_tokens.saturating_add(u64::from(terms.token_len));
        for (term, &tf) in &terms.split_tf {
            self.split_postings
                .entry(term.clone())
                .or_default()
                .push(RegionPosting { region_idx, tf });
        }
        for (term, &tf) in &terms.ident_tf {
            self.ident_postings
                .entry(term.clone())
                .or_default()
                .push(RegionPosting { region_idx, tf });
        }
        self.regions.push(IndexedRegionMeta {
            doc_key: doc_key.clone(),
            owner_id: region.owner_id.clone(),
            region: region.clone(),
            token_len: terms.token_len,
        });
    }

    /// Returns candidate `DocumentKey`s whose body contains every specified whole lexeme
    /// (used as the prefilter for `phrase` and `near` positional queries).
    pub fn prefilter_documents_all_lexemes(
        &self,
        lexemes: &[String],
        budget: &mut WorkBudget,
    ) -> BTreeSet<DocumentKey> {
        if lexemes.is_empty() {
            return BTreeSet::new();
        }
        let mut intersection: Option<BTreeSet<DocumentKey>> = None;
        for lex in lexemes {
            let Some(postings) = self.ident_postings.get(lex) else {
                return BTreeSet::new();
            };
            let mut docs_for_term = BTreeSet::new();
            for p in postings {
                if budget.postings >= budget.limits.postings_max {
                    budget.record_truncation(
                        TruncationKind::Postings,
                        u64::from(budget.limits.postings_max),
                        Some(1),
                        "positional prefilter postings budget reached",
                    );
                    break;
                }
                budget.postings = budget.postings.saturating_add(1);
                let meta = &self.regions[usize::try_from(p.region_idx).unwrap_or(0)];
                docs_for_term.insert(meta.doc_key.clone());
            }
            intersection = Some(match intersection {
                None => docs_for_term,
                Some(prev) => prev.intersection(&docs_for_term).cloned().collect(),
            });
            if intersection.as_ref().is_some_and(BTreeSet::is_empty) {
                break;
            }
        }
        intersection.unwrap_or_default()
    }

    /// Scores `SourceRegion`s for `terms` under `analysis` and `term_match`.
    pub fn score_regions(
        &self,
        terms: &[String],
        analysis: AnalysisMode,
        term_match: TermMatch,
        budget: &mut WorkBudget,
    ) -> Vec<BodyRegionHit> {
        if terms.is_empty() || self.regions.is_empty() {
            return Vec::new();
        }
        let table = match analysis {
            AnalysisMode::Split => &self.split_postings,
            AnalysisMode::Identifiers => &self.ident_postings,
        };
        let mut seen_terms = BTreeSet::new();
        let unique_terms: Vec<&str> = terms
            .iter()
            .filter(|t| seen_terms.insert(t.as_str()))
            .map(String::as_str)
            .collect();
        let n_f64 = f64::from(u32::try_from(self.regions.len()).unwrap_or(u32::MAX));
        let mut accum: BTreeMap<u32, (f64, u32)> = BTreeMap::new();

        for term in &unique_terms {
            let Some(postings) = table.get(*term) else {
                continue;
            };
            let df_f64 = f64::from(u32::try_from(postings.len()).unwrap_or(u32::MAX));
            let idf = (((n_f64 - df_f64 + 0.5) / (df_f64 + 0.5)) + 1.0)
                .ln()
                .max(0.01);
            for p in postings {
                if budget.postings >= budget.limits.postings_max {
                    budget.record_truncation(
                        TruncationKind::Postings,
                        u64::from(budget.limits.postings_max),
                        Some(1),
                        "body postings budget reached",
                    );
                    break;
                }
                budget.postings = budget.postings.saturating_add(1);
                let meta = &self.regions[usize::try_from(p.region_idx).unwrap_or(0)];
                let tf_f = f64::from(p.tf);
                let dl = f64::from(meta.token_len.max(1));
                let denom = tf_f + BM25_K1 * (1.0 - BM25_B + BM25_B * (dl / self.avg_region_len));
                let score = idf * ((tf_f * (BM25_K1 + 1.0)) / denom);
                let entry = accum.entry(p.region_idx).or_insert((0.0, 0));
                entry.0 += score;
                entry.1 = entry.1.saturating_add(1);
            }
        }

        let min_terms = required_term_count(term_match, unique_terms.len());
        let mut hits: Vec<BodyRegionHit> = accum
            .into_iter()
            .filter(|(_, (_, matched))| *matched >= min_terms)
            .map(|(ridx, (score, matched_terms))| {
                let meta = &self.regions[usize::try_from(ridx).unwrap_or(0)];
                BodyRegionHit {
                    doc_key: meta.doc_key.clone(),
                    owner_id: meta.owner_id.clone(),
                    region: meta.region.clone(),
                    score,
                    matched_terms,
                }
            })
            .collect();
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.doc_key.cmp(&b.doc_key))
                .then_with(|| a.region.span.byte_start.cmp(&b.region.span.byte_start))
        });
        assert!(hits.windows(2).all(|w| w[0].score >= w[1].score));
        hits
    }

    /// Selects up to `REGIONS_PER_OWNER_MAX` complementary non-overlapping regions per document
    /// and returns `(selected_regions, omitted_count)`.
    #[must_use]
    pub fn select_complementary_regions(hits: &[BodyRegionHit]) -> (Vec<BodyRegionHit>, u32) {
        let mut selected: Vec<BodyRegionHit> = Vec::new();
        let mut omitted: u32 = 0;

        for hit in hits {
            let overlaps = selected.iter().any(|existing| {
                existing.region.span.start_line <= hit.region.span.end_line
                    && hit.region.span.start_line <= existing.region.span.end_line
            });
            if overlaps {
                continue;
            }
            if selected.len() < limits::REGIONS_PER_OWNER_MAX {
                selected.push(hit.clone());
            } else {
                omitted = omitted.saturating_add(1);
            }
        }
        assert!(selected.len() <= limits::REGIONS_PER_OWNER_MAX);
        (selected, omitted)
    }
}
