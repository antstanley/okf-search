//! Exact compact-JSON payload fitting (`<= RESPONSE_BYTES_MAX`) and reference-preserving
//! pruning of shared `source_identities` and `sources_table` entries without renumbering.

use std::collections::BTreeSet;

use okf_search_types::{
    DiagnosticsResult, Excerpt, ExcerptRole, LookupResult, ReadResult, RelationsResult,
    ResultContext, SearchItem, SearchResult, Truncation, TruncationKind, limits,
};
use serde::Serialize;

use crate::error::CoreError;

/// Measures exact compact UTF-8 JSON byte length (`serde_json::to_vec`).
pub fn serialized_json_bytes<T: Serialize>(value: &T) -> Result<u64, CoreError> {
    let encoded = serde_json::to_vec(value).map_err(|err| CoreError::InvalidRequest {
        message: format!("failed to serialize response payload: {err}"),
    })?;
    Ok(u64::try_from(encoded.len()).unwrap_or(u64::MAX))
}

/// Fits a `SearchResult` strictly within `max_bytes` (`<= RESPONSE_BYTES_MAX`), dropping in strict
/// reverse priority while pruning unreferenced shared table entries without renumbering keys.
pub fn fit_search_result(result: &mut SearchResult, max_bytes: u64) -> Result<(), CoreError> {
    assert!(max_bytes >= limits::RESPONSE_BYTES_MIN);
    assert!(max_bytes <= limits::RESPONSE_BYTES_MAX);
    prune_context_tables(&mut result.context, &result.items, &[]);
    if serialized_json_bytes(result)? <= max_bytes {
        return Ok(());
    }

    // 1. Drop optional relation enrichment (edges + connected == true items).
    if !result.edges.is_empty() || result.items.iter().any(|i| i.connected) {
        result.edges.clear();
        result.items.retain(|i| !i.connected);
        add_bytes_truncation(&mut result.truncations, max_bytes);
        prune_context_tables(&mut result.context, &result.items, &[]);
        if serialized_json_bytes(result)? <= max_bytes {
            return Ok(());
        }
    }

    // 2. Drop complementary and navigation excerpts from tail items upward.
    while drop_one_non_primary_excerpt(&mut result.items) {
        add_bytes_truncation(&mut result.truncations, max_bytes);
        prune_context_tables(&mut result.context, &result.items, &[]);
        if serialized_json_bytes(result)? <= max_bytes {
            return Ok(());
        }
    }

    // 3. Drop primary excerpts from tail items upward (never detaching sources of retained claims).
    while drop_one_primary_excerpt(&mut result.items) {
        add_bytes_truncation(&mut result.truncations, max_bytes);
        prune_context_tables(&mut result.context, &result.items, &[]);
        if serialized_json_bytes(result)? <= max_bytes {
            return Ok(());
        }
    }

    // 4. Drop tail items while preserving at least mandatory envelope metadata.
    while !result.items.is_empty() {
        result.items.pop();
        add_bytes_truncation(&mut result.truncations, max_bytes);
        prune_context_tables(&mut result.context, &result.items, &[]);
        if serialized_json_bytes(result)? <= max_bytes {
            return Ok(());
        }
    }

    // 5. Try dropping optional explain plan if envelope is still over ceiling.
    if result.plan.is_some() {
        result.plan = None;
        add_bytes_truncation(&mut result.truncations, max_bytes);
        if serialized_json_bytes(result)? <= max_bytes {
            return Ok(());
        }
    }

    Err(CoreError::ResultBudgetExceeded {
        message: format!("mandatory response envelope exceeds configured max_bytes ({max_bytes})"),
    })
}

/// Fits a `LookupResult` strictly within `max_bytes`.
pub fn fit_lookup_result(result: &mut LookupResult, max_bytes: u64) -> Result<(), CoreError> {
    assert!(max_bytes >= limits::RESPONSE_BYTES_MIN);
    assert!(max_bytes <= limits::RESPONSE_BYTES_MAX);
    prune_context_tables(&mut result.context, &result.items, &[]);
    while serialized_json_bytes(result)? > max_bytes {
        if drop_one_non_primary_excerpt(&mut result.items)
            || drop_one_primary_excerpt(&mut result.items)
        {
            add_bytes_truncation(&mut result.truncations, max_bytes);
            prune_context_tables(&mut result.context, &result.items, &[]);
            continue;
        }
        if result.items.pop().is_some() {
            add_bytes_truncation(&mut result.truncations, max_bytes);
            prune_context_tables(&mut result.context, &result.items, &[]);
            continue;
        }
        return Err(CoreError::ResultBudgetExceeded {
            message: format!("lookup envelope exceeds max_bytes ({max_bytes})"),
        });
    }
    Ok(())
}

/// Fits a `RelationsResult` strictly within `max_bytes`.
pub fn fit_relations_result(result: &mut RelationsResult, max_bytes: u64) -> Result<(), CoreError> {
    assert!(max_bytes >= limits::RESPONSE_BYTES_MIN);
    assert!(max_bytes <= limits::RESPONSE_BYTES_MAX);
    prune_context_tables(&mut result.context, &result.nodes, &[]);
    while serialized_json_bytes(result)? > max_bytes {
        if !result.occurrences.is_empty() {
            let half = result.occurrences.len().checked_div(2).unwrap_or(0);
            result.occurrences.truncate(half);
            add_bytes_truncation(&mut result.truncations, max_bytes);
            continue;
        }
        if result.edges.pop().is_some() {
            add_bytes_truncation(&mut result.truncations, max_bytes);
            continue;
        }
        if result.nodes.pop().is_some() {
            add_bytes_truncation(&mut result.truncations, max_bytes);
            prune_context_tables(&mut result.context, &result.nodes, &[]);
            continue;
        }
        return Err(CoreError::ResultBudgetExceeded {
            message: format!("relations envelope exceeds max_bytes ({max_bytes})"),
        });
    }
    Ok(())
}

/// Fits a `ReadResult` strictly within `max_bytes`, shrinking excerpt lines or shedding
/// unattachable source declarations with `attribution_complete = false` if needed.
pub fn fit_read_result(result: &mut ReadResult, max_bytes: u64) -> Result<(), CoreError> {
    assert!(max_bytes >= limits::RESPONSE_BYTES_MIN);
    assert!(max_bytes <= limits::RESPONSE_BYTES_MAX);
    prune_context_tables(&mut result.context, &[], &result.excerpts);
    if serialized_json_bytes(result)? <= max_bytes {
        return Ok(());
    }

    // First trim excess excerpt bytes on UTF-8 boundaries, then shed source_table if necessary.
    for idx in (0..result.excerpts.len()).rev() {
        while serialized_json_bytes(result)? > max_bytes && result.excerpts[idx].text.len() > 64 {
            let half = result.excerpts[idx].text.len().checked_div(2).unwrap_or(0);
            let new_len = floor_char_boundary(&result.excerpts[idx].text, half);
            result.excerpts[idx].text.truncate(new_len);
            let truncated_len = u64::try_from(result.excerpts[idx].text.len()).unwrap_or(u64::MAX);
            result.excerpts[idx].span.byte_end = result.excerpts[idx]
                .span
                .byte_start
                .saturating_add(truncated_len);
            let extra_lines = u32::try_from(
                result.excerpts[idx]
                    .text
                    .trim_end_matches('\n')
                    .bytes()
                    .filter(|&b| b == b'\n')
                    .count(),
            )
            .unwrap_or(u32::MAX);
            result.excerpts[idx].span.end_line = result.excerpts[idx]
                .span
                .start_line
                .saturating_add(extra_lines);
            add_bytes_truncation(&mut result.truncations, max_bytes);
        }
        if serialized_json_bytes(result)? <= max_bytes {
            return Ok(());
        }
        if !result.excerpts[idx].source_refs.is_empty() {
            result.excerpts[idx].source_refs.clear();
            result.excerpts[idx].attribution_complete = false;
            add_bytes_truncation(&mut result.truncations, max_bytes);
            prune_context_tables(&mut result.context, &[], &result.excerpts);
            if serialized_json_bytes(result)? <= max_bytes {
                return Ok(());
            }
        }
    }

    while !result.excerpts.is_empty() {
        result.excerpts.pop();
        add_bytes_truncation(&mut result.truncations, max_bytes);
        prune_context_tables(&mut result.context, &[], &result.excerpts);
        if serialized_json_bytes(result)? <= max_bytes {
            return Ok(());
        }
    }

    Err(CoreError::ResultBudgetExceeded {
        message: format!("read envelope exceeds max_bytes ({max_bytes})"),
    })
}

/// Fits a `DiagnosticsResult` strictly within `max_bytes`.
pub fn fit_diagnostics_result(
    result: &mut DiagnosticsResult,
    max_bytes: u64,
) -> Result<(), CoreError> {
    assert!(max_bytes >= limits::RESPONSE_BYTES_MIN);
    assert!(max_bytes <= limits::RESPONSE_BYTES_MAX);
    while serialized_json_bytes(result)? > max_bytes {
        if result.diagnostics.pop().is_some() {
            add_bytes_truncation(&mut result.truncations, max_bytes);
            continue;
        }
        return Err(CoreError::ResultBudgetExceeded {
            message: format!("diagnostics envelope exceeds max_bytes ({max_bytes})"),
        });
    }
    Ok(())
}

/// Prunes unreferenced entries in `context.source_identities` and `context.sources_table`
/// while strictly preserving surviving local keys (`s1`, `s2`, ...) without renumbering.
pub fn prune_context_tables(
    context: &mut ResultContext,
    items: &[SearchItem],
    standalone_excerpts: &[Excerpt],
) {
    let mut used_source_keys = BTreeSet::new();
    let mut used_doc_keys = BTreeSet::new();

    for item in items {
        used_doc_keys.insert(format!("{}:{}", item.bundle_key, item.relative_path));
        for ex in &item.excerpts {
            used_doc_keys.insert(format!("{}:{}", ex.bundle_key, ex.relative_path));
            for sr in &ex.source_refs {
                used_source_keys.insert(sr.clone());
            }
        }
    }
    for ex in standalone_excerpts {
        used_doc_keys.insert(format!("{}:{}", ex.bundle_key, ex.relative_path));
        for sr in &ex.source_refs {
            used_source_keys.insert(sr.clone());
        }
    }
    // Always preserve mismatch identities so callers see honest staleness provenance.
    context.source_identities.retain(|k, id| {
        used_doc_keys.contains(k)
            || id.verification == okf_search_types::SourceVerification::Mismatch
    });
    context
        .sources_table
        .retain(|k, _| used_source_keys.contains(k));
    assert!(context.sources_table.len() <= used_source_keys.len());
}

fn drop_one_non_primary_excerpt(items: &mut [SearchItem]) -> bool {
    for item in items.iter_mut().rev() {
        if let Some(pos) = item
            .excerpts
            .iter()
            .rposition(|e| e.role != ExcerptRole::Primary)
        {
            item.excerpts.remove(pos);
            item.omitted_regions = item.omitted_regions.saturating_add(1);
            return true;
        }
    }
    false
}

fn drop_one_primary_excerpt(items: &mut [SearchItem]) -> bool {
    for item in items.iter_mut().rev() {
        if !item.excerpts.is_empty() {
            item.excerpts.pop();
            item.omitted_regions = item.omitted_regions.saturating_add(1);
            return true;
        }
    }
    false
}

fn add_bytes_truncation(truncations: &mut Vec<Truncation>, max_bytes: u64) {
    if let Some(existing) = truncations
        .iter_mut()
        .find(|t| t.kind == TruncationKind::Bytes)
    {
        existing.omitted = Some(existing.omitted.unwrap_or(0).saturating_add(1));
    } else {
        truncations.push(Truncation::new(
            TruncationKind::Bytes,
            max_bytes,
            Some(1),
            "response trimmed to fit serialized byte budget",
        ));
    }
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx = idx.saturating_sub(1);
    }
    assert!(s.is_char_boundary(idx));
    idx
}
