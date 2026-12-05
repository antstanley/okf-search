//! Independent parser-free corpus oracle scanning raw Markdown/frontmatter text for footnote
//! citations (`[^label]`), `sources[].id` declarations, and exact literal substrings.
//!
//! Used by `okf-eval` to cross-check attribution and literal recall independently of
//! `okf-search-parser`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use crate::Result;

/// Independent per-document oracle facts scanned without invoking `okf-search-parser`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OracleDocFacts {
    /// Declared `sources[].id` values observed inside frontmatter.
    pub declared_source_ids: BTreeSet<String>,
    /// Cited `[^label]` footnote labels observed outside fenced code blocks in the body.
    pub body_citation_labels: BTreeSet<String>,
    /// Joined citation labels present in both body and `sources[].id`.
    pub joined_source_ids: BTreeSet<String>,
}

/// Scans a corpus file set independently of `okf-search-parser`.
///
/// # Errors
///
/// Returns [`crate::BenchError::Io`] if reading any listed file fails.
pub fn scan_corpus_oracle(
    root: &Path,
    relative_paths: &[String],
) -> Result<BTreeMap<String, OracleDocFacts>> {
    assert!(root.is_dir());
    let mut out = BTreeMap::new();
    for rel in relative_paths {
        let text = fs::read_to_string(root.join(rel))?;
        out.insert(rel.clone(), scan_document_oracle(&text));
    }
    assert_eq!(out.len(), relative_paths.len());
    Ok(out)
}

/// Scans one UTF-8 OKF document independently of `okf-search-parser`.
#[must_use]
pub fn scan_document_oracle(text: &str) -> OracleDocFacts {
    let trimmed = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let (fm_text, body_text) = split_frontmatter_raw(trimmed);
    let declared_source_ids = extract_source_ids_naive(fm_text);
    let body_citation_labels = extract_footnote_refs_naive(body_text);
    let joined_source_ids: BTreeSet<String> = body_citation_labels
        .intersection(&declared_source_ids)
        .cloned()
        .collect();
    assert!(joined_source_ids.len() <= declared_source_ids.len());
    OracleDocFacts {
        declared_source_ids,
        body_citation_labels,
        joined_source_ids,
    }
}

/// Independent byte-exact literal substring scan returning relative paths containing `needle`.
///
/// # Errors
///
/// Returns [`crate::BenchError::Io`] if reading any file fails.
pub fn oracle_literal_matches(
    root: &Path,
    relative_paths: &[String],
    needle: &str,
) -> Result<BTreeSet<String>> {
    assert_ne!(needle, "");
    let mut matched = BTreeSet::new();
    for rel in relative_paths {
        let text = fs::read_to_string(root.join(rel))?;
        if text.contains(needle) {
            matched.insert(rel.clone());
        }
    }
    Ok(matched)
}

fn split_frontmatter_raw(text: &str) -> (&str, &str) {
    let after_open = if let Some(rest) = text.strip_prefix("---\r\n") {
        rest
    } else if let Some(rest) = text.strip_prefix("---\n") {
        rest
    } else {
        return ("", text);
    };

    let mut offset = 0usize;
    for line in after_open.split_inclusive('\n') {
        let stripped = line.trim_end_matches(['\r', '\n']);
        if stripped == "---" || stripped.starts_with("--- ") || stripped.starts_with("---\t") {
            let fm = &after_open[..offset];
            let body = &after_open[offset.saturating_add(line.len())..];
            return (fm, body);
        }
        offset = offset.saturating_add(line.len());
    }
    (after_open, "")
}

fn extract_source_ids_naive(fm: &str) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    let mut in_sources = false;
    for line in fm.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() || trimmed.trim_start().starts_with('#') {
            continue;
        }
        let indent = line.len().saturating_sub(line.trim_start().len());
        if indent == 0 {
            in_sources = trimmed == "sources:" || trimmed.starts_with("sources: ");
            continue;
        }
        if !in_sources {
            continue;
        }
        let body = trimmed.trim_start();
        let candidate = body
            .strip_prefix("- id:")
            .or_else(|| body.strip_prefix("id:"));
        if let Some(raw_id) = candidate {
            let clean = raw_id.trim().trim_matches('"').trim_matches('\'').trim();
            if !clean.is_empty() {
                ids.insert(clean.to_owned());
            }
        }
    }
    ids
}

fn extract_footnote_refs_naive(body: &str) -> BTreeSet<String> {
    let mut labels = BTreeSet::new();
    let mut in_fence = false;
    for line in body.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        // Skip footnote definition lines (`[^label]: ...`).
        if trimmed.starts_with("[^")
            && let Some(close) = trimmed.find("]:")
            && close > 2
        {
            continue;
        }
        scan_line_footnote_refs(line, &mut labels);
    }
    labels
}

fn scan_line_footnote_refs(line: &str, out: &mut BTreeSet<String>) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut in_code = false;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            in_code = !in_code;
            i = i.saturating_add(1);
            continue;
        }
        if !in_code && bytes[i] == b'[' && bytes.get(i.saturating_add(1)) == Some(&b'^') {
            let start = i.saturating_add(2);
            let mut end = start;
            while end < bytes.len() && bytes[end] != b']' && !bytes[end].is_ascii_whitespace() {
                end = end.saturating_add(1);
            }
            if end > start
                && bytes.get(end) == Some(&b']')
                && bytes.get(end.saturating_add(1)) != Some(&b':')
            {
                out.insert(line[start..end].to_owned());
                i = end.saturating_add(1);
                continue;
            }
        }
        i = i.saturating_add(1);
    }
}
