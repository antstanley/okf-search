//! Compiled structured OKF filters (`QueryFilters`) with section metadata inheritance.

use globset::{GlobBuilder, GlobMatcher};
use okf_search_types::{
    BundleKey, Concept, ContentStaleness, EntityKind, QueryFilters, RelativePath, Section,
    Timestamp, limits,
};

use crate::error::CoreError;
use crate::ports::IndexedDocument;

/// Validated, precompiled filter predicate evaluated uniformly across `lookup`, `search`, and `relations`.
#[derive(Debug, Clone)]
pub struct CompiledFilters {
    raw: QueryFilters,
    path_glob: Option<GlobMatcher>,
}

impl CompiledFilters {
    /// Compiles and validates optional `QueryFilters`.
    pub fn compile(filters: Option<&QueryFilters>) -> Result<Self, CoreError> {
        let raw = filters.cloned().unwrap_or_default();
        let path_glob = match &raw.path_glob {
            Some(pattern) => {
                if pattern.trim().is_empty() || pattern.len() > limits::QUERY_FIELD_BYTES_MAX {
                    return Err(CoreError::invalid_request(
                        "path_glob must be non-empty and within QUERY_FIELD_BYTES_MAX",
                    ));
                }
                // literal_separator(true) ensures `*` never crosses `/` while `**/` matches any depth.
                let glob = GlobBuilder::new(pattern)
                    .literal_separator(true)
                    .build()
                    .map_err(|err| {
                        CoreError::invalid_request(format!("invalid path_glob '{pattern}': {err}"))
                    })?;
                Some(glob.compile_matcher())
            }
            None => None,
        };
        assert_eq!(raw.path_glob.is_some(), path_glob.is_some());
        Ok(Self { raw, path_glob })
    }

    /// Returns `true` if `doc` (at document or concept level) satisfies all compiled predicates.
    #[must_use]
    pub fn matches_document(&self, doc: &IndexedDocument, as_of: &Timestamp) -> bool {
        let entity_kind = EntityKind::from(doc.record.kind);
        self.matches_common(
            &doc.record.bundle_key,
            &doc.record.relative_path,
            entity_kind,
            doc.concept.as_ref(),
            as_of,
        )
    }

    /// Returns `true` if `section` (inheriting its owning concept's metadata) satisfies all predicates.
    #[must_use]
    pub fn matches_section(
        &self,
        doc: &IndexedDocument,
        section: &Section,
        as_of: &Timestamp,
    ) -> bool {
        assert_eq!(section.document_id, doc.record.id);
        self.matches_common(
            &section.bundle_key,
            &section.relative_path,
            EntityKind::Section,
            doc.concept.as_ref(),
            as_of,
        )
    }

    fn matches_common(
        &self,
        bundle_key: &BundleKey,
        relative_path: &RelativePath,
        entity_kind: EntityKind,
        concept: Option<&Concept>,
        as_of: &Timestamp,
    ) -> bool {
        if !self.raw.bundle_keys.is_empty() && !self.raw.bundle_keys.contains(bundle_key) {
            return false;
        }
        if let Some(ref matcher) = self.path_glob
            && !matcher.is_match(relative_path.as_str())
        {
            return false;
        }
        if !self.raw.entity_kinds.is_empty() && !self.raw.entity_kinds.contains(&entity_kind) {
            return false;
        }
        if !self.has_concept_level_predicates() {
            return true;
        }
        let Some(c) = concept else {
            return false;
        };
        matches_concept_metadata(&self.raw, c, as_of)
    }

    fn has_concept_level_predicates(&self) -> bool {
        !self.raw.concept_types.is_empty()
            || self.raw.resource.is_some()
            || !self.raw.tags_any.is_empty()
            || !self.raw.tags_all.is_empty()
            || !self.raw.lifecycle_statuses.is_empty()
            || !self.raw.trust_tiers.is_empty()
            || self.raw.verification_valid.is_some()
            || !self.raw.staleness.is_empty()
    }
}

fn matches_concept_metadata(raw: &QueryFilters, concept: &Concept, as_of: &Timestamp) -> bool {
    if !raw.concept_types.is_empty() {
        let Some(ref ctype) = concept.concept_type else {
            return false;
        };
        if !raw.concept_types.contains(ctype) {
            return false;
        }
    }
    if let Some(ref req_res) = raw.resource
        && concept.resource.as_deref() != Some(req_res.as_str())
    {
        return false;
    }
    if !raw.tags_any.is_empty() && !raw.tags_any.iter().any(|t| concept.tags.contains(t)) {
        return false;
    }
    if !raw.tags_all.is_empty() && !raw.tags_all.iter().all(|t| concept.tags.contains(t)) {
        return false;
    }
    if !raw.lifecycle_statuses.is_empty()
        && !raw.lifecycle_statuses.contains(&concept.lifecycle.status)
    {
        return false;
    }
    if !raw.trust_tiers.is_empty() && !raw.trust_tiers.contains(&concept.trust.declared_trust_tier)
    {
        return false;
    }
    if let Some(want_valid) = raw.verification_valid
        && concept.trust.verification_metadata_valid != want_valid
    {
        return false;
    }
    if !raw.staleness.is_empty() {
        let state: ContentStaleness = concept.lifecycle.evaluate_staleness(as_of);
        if !raw.staleness.contains(&state) {
            return false;
        }
    }
    assert_ne!(concept.title, "");
    true
}
