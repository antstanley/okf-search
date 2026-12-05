//! Pure-Rust OKF v0.2 document parser adapter implementing `okf_search_core::DocumentParser`.
//!
//! Combines a dedicated OKF-YAML frontmatter scanner with `pulldown-cmark` CommonMark/GFM body
//! parsing so native targets and `wasm32-unknown-unknown` produce byte-identical facts with zero
//! C dependencies.

pub mod diagnostics;
pub mod frontmatter;
pub mod line_index;
pub mod markdown;
pub mod metadata;

use okf_search_core::{DocumentParser, ParseError, ParseInput, ParseLimits, ParsedDocument};
use okf_search_types::limits::PARSER_EXTRACTION_VERSION;
use thiserror::Error;

/// Crate-level error type for `okf-search-parser`.
#[derive(Debug, Error)]
pub enum Error {
    /// Core parser error surfaced while decoding an OKF document.
    #[error(transparent)]
    Parse(#[from] ParseError),
}

/// Result alias for `okf-search-parser`.
pub type Result<T> = std::result::Result<T, Error>;

use crate::diagnostics::run_conformance_checks;
use crate::frontmatter::scan_frontmatter;
use crate::line_index::LineIndex;
use crate::markdown::parse_markdown_body;
use crate::metadata::interpret_metadata;

/// Pure-Rust OKF v0.2 parser implementing `okf_search_core::DocumentParser`.
#[derive(Debug, Default, Clone, Copy)]
pub struct OkfParser;

impl OkfParser {
    /// Creates a new `OkfParser`.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Parses an OKF document using this crate's typed `Result`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Parse`] if the parser reports a fatal parse failure.
    pub fn parse_document(
        &self,
        input: &ParseInput<'_>,
        limits: &ParseLimits,
    ) -> Result<ParsedDocument> {
        <Self as DocumentParser>::parse(self, input, limits).map_err(Error::from)
    }
}

impl DocumentParser for OkfParser {
    fn parser_version(&self) -> u32 {
        PARSER_EXTRACTION_VERSION
    }

    fn parse(
        &self,
        input: &ParseInput<'_>,
        limits: &ParseLimits,
    ) -> std::result::Result<ParsedDocument, ParseError> {
        let text = input.text;
        let line_index = LineIndex::build(text);
        let mut diagnostics = Vec::new();

        let fm_scan = scan_frontmatter(text, &line_index, *limits, &mut diagnostics);
        let interpreted = interpret_metadata(
            input.relative_path,
            fm_scan.frontmatter.as_ref(),
            input.lenient_dates,
            *limits,
            &mut diagnostics,
        );

        let body_out = parse_markdown_body(
            text,
            fm_scan.body_byte_start,
            &line_index,
            *limits,
            &mut diagnostics,
        );

        let ref_labels: Vec<(&str, okf_search_types::SourceSpan)> = body_out
            .footnote_refs
            .iter()
            .map(|r| (r.label.as_str(), r.span))
            .collect();

        run_conformance_checks(
            interpreted.kind,
            input.is_bundle_root,
            fm_scan.frontmatter.as_ref(),
            interpreted.concept_type.as_deref(),
            &body_out.headings,
            &interpreted.source_decls,
            &ref_labels,
            limits.diagnostics_per_document_max,
            &mut diagnostics,
        );

        let byte_len = u64::try_from(text.len()).unwrap_or(u64::MAX);
        let body_byte_start = u64::try_from(fm_scan.body_byte_start).unwrap_or(byte_len);
        assert!(body_byte_start <= byte_len);
        assert_ne!(interpreted.title, "");

        Ok(ParsedDocument {
            kind: interpreted.kind,
            byte_len,
            line_count: line_index.line_count(),
            body_byte_start,
            frontmatter: fm_scan.frontmatter,
            okf_version: interpreted.okf_version,
            title: interpreted.title,
            concept_type: interpreted.concept_type,
            description: interpreted.description,
            resource: interpreted.resource,
            tags: interpreted.tags,
            trust: interpreted.trust,
            lifecycle: interpreted.lifecycle,
            computation: interpreted.computation,
            headings: body_out.headings,
            links: body_out.links,
            footnote_refs: body_out.footnote_refs,
            footnote_defs: body_out.footnote_defs,
            source_decls: interpreted.source_decls,
            field_refs: interpreted.field_refs,
            tables: body_out.tables,
            code_blocks: body_out.code_blocks,
            legacy_citations: body_out.legacy_citations,
            diagnostics,
        })
    }
}
