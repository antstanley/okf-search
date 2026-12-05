//! Unicode-aware prose/identifier analyzer (`ANALYZER_VERSION = 1`).
//!
//! Produces two complementary token streams:
//! - **Split terms:** splits `camelCase`, `HTTPServer`, `snake_case`, and non-alphanumeric
//!   separators into Unicode-lowercased alphanumeric tokens.
//! - **Whole lexemes (`identifiers`):** splits on Unicode whitespace and ASCII punctuation
//!   other than `_`, preserving original Unicode spelling and combining sequences.

/// Small English stopword list removed only from multiword `auto`/`terms` queries.
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "has", "have", "in", "is",
    "it", "of", "on", "or", "that", "the", "to", "was", "were", "will", "with",
];

/// Analyzed token paired with its exact half-open UTF-8 byte span and zero-based ordinal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSpan {
    /// Analyzed token text.
    pub text: String,
    /// Inclusive UTF-8 start byte offset in the input string.
    pub byte_start: usize,
    /// Exclusive UTF-8 end byte offset in the input string.
    pub byte_end: usize,
    /// Zero-based sequential token position.
    pub position: u32,
}

/// Returns `true` if `term` (already lowercased) belongs to the compact English stopword list.
#[must_use]
pub fn is_stopword(term: &str) -> bool {
    assert!(STOPWORDS.windows(2).all(|w| w[0] < w[1]));
    let found = STOPWORDS.binary_search(&term).is_ok();
    assert!(!(found && term.is_empty()));
    found
}

/// Tokenizes `text` into Unicode-lowercased split terms (`camelCase`, `HTTPServer`, `snake_case`).
#[must_use]
pub fn tokenize_split(text: &str) -> Vec<TokenSpan> {
    let mut tokens = Vec::new();
    let mut pos: u32 = 0;
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut idx: usize = 0;

    while idx < chars.len() {
        if !chars[idx].1.is_alphanumeric() {
            idx = idx.saturating_add(1);
            continue;
        }
        let start_idx = idx;
        while idx < chars.len() && chars[idx].1.is_alphanumeric() {
            idx = idx.saturating_add(1);
        }
        emit_camel_segments(text, &chars[start_idx..idx], &mut tokens, &mut pos);
    }
    assert!(tokens.len() <= text.len());
    assert!(tokens.iter().all(|t| t.byte_start < t.byte_end));
    tokens
}

/// Tokenizes a query under `AnalysisMode::Split`, removing stopwords only from multiword queries
/// while keeping at least one term if every token was a stopword.
#[must_use]
pub fn analyze_query_split(query: &str) -> Vec<String> {
    let raw: Vec<String> = tokenize_split(query).into_iter().map(|t| t.text).collect();
    if raw.len() <= 1 {
        assert!(raw.len() <= 1);
        return raw;
    }
    let filtered: Vec<String> = raw
        .iter()
        .filter(|term| !is_stopword(term))
        .cloned()
        .collect();
    let out = if filtered.is_empty() { raw } else { filtered };
    assert_ne!(out.len(), 0);
    assert!(out.iter().all(|t| !t.is_empty()));
    out
}

/// Tokenizes `text` into whole lexemes (`identifiers`), splitting on Unicode whitespace and ASCII
/// punctuation other than `_`, preserving original Unicode spelling and combining sequences.
#[must_use]
pub fn tokenize_identifiers(text: &str) -> Vec<TokenSpan> {
    let mut tokens = Vec::new();
    let mut pos: u32 = 0;
    let mut seg_start: Option<usize> = None;

    for (byte_idx, ch) in text.char_indices() {
        if is_identifier_delimiter(ch) {
            if let Some(start) = seg_start.take() {
                push_identifier(text, start, byte_idx, &mut tokens, &mut pos);
            }
        } else if seg_start.is_none() {
            seg_start = Some(byte_idx);
        }
    }
    if let Some(start) = seg_start {
        push_identifier(text, start, text.len(), &mut tokens, &mut pos);
    }
    assert!(tokens.len() <= text.len());
    assert!(tokens.iter().all(|t| t.byte_start < t.byte_end));
    tokens
}

/// Normalizes a `CommonMark` link reference label (trim, collapse internal whitespace, lowercase).
#[must_use]
pub fn normalize_reference_label(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_ws = false;
    for ch in raw.trim().chars() {
        if ch.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            in_ws = false;
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        }
    }
    assert!(!out.starts_with(' '));
    assert!(!out.ends_with(' '));
    out
}

fn emit_camel_segments(
    source: &str,
    run: &[(usize, char)],
    out: &mut Vec<TokenSpan>,
    pos: &mut u32,
) {
    assert_ne!(run.len(), 0);
    let mut seg_start: usize = 0;
    let mut i: usize = 1;
    while i < run.len() {
        let prev = run[i.saturating_sub(1)].1;
        let curr = run[i].1;
        let next = run.get(i.saturating_add(1)).map(|&(_, c)| c);
        let boundary = is_camel_boundary(prev, curr, next);
        if boundary {
            push_split_segment(source, run, seg_start, i, out, pos);
            seg_start = i;
        }
        i = i.saturating_add(1);
    }
    push_split_segment(source, run, seg_start, run.len(), out, pos);
    assert_ne!(out.len(), 0);
}

fn is_camel_boundary(prev: char, curr: char, next: Option<char>) -> bool {
    let lower_to_upper = prev.is_lowercase() && curr.is_uppercase();
    let acronym_end =
        prev.is_uppercase() && curr.is_uppercase() && next.is_some_and(char::is_lowercase);
    let alpha_digit_flip =
        (prev.is_alphabetic() && curr.is_numeric()) || (prev.is_numeric() && curr.is_alphabetic());
    lower_to_upper || acronym_end || alpha_digit_flip
}

fn push_split_segment(
    source: &str,
    run: &[(usize, char)],
    seg_start: usize,
    seg_end: usize,
    out: &mut Vec<TokenSpan>,
    pos: &mut u32,
) {
    assert!(seg_start < seg_end);
    assert!(seg_end <= run.len());
    let byte_start = run[seg_start].0;
    let last = run[seg_end.saturating_sub(1)];
    let byte_end = last.0.saturating_add(last.1.len_utf8());
    let slice = &source[byte_start..byte_end];
    let lowered = slice.to_lowercase();
    if !lowered.is_empty() {
        out.push(TokenSpan {
            text: lowered,
            byte_start,
            byte_end,
            position: *pos,
        });
        *pos = pos.saturating_add(1);
    }
}

fn is_identifier_delimiter(ch: char) -> bool {
    if ch.is_whitespace() {
        return true;
    }
    ch.is_ascii_punctuation() && ch != '_'
}

fn push_identifier(
    source: &str,
    byte_start: usize,
    byte_end: usize,
    out: &mut Vec<TokenSpan>,
    pos: &mut u32,
) {
    assert!(byte_start <= byte_end);
    assert!(byte_end <= source.len());
    if byte_start < byte_end {
        out.push(TokenSpan {
            text: source[byte_start..byte_end].to_owned(),
            byte_start,
            byte_end,
            position: *pos,
        });
        *pos = pos.saturating_add(1);
    }
}
