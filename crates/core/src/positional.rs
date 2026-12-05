//! Ordered `phrase`, unordered `near`, and full-document raw-byte `literal` verifiers
//! executing over hash-verified captured source bytes.

use std::collections::BTreeMap;

use okf_search_types::{SourceSpan, TruncationKind, limits};

use crate::analyzer::{TokenSpan, tokenize_identifiers};
use crate::ports::WorkBudget;

/// Verified byte/line witness produced by `phrase`, `near`, or `literal` matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionalWitness {
    /// Exact half-open byte and inclusive line span of the matched witness.
    pub span: SourceSpan,
}

/// Verifies ordered whole-lexeme phrase occurrences with at most `phrase_gap` intervening tokens
/// between each consecutive query lexeme. Preserves stopwords and repeated positions.
pub fn find_phrase_witnesses(
    text: &str,
    query_lexemes: &[String],
    phrase_gap: u32,
    witnesses_so_far: &mut u32,
    budget: &mut WorkBudget,
) -> Vec<PositionalWitness> {
    assert!(phrase_gap <= limits::PHRASE_GAP_MAX);
    if query_lexemes.is_empty() || text.is_empty() {
        return Vec::new();
    }
    if !consume_positional_bytes(text.len(), budget) {
        return Vec::new();
    }
    let tokens = tokenize_identifiers(text);
    if tokens.is_empty() {
        return Vec::new();
    }
    let line_starts = compute_line_starts(text);
    let mut out = Vec::new();
    let max_step = usize::try_from(phrase_gap)
        .unwrap_or(usize::MAX)
        .saturating_add(1);

    for start_i in 0..tokens.len() {
        if !consume_positional_token(budget) {
            break;
        }
        if tokens[start_i].text != query_lexemes[0] {
            continue;
        }
        if let Some(end_i) = match_phrase_from(&tokens, start_i, query_lexemes, max_step, budget) {
            if *witnesses_so_far >= budget.limits.positional_witnesses_max {
                budget.record_truncation(
                    TruncationKind::PositionalWitnesses,
                    u64::from(budget.limits.positional_witnesses_max),
                    Some(1),
                    "positional witness cap reached",
                );
                break;
            }
            if let Some(span) = span_for_tokens(&tokens[start_i], &tokens[end_i], &line_starts) {
                out.push(PositionalWitness { span });
                *witnesses_so_far = witnesses_so_far.saturating_add(1);
            }
        }
    }
    assert!(
        out.len() <= usize::try_from(budget.limits.positional_witnesses_max).unwrap_or(usize::MAX)
    );
    out
}

/// Verifies unordered whole-lexeme `near` matches where every distinct query lexeme appears within
/// an inclusive window of `near_window` tokens.
pub fn find_near_witnesses(
    text: &str,
    query_lexemes: &[String],
    near_window: u32,
    witnesses_so_far: &mut u32,
    budget: &mut WorkBudget,
) -> Vec<PositionalWitness> {
    assert!(near_window >= 1);
    assert!(near_window <= limits::NEAR_WINDOW_MAX);
    if query_lexemes.is_empty() || text.is_empty() {
        return Vec::new();
    }
    if !consume_positional_bytes(text.len(), budget) {
        return Vec::new();
    }
    let tokens = tokenize_identifiers(text);
    if tokens.is_empty() {
        return Vec::new();
    }

    let mut required_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for lex in query_lexemes {
        let entry = required_counts.entry(lex.as_str()).or_insert(0);
        *entry = entry.saturating_add(1);
    }
    let window_span = usize::try_from(near_window).unwrap_or(usize::MAX);
    let line_starts = compute_line_starts(text);
    let mut out = Vec::new();
    let mut left: usize = 0;
    let mut satisfied: usize = 0;
    let mut have: BTreeMap<&str, usize> = BTreeMap::new();

    for right in 0..tokens.len() {
        if !consume_positional_token(budget) {
            break;
        }
        let r_text = tokens[right].text.as_str();
        if let Some(&need) = required_counts.get(r_text) {
            let count = have.entry(r_text).or_insert(0);
            *count = count.saturating_add(1);
            if *count == need {
                satisfied = satisfied.saturating_add(1);
            }
        }
        while right.saturating_sub(left).saturating_add(1) > window_span {
            let l_text = tokens[left].text.as_str();
            if let Some(&need) = required_counts.get(l_text)
                && let Some(count) = have.get_mut(l_text)
            {
                if *count == need {
                    satisfied = satisfied.saturating_sub(1);
                }
                *count = count.saturating_sub(1);
            }
            left = left.saturating_add(1);
        }
        if satisfied == required_counts.len() {
            // Shrink left edge to tightest window still containing every required lexeme.
            while left < right {
                let l_text = tokens[left].text.as_str();
                match required_counts.get(l_text) {
                    None => left = left.saturating_add(1),
                    Some(&need) if have.get(l_text).copied().unwrap_or(0) > need => {
                        if let Some(c) = have.get_mut(l_text) {
                            *c = c.saturating_sub(1);
                        }
                        left = left.saturating_add(1);
                    }
                    _ => break,
                }
            }
            if *witnesses_so_far >= budget.limits.positional_witnesses_max {
                budget.record_truncation(
                    TruncationKind::PositionalWitnesses,
                    u64::from(budget.limits.positional_witnesses_max),
                    Some(1),
                    "positional witness cap reached",
                );
                break;
            }
            if let Some(span) = span_for_tokens(&tokens[left], &tokens[right], &line_starts) {
                let duplicate_start = out.last().is_some_and(|prev: &PositionalWitness| {
                    prev.span.byte_start == span.byte_start
                });
                if !duplicate_start {
                    out.push(PositionalWitness { span });
                    *witnesses_so_far = witnesses_so_far.saturating_add(1);
                }
            }
        }
    }
    out
}

/// Scans complete raw document UTF-8 bytes (including YAML frontmatter) for exact literal matches.
pub fn find_literal_witnesses(
    text: &str,
    needle: &str,
    ignore_case: bool,
    witnesses_so_far: &mut u32,
    budget: &mut WorkBudget,
) -> Vec<PositionalWitness> {
    assert_ne!(needle, "");
    if text.is_empty() {
        return Vec::new();
    }
    if !consume_positional_bytes(text.len(), budget) {
        return Vec::new();
    }
    let line_starts = compute_line_starts(text);
    let mut out = Vec::new();

    if !ignore_case {
        let mut offset: usize = 0;
        while offset < text.len() {
            let Some(rel) = text[offset..].find(needle) else {
                break;
            };
            let byte_start = offset.saturating_add(rel);
            let byte_end = byte_start.saturating_add(needle.len());
            if !push_literal_hit(
                byte_start,
                byte_end,
                &line_starts,
                witnesses_so_far,
                budget,
                &mut out,
            ) {
                break;
            }
            offset = byte_end;
        }
        return out;
    }

    // Unicode-safe case-insensitive scan preserving exact byte offsets in `text`.
    let folded_needle = needle.to_lowercase();
    let needle_chars: Vec<char> = folded_needle.chars().collect();
    if needle_chars.is_empty() {
        return Vec::new();
    }
    let char_starts: Vec<(usize, char)> = text.char_indices().collect();
    let mut idx: usize = 0;
    while idx < char_starts.len() {
        if let Some(byte_end) = match_folded_at(text, &char_starts, idx, &needle_chars) {
            let byte_start = char_starts[idx].0;
            if !push_literal_hit(
                byte_start,
                byte_end,
                &line_starts,
                witnesses_so_far,
                budget,
                &mut out,
            ) {
                break;
            }
            while idx < char_starts.len() && char_starts[idx].0 < byte_end {
                idx = idx.saturating_add(1);
            }
        } else {
            idx = idx.saturating_add(1);
        }
    }
    out
}

fn match_phrase_from(
    tokens: &[TokenSpan],
    start_i: usize,
    query_lexemes: &[String],
    max_step: usize,
    budget: &mut WorkBudget,
) -> Option<usize> {
    let mut prev_i = start_i;
    for target in &query_lexemes[1..] {
        let search_start = prev_i.saturating_add(1);
        let search_end = prev_i
            .saturating_add(max_step)
            .min(tokens.len().saturating_sub(1));
        if search_start > search_end {
            return None;
        }
        let mut found = None;
        for (offset, tok) in tokens[search_start..=search_end].iter().enumerate() {
            if !consume_positional_token(budget) {
                return None;
            }
            if tok.text == *target {
                found = Some(search_start.saturating_add(offset));
                break;
            }
        }
        prev_i = found?;
    }
    assert!(prev_i >= start_i);
    Some(prev_i)
}

fn match_folded_at(
    text: &str,
    char_starts: &[(usize, char)],
    start_idx: usize,
    needle_chars: &[char],
) -> Option<usize> {
    let mut n_pos: usize = 0;
    let mut c_idx = start_idx;
    while n_pos < needle_chars.len() {
        let &(b_idx, ch) = char_starts.get(c_idx)?;
        for lower in ch.to_lowercase() {
            if n_pos >= needle_chars.len() || lower != needle_chars[n_pos] {
                return None;
            }
            n_pos = n_pos.saturating_add(1);
        }
        c_idx = c_idx.saturating_add(1);
        if n_pos == needle_chars.len() {
            let end_byte = b_idx.saturating_add(ch.len_utf8());
            assert!(end_byte <= text.len());
            return Some(end_byte);
        }
    }
    None
}

fn push_literal_hit(
    byte_start: usize,
    byte_end: usize,
    line_starts: &[usize],
    witnesses_so_far: &mut u32,
    budget: &mut WorkBudget,
    out: &mut Vec<PositionalWitness>,
) -> bool {
    if *witnesses_so_far >= budget.limits.positional_witnesses_max {
        budget.record_truncation(
            TruncationKind::PositionalWitnesses,
            u64::from(budget.limits.positional_witnesses_max),
            Some(1),
            "positional witness cap reached",
        );
        return false;
    }
    let start_line = line_for_offset(line_starts, byte_start);
    let end_line = line_for_offset(line_starts, byte_end.saturating_sub(1).max(byte_start));
    if let Ok(span) = SourceSpan::new(
        u64::try_from(byte_start).unwrap_or(u64::MAX),
        u64::try_from(byte_end).unwrap_or(u64::MAX),
        start_line,
        end_line,
    ) {
        out.push(PositionalWitness { span });
        *witnesses_so_far = witnesses_so_far.saturating_add(1);
    }
    true
}

fn consume_positional_bytes(len: usize, budget: &mut WorkBudget) -> bool {
    let add = u64::try_from(len).unwrap_or(u64::MAX);
    let next = budget.positional_bytes.saturating_add(add);
    if next > budget.limits.positional_bytes_max {
        budget.record_truncation(
            TruncationKind::PositionalBytes,
            budget.limits.positional_bytes_max,
            Some(1),
            "positional byte scan budget exceeded",
        );
        return false;
    }
    budget.positional_bytes = next;
    true
}

fn consume_positional_token(budget: &mut WorkBudget) -> bool {
    if budget.positional_tokens >= budget.limits.positional_tokens_max {
        budget.record_truncation(
            TruncationKind::PositionalTokens,
            budget.limits.positional_tokens_max,
            Some(1),
            "positional token comparison budget exceeded",
        );
        return false;
    }
    budget.positional_tokens = budget.positional_tokens.saturating_add(1);
    true
}

fn span_for_tokens(
    first: &TokenSpan,
    last: &TokenSpan,
    line_starts: &[usize],
) -> Option<SourceSpan> {
    let start_line = line_for_offset(line_starts, first.byte_start);
    let end_line = line_for_offset(
        line_starts,
        last.byte_end.saturating_sub(1).max(first.byte_start),
    );
    SourceSpan::new(
        u64::try_from(first.byte_start).unwrap_or(u64::MAX),
        u64::try_from(last.byte_end).unwrap_or(u64::MAX),
        start_line,
        end_line,
    )
    .ok()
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

fn line_for_offset(line_starts: &[usize], offset: usize) -> u32 {
    let idx = line_starts.partition_point(|&start| start <= offset);
    u32::try_from(idx.max(1)).unwrap_or(u32::MAX)
}
