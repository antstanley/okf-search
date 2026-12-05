//! OKF v0.2 conformance checks and bounded diagnostic constructors.

use std::collections::BTreeSet;

use okf_search_core::{ParsedHeading, ParsedSourceDecl};
use okf_search_types::{
    Diagnostic, DiagnosticSeverity, DocumentKind, Frontmatter, SourceSpan, limits,
};

/// Pushes a `Diagnostic` if `diagnostics` has not reached `max_diagnostics`.
pub fn push_diag(
    diagnostics: &mut Vec<Diagnostic>,
    max_diagnostics: usize,
    code: &str,
    severity: DiagnosticSeverity,
    span: Option<SourceSpan>,
    message: impl Into<String>,
) {
    assert_ne!(code, "");
    if diagnostics.len() >= max_diagnostics {
        return;
    }
    let msg = message.into();
    assert_ne!(msg.trim(), "");
    diagnostics.push(Diagnostic {
        code: code.to_owned(),
        severity,
        bundle_key: None,
        document_id: None,
        relative_path: None,
        span,
        message: msg,
    });
}

/// Runs document-level OKF §3–§5 conformance checks and appends findings to `diagnostics`.
#[allow(clippy::too_many_arguments)] // Coordinates classification, frontmatter, headings, sources, and citations.
pub fn run_conformance_checks(
    kind: DocumentKind,
    is_bundle_root: bool,
    frontmatter: Option<&Frontmatter>,
    concept_type: Option<&str>,
    headings: &[ParsedHeading],
    source_decls: &[ParsedSourceDecl],
    footnote_ref_labels: &[(&str, SourceSpan)],
    max_diagnostics: usize,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match kind {
        DocumentKind::NonConformant => {
            push_diag(
                diagnostics,
                max_diagnostics,
                "frontmatter-required",
                DiagnosticSeverity::Error,
                None,
                "non-reserved OKF Markdown document requires frontmatter",
            );
        }
        DocumentKind::Concept => {
            if let Some(fm) = frontmatter
                && fm.closed
                && concept_type.is_none_or(|t| t.trim().is_empty())
            {
                push_diag(
                    diagnostics,
                    max_diagnostics,
                    "type-required",
                    DiagnosticSeverity::Error,
                    fm.span,
                    "concept frontmatter requires a non-empty string 'type' field",
                );
            }
        }
        DocumentKind::Index => {
            check_index_frontmatter(is_bundle_root, frontmatter, max_diagnostics, diagnostics);
        }
        DocumentKind::Log => {
            check_log_date_headings(headings, max_diagnostics, diagnostics);
        }
        DocumentKind::Artifact => {}
    }

    check_unresolved_citations(
        source_decls,
        footnote_ref_labels,
        max_diagnostics,
        diagnostics,
    );
    assert!(diagnostics.len() <= max_diagnostics.max(limits::DIAGNOSTICS_PER_DOCUMENT_MAX));
}

fn check_index_frontmatter(
    is_bundle_root: bool,
    frontmatter: Option<&Frontmatter>,
    max_diagnostics: usize,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(fm) = frontmatter else {
        return;
    };
    if !fm.present {
        return;
    }
    let has_disallowed = if is_bundle_root {
        fm.raw_fields.keys().any(|k| k != "okf_version")
    } else {
        true
    };
    if has_disallowed {
        push_diag(
            diagnostics,
            max_diagnostics,
            "index-frontmatter",
            DiagnosticSeverity::Error,
            fm.span,
            "index.md may only carry okf_version frontmatter at the bundle root",
        );
    }
}

fn check_log_date_headings(
    headings: &[ParsedHeading],
    max_diagnostics: usize,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for h in headings {
        if h.level == 2 && !is_iso_date_yyyy_mm_dd(h.text.trim()) {
            push_diag(
                diagnostics,
                max_diagnostics,
                "log-date-heading",
                DiagnosticSeverity::Error,
                Some(h.heading_span),
                format!(
                    "level-2 log.md heading '{}' must be YYYY-MM-DD",
                    h.text.trim()
                ),
            );
        }
    }
}

fn check_unresolved_citations(
    source_decls: &[ParsedSourceDecl],
    footnote_ref_labels: &[(&str, SourceSpan)],
    max_diagnostics: usize,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let unique_ids: BTreeSet<&str> = source_decls
        .iter()
        .filter(|s| !s.duplicate_id)
        .filter_map(|s| s.source_id.as_deref())
        .collect();
    for &(label, span) in footnote_ref_labels {
        if !unique_ids.contains(label) {
            push_diag(
                diagnostics,
                max_diagnostics,
                "unresolved-citation",
                DiagnosticSeverity::Info,
                Some(span),
                format!("citation '[^{label}]' does not match a unique sources[].id"),
            );
        }
    }
}

/// Validates a strict `YYYY-MM-DD` calendar date string for `log.md` level-2 headings.
#[must_use]
pub fn is_iso_date_yyyy_mm_dd(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let Ok(year) = s[0..4].parse::<u32>() else {
        return false;
    };
    let Ok(month) = s[5..7].parse::<u32>() else {
        return false;
    };
    let Ok(day) = s[8..10].parse::<u32>() else {
        return false;
    };
    if !(1..=12).contains(&month) {
        return false;
    }
    let leap = year.rem_euclid(4) == 0 && (year.rem_euclid(100) != 0 || year.rem_euclid(400) == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    let ok = (1..=max_day).contains(&day);
    assert!(!(ok && month == 0));
    ok
}
