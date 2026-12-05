//! Pure-Rust OKF-YAML frontmatter scanner implementing the normative subset defined in
//! `02-okf-parsing-and-resolution.md` and `tree-sitter-okf`'s `docs/okf-yaml.md`.
//!
//! Enforces strict depth (`FRONTMATTER_DEPTH_MAX`), value-node (`FRONTMATTER_VALUES_MAX`), and
//! alias-expansion (`FRONTMATTER_ALIAS_EXPANSIONS_MAX`) bounds without panicking on untrusted input.

use std::collections::BTreeMap;

use okf_search_core::ParseLimits;
use okf_search_types::{
    Diagnostic, DiagnosticSeverity, DuplicateKeyRecord, Frontmatter, MetadataMapEntry,
    MetadataValue, SourceSpan,
};

use crate::diagnostics::push_diag;
use crate::line_index::LineIndex;

/// Output of scanning the opening frontmatter block (if present).
#[derive(Debug, Clone)]
pub struct FrontmatterScan {
    /// Parsed `Frontmatter` record when an opening `---` delimiter was present at byte 0.
    pub frontmatter: Option<Frontmatter>,
    /// Byte offset where the Markdown body starts (`0` when no frontmatter; `text.len()` when unclosed).
    pub body_byte_start: usize,
}

#[derive(Debug, Clone)]
struct FmLine<'a> {
    raw: &'a str,
    byte_start: usize,
    byte_end: usize,
    indent: usize,
    content_offset: usize,
}

struct ParserState<'a> {
    lines: Vec<FmLine<'a>>,
    cursor: usize,
    line_index: &'a LineIndex,
    limits: ParseLimits,
    anchors: BTreeMap<String, MetadataValue>,
    alias_expansions: usize,
    value_nodes: usize,
    has_unsupported: bool,
    partial_coverage: bool,
    duplicate_keys: Vec<DuplicateKeyRecord>,
    diagnostics: Vec<Diagnostic>,
}

/// Scans an optional OKF-YAML frontmatter block at byte 0 (after optional UTF-8 BOM).
#[must_use]
pub fn scan_frontmatter(
    text: &str,
    line_index: &LineIndex,
    limits: ParseLimits,
    diagnostics: &mut Vec<Diagnostic>,
) -> FrontmatterScan {
    let bom_len = if text.starts_with('\u{FEFF}') { 3 } else { 0 };
    let after_bom = &text[bom_len..];
    let Some(first_line_end_rel) = find_opening_delimiter(after_bom) else {
        assert!(bom_len <= 3);
        return FrontmatterScan {
            frontmatter: None,
            body_byte_start: 0,
        };
    };

    let content_start = bom_len.saturating_add(first_line_end_rel);
    let (fm_lines, closed, fm_end, body_start) = collect_frontmatter_lines(text, content_start);

    if !closed {
        push_diag(
            diagnostics,
            limits.diagnostics_per_document_max,
            "frontmatter-unterminated",
            DiagnosticSeverity::Error,
            Some(line_index.span(bom_len, fm_end)),
            "frontmatter opening '---' has no closing column-0 '---' delimiter",
        );
    }

    let mut state = ParserState {
        lines: fm_lines,
        cursor: 0,
        line_index,
        limits,
        anchors: BTreeMap::new(),
        alias_expansions: 0,
        value_nodes: 0,
        has_unsupported: false,
        partial_coverage: false,
        duplicate_keys: Vec::new(),
        diagnostics: Vec::new(),
    };

    let raw_fields = parse_root_mapping(&mut state);
    for d in state.diagnostics {
        push_diag(
            diagnostics,
            limits.diagnostics_per_document_max,
            &d.code,
            d.severity,
            d.span,
            d.message,
        );
    }
    if state.has_unsupported {
        push_diag(
            diagnostics,
            limits.diagnostics_per_document_max,
            "frontmatter-outside-subset",
            DiagnosticSeverity::Warning,
            Some(line_index.span(bom_len, fm_end)),
            "frontmatter contains YAML construct outside the OKF-YAML subset",
        );
    }

    let fm_span = line_index.span(bom_len, fm_end);
    assert!(body_start <= text.len());
    FrontmatterScan {
        frontmatter: Some(Frontmatter {
            present: true,
            closed,
            has_unsupported: state.has_unsupported,
            partial_coverage: state.partial_coverage,
            span: Some(fm_span),
            raw_fields,
            duplicate_keys: state.duplicate_keys,
        }),
        body_byte_start: body_start,
    }
}

fn find_opening_delimiter(s: &str) -> Option<usize> {
    if s.starts_with("---\r\n") {
        Some(5)
    } else if s.starts_with("---\n") {
        Some(4)
    } else if s == "---" {
        Some(3)
    } else {
        None
    }
}

fn collect_frontmatter_lines(text: &str, start: usize) -> (Vec<FmLine<'_>>, bool, usize, usize) {
    let mut lines = Vec::new();
    let mut offset = start;
    let bytes = text.as_bytes();

    while offset < bytes.len() {
        let line_start = offset;
        let mut nl = offset;
        while nl < bytes.len() && bytes[nl] != b'\n' {
            nl = nl.saturating_add(1);
        }
        let line_end_no_nl = if nl > line_start && bytes[nl.saturating_sub(1)] == b'\r' {
            nl.saturating_sub(1)
        } else {
            nl
        };
        let next_offset = if nl < bytes.len() {
            nl.saturating_add(1)
        } else {
            nl
        };
        let raw_line = &text[line_start..line_end_no_nl];

        // Column-0 `---` always closes frontmatter (lenient trailing text accepted per docs/okf-yaml.md).
        if is_closing_delimiter(raw_line) {
            assert!(next_offset <= text.len());
            return (lines, true, next_offset, next_offset);
        }

        let (indent, content_offset) = measure_indent(raw_line);
        lines.push(FmLine {
            raw: raw_line,
            byte_start: line_start,
            byte_end: line_end_no_nl,
            indent,
            content_offset,
        });
        offset = next_offset;
    }

    (lines, false, text.len(), text.len())
}

fn is_closing_delimiter(raw_line: &str) -> bool {
    if let Some(rest) = raw_line.strip_prefix("---") {
        rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')
    } else {
        false
    }
}

fn measure_indent(line: &str) -> (usize, usize) {
    let mut col: usize = 0;
    let mut idx: usize = 0;
    for b in line.bytes() {
        match b {
            b' ' => {
                col = col.saturating_add(1);
                idx = idx.saturating_add(1);
            }
            b'\t' => {
                // OKF-YAML tab stops advance to next multiple of 8.
                let rem = col.rem_euclid(8);
                col = col.saturating_add(8usize.saturating_sub(rem));
                idx = idx.saturating_add(1);
            }
            _ => break,
        }
    }
    (col, idx)
}

fn parse_root_mapping(state: &mut ParserState<'_>) -> BTreeMap<String, MetadataValue> {
    let mut raw_fields = BTreeMap::new();
    skip_trivia(state);
    if state.cursor >= state.lines.len() {
        return raw_fields;
    }
    let root_indent = state.lines[state.cursor].indent;
    let mut path = Vec::new();
    let entries = parse_block_mapping(state, root_indent, 0, &mut path);
    for entry in entries {
        raw_fields.insert(entry.key, entry.value);
    }
    // Consume any remaining unsupported trailing lines.
    skip_trivia(state);
    while state.cursor < state.lines.len() {
        state.mark_unsupported();
        state.cursor = state.cursor.saturating_add(1);
        skip_trivia(state);
    }
    raw_fields
}

fn parse_block_mapping(
    state: &mut ParserState<'_>,
    min_indent: usize,
    depth: usize,
    path: &mut Vec<String>,
) -> Vec<MetadataMapEntry> {
    let mut seen_key_spans: BTreeMap<String, Vec<SourceSpan>> = BTreeMap::new();
    let entries = parse_block_mapping_into(state, min_indent, depth, path, &mut seen_key_spans);
    record_duplicate_keys(state, path, seen_key_spans);
    entries
}

fn parse_block_mapping_into(
    state: &mut ParserState<'_>,
    min_indent: usize,
    depth: usize,
    path: &mut Vec<String>,
    seen_key_spans: &mut BTreeMap<String, Vec<SourceSpan>>,
) -> Vec<MetadataMapEntry> {
    if depth >= state.limits.frontmatter_depth_max {
        state.mark_unsupported();
        return Vec::new();
    }
    let mut entries: Vec<MetadataMapEntry> = Vec::new();
    let mut expected_indent: Option<usize> = None;

    while state.cursor < state.lines.len() {
        skip_trivia(state);
        if state.cursor >= state.lines.len() {
            break;
        }
        let line = state.lines[state.cursor].clone();
        if line.indent < min_indent {
            break;
        }
        let content = &line.raw[line.content_offset..];
        if let Some(exp) = expected_indent {
            if line.indent != exp {
                if line.indent < exp {
                    break;
                }
                state.mark_unsupported();
                state.cursor = state.cursor.saturating_add(1);
                continue;
            }
        } else {
            expected_indent = Some(line.indent);
        }

        // Check out-of-subset mapping keys: `? complex`, `: val`, `*alias: v`, `[a]: v`, `{a}: v`.
        if is_unsupported_mapping_line(content) {
            state.mark_unsupported();
            state.cursor = state.cursor.saturating_add(1);
            continue;
        }

        let Some((key_text, key_span, after_colon_rel)) = split_mapping_pair(
            content,
            line.byte_start.saturating_add(line.content_offset),
            state.line_index,
        ) else {
            state.mark_unsupported();
            state.cursor = state.cursor.saturating_add(1);
            continue;
        };

        let key_indent = line.indent;
        let rest = &content[after_colon_rel..];
        let rest_byte_start = line
            .byte_start
            .saturating_add(line.content_offset)
            .saturating_add(after_colon_rel);
        state.cursor = state.cursor.saturating_add(1);

        let within_budget = state.value_nodes < state.limits.frontmatter_values_max;
        path.push(key_text.clone());
        let value = parse_value_after_colon(
            state,
            rest,
            rest_byte_start,
            line.byte_end,
            key_indent,
            depth.saturating_add(1),
            path,
        );
        path.pop();

        seen_key_spans
            .entry(key_text.clone())
            .or_default()
            .push(key_span);
        if within_budget {
            entries.push(MetadataMapEntry {
                key: key_text,
                value,
            });
        } else {
            state.partial_coverage = true;
        }
    }

    entries
}

fn parse_block_sequence(
    state: &mut ParserState<'_>,
    seq_indent: usize,
    depth: usize,
    path: &mut Vec<String>,
) -> Vec<MetadataValue> {
    if depth >= state.limits.frontmatter_depth_max {
        state.mark_unsupported();
        return Vec::new();
    }
    let mut items = Vec::new();

    while state.cursor < state.lines.len() {
        skip_trivia(state);
        if state.cursor >= state.lines.len() {
            break;
        }
        let line = state.lines[state.cursor].clone();
        if line.indent < seq_indent {
            break;
        }
        if line.indent > seq_indent {
            state.mark_unsupported();
            state.cursor = state.cursor.saturating_add(1);
            continue;
        }
        let content = &line.raw[line.content_offset..];
        let Some(after_dash) = strip_sequence_dash(content) else {
            break;
        };
        let dash_offset = line.content_offset;
        let within_budget = state.value_nodes < state.limits.frontmatter_values_max;
        let item_idx = items.len();
        path.push(item_idx.to_string());
        let item_val = parse_sequence_item(
            state,
            &line,
            dash_offset,
            after_dash,
            seq_indent,
            depth.saturating_add(1),
            path,
        );
        path.pop();
        if within_budget {
            items.push(item_val);
        } else {
            state.partial_coverage = true;
        }
    }
    items
}

#[allow(clippy::too_many_arguments)] // Parses one `- ...` sequence item including compact `- key: val` mappings.
fn parse_sequence_item(
    state: &mut ParserState<'_>,
    line: &FmLine<'_>,
    dash_offset: usize,
    after_dash: &str,
    seq_indent: usize,
    depth: usize,
    path: &mut Vec<String>,
) -> MetadataValue {
    let trimmed_after = after_dash.trim_start_matches([' ', '\t']);
    let lead_ws = after_dash.len().saturating_sub(trimmed_after.len());
    let val_byte_start = line
        .byte_start
        .saturating_add(dash_offset)
        .saturating_add(1)
        .saturating_add(lead_ws);
    let mut item_col = seq_indent.saturating_add(1);
    for b in after_dash[..lead_ws].bytes() {
        if b == b'\t' {
            let rem = item_col.rem_euclid(8);
            item_col = item_col.saturating_add(8usize.saturating_sub(rem));
        } else {
            item_col = item_col.saturating_add(1);
        }
    }
    state.cursor = state.cursor.saturating_add(1);

    if trimmed_after.is_empty() || trimmed_after.starts_with('#') {
        skip_trivia(state);
        if let Some(next_line) = state.lines.get(state.cursor)
            && next_line.indent > seq_indent
        {
            return parse_nested_block(state, next_line.indent, depth, path);
        }
        return state.alloc_node(MetadataValue::Null {
            span: state.line_index.span(line.byte_start, line.byte_end),
        });
    }

    // Compact `- - nested` sequence item.
    if let Some(nested_after) = strip_sequence_dash(trimmed_after) {
        let mut inner = Vec::new();
        let nested_line = FmLine {
            raw: line.raw,
            byte_start: line.byte_start,
            byte_end: line.byte_end,
            indent: item_col,
            content_offset: dash_offset.saturating_add(1).saturating_add(lead_ws),
        };
        let v = parse_sequence_item(
            state,
            &nested_line,
            nested_line.content_offset,
            nested_after,
            item_col,
            depth.saturating_add(1),
            path,
        );
        inner.push(v);
        let more = parse_block_sequence(state, item_col, depth, path);
        inner.extend(more);
        return state.alloc_node(MetadataValue::List {
            items: inner,
            span: state.line_index.span(val_byte_start, line.byte_end),
        });
    }

    // Compact `- key: value` mapping item with sibling keys aligned at `item_col`.
    if !trimmed_after.starts_with(['{', '[', '"', '\'', '&', '!', '*'])
        && let Some((k, kspan, after_colon)) =
            split_mapping_pair(trimmed_after, val_byte_start, state.line_index)
    {
        return parse_compact_mapping_item(
            state,
            k,
            kspan,
            &trimmed_after[after_colon..],
            val_byte_start,
            val_byte_start.saturating_add(after_colon),
            line.byte_end,
            item_col,
            depth,
            path,
        );
    }

    parse_inline_value(
        state,
        trimmed_after,
        val_byte_start,
        line.byte_end,
        seq_indent,
        depth,
        path,
    )
}

#[allow(clippy::too_many_arguments)] // Parses compact `- key: val` sequence item plus aligned sibling mapping entries.
fn parse_compact_mapping_item(
    state: &mut ParserState<'_>,
    key: String,
    key_span: SourceSpan,
    rest: &str,
    val_byte_start: usize,
    rest_start: usize,
    line_byte_end: usize,
    item_col: usize,
    depth: usize,
    path: &mut Vec<String>,
) -> MetadataValue {
    let mut seen_spans: BTreeMap<String, Vec<SourceSpan>> = BTreeMap::new();
    seen_spans.entry(key.clone()).or_default().push(key_span);
    path.push(key.clone());
    let first_val = parse_value_after_colon(
        state,
        rest,
        rest_start,
        line_byte_end,
        item_col,
        depth.saturating_add(1),
        path,
    );
    path.pop();
    let mut entries = vec![MetadataMapEntry {
        key,
        value: first_val,
    }];
    // Share `seen_spans` with aligned siblings so duplicate keys are recorded exactly once.
    let mut siblings = parse_block_mapping_into(state, item_col, depth, path, &mut seen_spans);
    record_duplicate_keys(state, path, seen_spans);
    entries.append(&mut siblings);
    let end_byte = entries
        .last()
        .and_then(|e| usize::try_from(e.value.span().byte_end).ok())
        .unwrap_or(line_byte_end);
    state.alloc_node(MetadataValue::Map {
        entries,
        span: state.line_index.span(val_byte_start, end_byte),
    })
}

#[allow(clippy::too_many_arguments)] // Dispatches inline scalar/flow/block-scalar or nested block after `key:`.
fn parse_value_after_colon(
    state: &mut ParserState<'_>,
    rest: &str,
    rest_byte_start: usize,
    line_byte_end: usize,
    key_indent: usize,
    depth: usize,
    path: &mut Vec<String>,
) -> MetadataValue {
    let trimmed = rest.trim_start_matches([' ', '\t']);
    let lead = rest.len().saturating_sub(trimmed.len());
    let val_start = rest_byte_start.saturating_add(lead);

    if trimmed.is_empty() || trimmed.starts_with('#') {
        skip_trivia(state);
        if let Some(next_line) = state.lines.get(state.cursor) {
            let next_content = &next_line.raw[next_line.content_offset..];
            // Zero-indented block sequence (`key:\n- item`) allowed at key_indent.
            if next_line.indent == key_indent && strip_sequence_dash(next_content).is_some() {
                let items = parse_block_sequence(state, next_line.indent, depth, path);
                let end_byte = items
                    .last()
                    .and_then(|i| usize::try_from(i.span().byte_end).ok())
                    .unwrap_or(line_byte_end);
                return state.alloc_node(MetadataValue::List {
                    items,
                    span: state.line_index.span(val_start, end_byte),
                });
            }
            if next_line.indent > key_indent {
                return parse_nested_block(state, next_line.indent, depth, path);
            }
        }
        return state.alloc_node(MetadataValue::Null {
            span: state.line_index.span(val_start, line_byte_end),
        });
    }

    parse_inline_value(
        state,
        trimmed,
        val_start,
        line_byte_end,
        key_indent,
        depth,
        path,
    )
}

fn parse_nested_block(
    state: &mut ParserState<'_>,
    block_indent: usize,
    depth: usize,
    path: &mut Vec<String>,
) -> MetadataValue {
    let line = state.lines[state.cursor].clone();
    let content = &line.raw[line.content_offset..];
    let start_byte = line.byte_start.saturating_add(line.content_offset);
    if content.starts_with('%') {
        state.mark_unsupported();
        state.cursor = state.cursor.saturating_add(1);
        return state.alloc_node(MetadataValue::Null {
            span: state.line_index.span(start_byte, line.byte_end),
        });
    }
    if strip_sequence_dash(content).is_some() {
        let items = parse_block_sequence(state, block_indent, depth, path);
        let end_byte = items
            .last()
            .and_then(|i| usize::try_from(i.span().byte_end).ok())
            .unwrap_or(line.byte_end);
        return state.alloc_node(MetadataValue::List {
            items,
            span: state.line_index.span(start_byte, end_byte),
        });
    }
    let entries = parse_block_mapping(state, block_indent, depth, path);
    let end_byte = entries
        .last()
        .and_then(|e| usize::try_from(e.value.span().byte_end).ok())
        .unwrap_or(line.byte_end);
    state.alloc_node(MetadataValue::Map {
        entries,
        span: state.line_index.span(start_byte, end_byte),
    })
}

#[allow(clippy::too_many_arguments)] // Parses properties (&anchor/!tag), aliases, flow collections, block/quoted/plain scalars.
fn parse_inline_value(
    state: &mut ParserState<'_>,
    text: &str,
    byte_start: usize,
    line_byte_end: usize,
    parent_indent: usize,
    depth: usize,
    path: &mut Vec<String>,
) -> MetadataValue {
    let (anchor, body, offset) = strip_node_properties(text);
    let body_start = byte_start.saturating_add(offset);

    if body.is_empty() || body.starts_with('#') {
        skip_trivia(state);
        let val = if let Some(next_line) = state.lines.get(state.cursor)
            && next_line.indent > parent_indent
        {
            parse_nested_block(state, next_line.indent, depth, path)
        } else {
            state.alloc_node(MetadataValue::Null {
                span: state.line_index.span(body_start, line_byte_end),
            })
        };
        if let Some(name) = anchor {
            state.anchors.insert(name, val.clone());
        }
        return val;
    }

    let val = if let Some(alias_rest) = body.strip_prefix('*') {
        resolve_alias(
            state,
            alias_rest,
            state.line_index.span(body_start, line_byte_end),
        )
    } else if body.starts_with('|') || body.starts_with('>') {
        parse_block_scalar(state, body, body_start, line_byte_end, parent_indent)
    } else if body.starts_with('[') || body.starts_with('{') {
        parse_flow_collection(state, body, body_start, line_byte_end, depth, path)
    } else if body.starts_with('\'') {
        parse_single_quoted_multiline(state, body, body_start, line_byte_end)
    } else if body.starts_with('"') {
        parse_double_quoted_multiline(state, body, body_start, line_byte_end)
    } else if body.starts_with('`') || body.starts_with('@') {
        state.mark_unsupported();
        state.alloc_node(MetadataValue::Null {
            span: state.line_index.span(body_start, line_byte_end),
        })
    } else {
        parse_plain_scalar_multiline(state, body, body_start, line_byte_end, parent_indent)
    };

    if let Some(name) = anchor {
        state.anchors.insert(name, val.clone());
    }
    val
}

fn strip_node_properties(mut text: &str) -> (Option<String>, &str, usize) {
    let orig_len = text.len();
    let mut anchor: Option<String> = None;
    loop {
        let trimmed = text.trim_start_matches([' ', '\t']);
        text = trimmed;
        if let Some(rest) = text.strip_prefix('&') {
            let end = rest
                .find(|c: char| c.is_whitespace() || matches!(c, ',' | '[' | ']' | '{' | '}'))
                .unwrap_or(rest.len());
            if end > 0 {
                anchor = Some(rest[..end].to_owned());
                text = &rest[end..];
                continue;
            }
        }
        if let Some(rest) = text.strip_prefix('!') {
            let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
            text = &rest[end..];
            continue;
        }
        break;
    }
    let consumed = orig_len.saturating_sub(text.len());
    (anchor, text, consumed)
}

fn count_metadata_nodes(val: &MetadataValue, limit: usize) -> usize {
    let mut stack = vec![val];
    let mut count: usize = 0;
    while let Some(node) = stack.pop() {
        count = count.saturating_add(1);
        if count > limit {
            return count;
        }
        match node {
            MetadataValue::Null { .. } | MetadataValue::String { .. } => {}
            MetadataValue::List { items, .. } => {
                for item in items {
                    stack.push(item);
                }
            }
            MetadataValue::Map { entries, .. } => {
                for entry in entries {
                    stack.push(&entry.value);
                }
            }
        }
    }
    count
}

fn resolve_alias(state: &mut ParserState<'_>, alias_rest: &str, span: SourceSpan) -> MetadataValue {
    let name = strip_inline_comment(alias_rest).trim();
    if state.alias_expansions >= state.limits.frontmatter_alias_expansions_max {
        state.mark_unsupported();
        return state.alloc_node(MetadataValue::Null { span });
    }
    state.alias_expansions = state.alias_expansions.saturating_add(1);
    let Some(target) = state.anchors.get(name) else {
        state.mark_unsupported();
        return state.alloc_node(MetadataValue::Null { span });
    };
    let remaining = state
        .limits
        .frontmatter_values_max
        .saturating_sub(state.value_nodes);
    let cost = count_metadata_nodes(target, remaining);
    if cost > remaining {
        state.mark_unsupported();
        return MetadataValue::Null { span };
    }
    state.value_nodes = state.value_nodes.saturating_add(cost);
    target.clone()
}

fn parse_block_scalar(
    state: &mut ParserState<'_>,
    header: &str,
    byte_start: usize,
    header_end: usize,
    parent_indent: usize,
) -> MetadataValue {
    let folded = header.starts_with('>');
    let rest = strip_inline_comment(&header[1..]).trim();
    let mut chomp: char = 'c'; // 'c' clip, '-' strip, '+' keep
    let mut explicit_indent: Option<usize> = None;
    for ch in rest.chars() {
        match ch {
            '-' | '+' => chomp = ch,
            '1'..='9' => {
                explicit_indent = Some(usize::from(
                    u8::try_from(ch as u32).unwrap_or(b'1').saturating_sub(b'0'),
                ));
            }
            _ => {
                state.mark_unsupported();
                return state.alloc_node(MetadataValue::Null {
                    span: state.line_index.span(byte_start, header_end),
                });
            }
        }
    }

    let mut content_indent: Option<usize> =
        explicit_indent.map(|d| parent_indent.saturating_add(d));
    let mut collected: Vec<&str> = Vec::new();
    let mut last_byte_end = header_end;

    while let Some(line) = state.lines.get(state.cursor) {
        let is_blank = line.raw[line.content_offset..].is_empty();
        if !is_blank {
            let min_ind = content_indent.unwrap_or(if line.indent > parent_indent {
                line.indent
            } else {
                usize::MAX
            });
            if line.indent < min_ind || line.indent <= parent_indent {
                break;
            }
            if content_indent.is_none() {
                content_indent = Some(line.indent);
            }
        }
        let ci = content_indent.unwrap_or(parent_indent.saturating_add(1));
        let slice = if is_blank {
            ""
        } else {
            slice_from_column(line.raw, ci)
        };
        collected.push(slice);
        last_byte_end = line.byte_end;
        state.cursor = state.cursor.saturating_add(1);
    }

    let text = assemble_block_scalar(&collected, folded, chomp);
    state.alloc_node(MetadataValue::String {
        value: text,
        span: state.line_index.span(byte_start, last_byte_end),
    })
}

fn assemble_block_scalar(lines: &[&str], folded: bool, chomp: char) -> String {
    let mut trailing_blanks: usize = 0;
    while lines
        .len()
        .checked_sub(trailing_blanks.saturating_add(1))
        .is_some_and(|idx| lines[idx].is_empty())
    {
        trailing_blanks = trailing_blanks.saturating_add(1);
    }
    let body_len = lines.len().saturating_sub(trailing_blanks);
    let body = &lines[..body_len];
    let mut out = String::new();

    if folded {
        for (i, &l) in body.iter().enumerate() {
            if i > 0 {
                let prev = body[i.saturating_sub(1)];
                if prev.is_empty() || l.is_empty() || prev.starts_with(' ') || l.starts_with(' ') {
                    out.push('\n');
                } else {
                    out.push(' ');
                }
            }
            out.push_str(l);
        }
    } else {
        for (i, &l) in body.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(l);
        }
    }

    match chomp {
        '-' => {}
        '+' => {
            if !body.is_empty() {
                out.push('\n');
            }
            for _ in 0..trailing_blanks {
                out.push('\n');
            }
        }
        _ => {
            if !body.is_empty() {
                out.push('\n');
            }
        }
    }
    out
}

fn parse_plain_scalar_multiline(
    state: &mut ParserState<'_>,
    first_part: &str,
    byte_start: usize,
    line_byte_end: usize,
    parent_indent: usize,
) -> MetadataValue {
    let first_clean = strip_inline_comment(first_part).trim_end();
    if has_second_colon_space(first_clean) {
        state.mark_unsupported();
        return state.alloc_node(MetadataValue::Null {
            span: state.line_index.span(byte_start, line_byte_end),
        });
    }
    let mut value = first_clean.to_owned();
    let mut end_byte = line_byte_end;
    let mut pending_blanks: usize = 0;

    while let Some(line) = state.lines.get(state.cursor) {
        let trimmed = line.raw[line.content_offset..].trim_end();
        if trimmed.is_empty() {
            pending_blanks = pending_blanks.saturating_add(1);
            state.cursor = state.cursor.saturating_add(1);
            continue;
        }
        if trimmed.starts_with('#') || line.indent <= parent_indent {
            break;
        }
        let cleaned = strip_inline_comment(trimmed).trim_end();
        if pending_blanks > 0 {
            for _ in 0..pending_blanks {
                value.push('\n');
            }
            pending_blanks = 0;
        } else {
            value.push(' ');
        }
        value.push_str(cleaned);
        end_byte = line.byte_end;
        state.cursor = state.cursor.saturating_add(1);
    }

    state.alloc_node(MetadataValue::String {
        value,
        span: state.line_index.span(byte_start, end_byte),
    })
}

fn parse_single_quoted_multiline(
    state: &mut ParserState<'_>,
    first_part: &str,
    byte_start: usize,
    line_byte_end: usize,
) -> MetadataValue {
    let mut combined = first_part.to_owned();
    let mut end_byte = line_byte_end;
    while !single_quote_closed(&combined) {
        let Some(next) = state.lines.get(state.cursor) else {
            state.mark_unsupported();
            return state.alloc_node(MetadataValue::Null {
                span: state.line_index.span(byte_start, end_byte),
            });
        };
        combined.push('\n');
        combined.push_str(&next.raw[next.content_offset..]);
        end_byte = next.byte_end;
        state.cursor = state.cursor.saturating_add(1);
    }
    let Some((decoded, trailing)) = decode_single_quoted(&combined) else {
        state.mark_unsupported();
        return state.alloc_node(MetadataValue::Null {
            span: state.line_index.span(byte_start, end_byte),
        });
    };
    let tail = strip_inline_comment(trailing).trim();
    if !tail.is_empty() {
        state.mark_unsupported();
        return state.alloc_node(MetadataValue::Null {
            span: state.line_index.span(byte_start, end_byte),
        });
    }
    state.alloc_node(MetadataValue::String {
        value: decoded,
        span: state.line_index.span(byte_start, end_byte),
    })
}

fn parse_double_quoted_multiline(
    state: &mut ParserState<'_>,
    first_part: &str,
    byte_start: usize,
    line_byte_end: usize,
) -> MetadataValue {
    let mut combined = first_part.to_owned();
    let mut end_byte = line_byte_end;
    while !double_quote_closed(&combined) {
        let Some((next_content, next_byte_end)) = state
            .lines
            .get(state.cursor)
            .map(|line| (&line.raw[line.content_offset..], line.byte_end))
        else {
            state.mark_unsupported();
            return state.alloc_node(MetadataValue::Null {
                span: state.line_index.span(byte_start, end_byte),
            });
        };
        // Check for escaped line break (`\` immediately before newline when preceded by even backslashes -> unsupported).
        if ends_with_odd_backslashes(&combined) {
            state.mark_unsupported();
            return state.alloc_node(MetadataValue::Null {
                span: state.line_index.span(byte_start, next_byte_end),
            });
        }
        combined.push('\n');
        combined.push_str(next_content);
        end_byte = next_byte_end;
        state.cursor = state.cursor.saturating_add(1);
    }
    let Some((decoded, trailing)) = decode_double_quoted(&combined) else {
        state.mark_unsupported();
        return state.alloc_node(MetadataValue::Null {
            span: state.line_index.span(byte_start, end_byte),
        });
    };
    let tail = strip_inline_comment(trailing).trim();
    if !tail.is_empty() {
        state.mark_unsupported();
        return state.alloc_node(MetadataValue::Null {
            span: state.line_index.span(byte_start, end_byte),
        });
    }
    state.alloc_node(MetadataValue::String {
        value: decoded,
        span: state.line_index.span(byte_start, end_byte),
    })
}

fn parse_flow_collection(
    state: &mut ParserState<'_>,
    first_part: &str,
    byte_start: usize,
    line_byte_end: usize,
    depth: usize,
    path: &mut Vec<String>,
) -> MetadataValue {
    let mut combined = first_part.to_owned();
    let mut end_byte = line_byte_end;
    while !flow_balanced(&combined) {
        let Some(next) = state.lines.get(state.cursor) else {
            state.mark_unsupported();
            return state.alloc_node(MetadataValue::Null {
                span: state.line_index.span(byte_start, end_byte),
            });
        };
        combined.push(' ');
        combined.push_str(&next.raw[next.content_offset..]);
        end_byte = next.byte_end;
        state.cursor = state.cursor.saturating_add(1);
    }
    let span = state.line_index.span(byte_start, end_byte);
    let mut pos = 0usize;
    let Some(val) = parse_flow_value(state, &combined, &mut pos, span, depth, path) else {
        state.mark_unsupported();
        return state.alloc_node(MetadataValue::Null { span });
    };
    let tail = strip_inline_comment(&combined[pos..]).trim();
    if !tail.is_empty() {
        state.mark_unsupported();
        return state.alloc_node(MetadataValue::Null { span });
    }
    val
}

fn parse_flow_value(
    state: &mut ParserState<'_>,
    src: &str,
    pos: &mut usize,
    span: SourceSpan,
    depth: usize,
    path: &mut Vec<String>,
) -> Option<MetadataValue> {
    if depth >= state.limits.frontmatter_depth_max {
        state.mark_unsupported();
        return None;
    }
    skip_flow_ws(src, pos);
    let rest = &src[*pos..];
    if rest.starts_with('[') {
        parse_flow_seq(state, src, pos, span, depth.saturating_add(1), path)
    } else if rest.starts_with('{') {
        parse_flow_map(state, src, pos, span, depth.saturating_add(1), path)
    } else if rest.starts_with('\'') {
        let (decoded, consumed) = decode_single_quoted_prefix(rest)?;
        *pos = pos.saturating_add(consumed);
        Some(state.alloc_node(MetadataValue::String {
            value: decoded,
            span,
        }))
    } else if rest.starts_with('"') {
        let (decoded, consumed) = decode_double_quoted_prefix(rest)?;
        *pos = pos.saturating_add(consumed);
        Some(state.alloc_node(MetadataValue::String {
            value: decoded,
            span,
        }))
    } else if let Some(alias_rest) = rest.strip_prefix('*') {
        let end = alias_rest
            .find(|c: char| c.is_whitespace() || matches!(c, ',' | ']' | '}'))
            .unwrap_or(alias_rest.len());
        let name = &alias_rest[..end];
        *pos = pos.saturating_add(1).saturating_add(end);
        Some(resolve_alias(state, name, span))
    } else {
        let end = rest.find([',', ']', '}']).unwrap_or(rest.len());
        let scalar = rest[..end].trim();
        *pos = pos.saturating_add(end);
        if scalar.is_empty() {
            Some(state.alloc_node(MetadataValue::Null { span }))
        } else {
            Some(state.alloc_node(MetadataValue::String {
                value: scalar.to_owned(),
                span,
            }))
        }
    }
}

fn parse_flow_seq(
    state: &mut ParserState<'_>,
    src: &str,
    pos: &mut usize,
    span: SourceSpan,
    depth: usize,
    path: &mut Vec<String>,
) -> Option<MetadataValue> {
    *pos = pos.saturating_add(1); // skip '['
    let mut items = Vec::new();
    loop {
        skip_flow_ws(src, pos);
        if src[*pos..].starts_with(']') {
            *pos = pos.saturating_add(1);
            return Some(state.alloc_node(MetadataValue::List { items, span }));
        }
        if *pos >= src.len() {
            return None;
        }
        let within_budget = state.value_nodes < state.limits.frontmatter_values_max;
        let idx_str = items.len().to_string();
        path.push(idx_str);
        let item = parse_flow_value(state, src, pos, span, depth, path)?;
        path.pop();
        if within_budget {
            items.push(item);
        } else {
            state.partial_coverage = true;
        }
        skip_flow_ws(src, pos);
        if src[*pos..].starts_with(',') {
            *pos = pos.saturating_add(1);
        } else if !src[*pos..].starts_with(']') {
            return None;
        }
    }
}

fn parse_flow_map(
    state: &mut ParserState<'_>,
    src: &str,
    pos: &mut usize,
    span: SourceSpan,
    depth: usize,
    path: &mut Vec<String>,
) -> Option<MetadataValue> {
    *pos = pos.saturating_add(1); // skip '{'
    let mut entries = Vec::new();
    let mut seen_key_spans: BTreeMap<String, Vec<SourceSpan>> = BTreeMap::new();
    loop {
        skip_flow_ws(src, pos);
        if src[*pos..].starts_with('}') {
            *pos = pos.saturating_add(1);
            record_duplicate_keys(state, path, seen_key_spans);
            return Some(state.alloc_node(MetadataValue::Map { entries, span }));
        }
        if *pos >= src.len() {
            return None;
        }
        let key = parse_flow_key(src, pos)?;
        skip_flow_ws(src, pos);
        if !src[*pos..].starts_with(':') {
            return None;
        }
        *pos = pos.saturating_add(1);
        skip_flow_ws(src, pos);
        let within_budget = state.value_nodes < state.limits.frontmatter_values_max;
        path.push(key.clone());
        let value = if src[*pos..].starts_with([',', '}']) {
            state.alloc_node(MetadataValue::Null { span })
        } else {
            parse_flow_value(state, src, pos, span, depth, path)?
        };
        path.pop();
        seen_key_spans.entry(key.clone()).or_default().push(span);
        if within_budget {
            entries.push(MetadataMapEntry { key, value });
        } else {
            state.partial_coverage = true;
        }
        skip_flow_ws(src, pos);
        if src[*pos..].starts_with(',') {
            *pos = pos.saturating_add(1);
        } else if !src[*pos..].starts_with('}') {
            return None;
        }
    }
}

fn parse_flow_key(src: &str, pos: &mut usize) -> Option<String> {
    let rest = &src[*pos..];
    if rest.starts_with('\'') {
        let (k, used) = decode_single_quoted_prefix(rest)?;
        *pos = pos.saturating_add(used);
        return Some(k);
    }
    if rest.starts_with('"') {
        let (k, used) = decode_double_quoted_prefix(rest)?;
        *pos = pos.saturating_add(used);
        return Some(k);
    }
    let colon = rest.find(':')?;
    let key = rest[..colon].trim();
    if key.is_empty() {
        return None;
    }
    *pos = pos.saturating_add(colon);
    Some(key.to_owned())
}

fn skip_flow_ws(src: &str, pos: &mut usize) {
    while let Some(b) = src.as_bytes().get(*pos) {
        if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
            *pos = pos.saturating_add(1);
        } else {
            break;
        }
    }
}

fn skip_trivia(state: &mut ParserState<'_>) {
    while let Some(line) = state.lines.get(state.cursor) {
        let content = &line.raw[line.content_offset..];
        if content.is_empty()
            || content.starts_with('#')
            || (line.indent == 0 && (content.starts_with('%') || content == "..."))
        {
            state.cursor = state.cursor.saturating_add(1);
        } else {
            break;
        }
    }
}

impl ParserState<'_> {
    fn mark_unsupported(&mut self) {
        self.has_unsupported = true;
        self.partial_coverage = true;
    }

    fn alloc_node(&mut self, value: MetadataValue) -> MetadataValue {
        if self.value_nodes >= self.limits.frontmatter_values_max {
            self.partial_coverage = true;
            return MetadataValue::Null { span: value.span() };
        }
        self.value_nodes = self.value_nodes.saturating_add(1);
        value
    }
}

fn record_duplicate_keys(
    state: &mut ParserState<'_>,
    path: &[String],
    seen: BTreeMap<String, Vec<SourceSpan>>,
) {
    for (key, spans) in seen {
        if spans.len() >= 2 {
            let first_span = spans.first().copied();
            state.duplicate_keys.push(DuplicateKeyRecord {
                key: key.clone(),
                path: path.to_vec(),
                spans,
            });
            state.diagnostics.push(Diagnostic {
                code: "duplicate-key".to_owned(),
                severity: DiagnosticSeverity::Warning,
                bundle_key: None,
                document_id: None,
                relative_path: None,
                span: first_span,
                message: format!("duplicate frontmatter key '{key}'"),
            });
        }
    }
}

fn is_unsupported_mapping_line(content: &str) -> bool {
    content.starts_with("? ")
        || content == "?"
        || content.starts_with(": ")
        || content == ":"
        || content.starts_with(['*', '[', '{', '-'])
}

fn strip_sequence_dash(content: &str) -> Option<&str> {
    if content == "-" {
        Some("")
    } else if content.starts_with("- ") || content.starts_with("-\t") {
        Some(&content[1..])
    } else {
        None
    }
}

fn split_mapping_pair(
    content: &str,
    content_byte_start: usize,
    line_index: &LineIndex,
) -> Option<(String, SourceSpan, usize)> {
    if content.starts_with('"') {
        let (key, used) = decode_double_quoted_prefix(content)?;
        let rest = &content[used..];
        let ws = rest
            .len()
            .saturating_sub(rest.trim_start_matches([' ', '\t']).len());
        let after_ws = &rest[ws..];
        let colon_ok = after_ws == ":" || after_ws.starts_with(": ") || after_ws.starts_with(":\t");
        if !colon_ok {
            return None;
        }
        let span = line_index.span(content_byte_start, content_byte_start.saturating_add(used));
        return Some((key, span, used.saturating_add(ws).saturating_add(1)));
    }
    if content.starts_with('\'') {
        let (key, used) = decode_single_quoted_prefix(content)?;
        let rest = &content[used..];
        let ws = rest
            .len()
            .saturating_sub(rest.trim_start_matches([' ', '\t']).len());
        let after_ws = &rest[ws..];
        let colon_ok = after_ws == ":" || after_ws.starts_with(": ") || after_ws.starts_with(":\t");
        if !colon_ok {
            return None;
        }
        let span = line_index.span(content_byte_start, content_byte_start.saturating_add(used));
        return Some((key, span, used.saturating_add(ws).saturating_add(1)));
    }
    let bytes = content.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b':' {
            let next = bytes.get(idx.saturating_add(1)).copied();
            if next.is_none() || matches!(next, Some(b' ' | b'\t')) {
                let raw_key = content[..idx].trim_end();
                if raw_key.is_empty() {
                    return None;
                }
                let span = line_index.span(
                    content_byte_start,
                    content_byte_start.saturating_add(raw_key.len()),
                );
                return Some((raw_key.to_owned(), span, idx.saturating_add(1)));
            }
        }
    }
    None
}

fn strip_inline_comment(s: &str) -> &str {
    let bytes = s.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'#' && (idx == 0 || matches!(bytes[idx.saturating_sub(1)], b' ' | b'\t')) {
            return &s[..idx];
        }
    }
    s
}

fn has_second_colon_space(s: &str) -> bool {
    let bytes = s.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b':' && matches!(bytes.get(idx.saturating_add(1)), Some(b' ' | b'\t')) {
            return true;
        }
    }
    false
}

fn slice_from_column(line: &str, target_col: usize) -> &str {
    let mut col: usize = 0;
    for (idx, ch) in line.char_indices() {
        if col >= target_col {
            return &line[idx..];
        }
        if ch == '\t' {
            let rem = col.rem_euclid(8);
            col = col.saturating_add(8usize.saturating_sub(rem));
        } else {
            col = col.saturating_add(1);
        }
    }
    ""
}

fn single_quote_closed(s: &str) -> bool {
    decode_single_quoted_prefix(s).is_some()
}

fn decode_single_quoted(s: &str) -> Option<(String, &str)> {
    let (decoded, used) = decode_single_quoted_prefix(s)?;
    Some((decoded, &s[used..]))
}

fn decode_single_quoted_prefix(s: &str) -> Option<(String, usize)> {
    if !s.starts_with('\'') {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = String::new();
    let mut idx: usize = 1;
    while idx < bytes.len() {
        if bytes[idx] == b'\'' {
            if bytes.get(idx.saturating_add(1)) == Some(&b'\'') {
                out.push('\'');
                idx = idx.saturating_add(2);
                continue;
            }
            return Some((out, idx.saturating_add(1)));
        }
        if bytes[idx] == b'\n' {
            out.push(' ');
            idx = idx.saturating_add(1);
            continue;
        }
        let ch = s[idx..].chars().next()?;
        out.push(ch);
        idx = idx.saturating_add(ch.len_utf8());
    }
    None
}

fn double_quote_closed(s: &str) -> bool {
    decode_double_quoted_prefix(s).is_some()
}

fn ends_with_odd_backslashes(s: &str) -> bool {
    let count = s.bytes().rev().take_while(|&b| b == b'\\').count();
    count.rem_euclid(2) == 1
}

fn decode_double_quoted(s: &str) -> Option<(String, &str)> {
    let (decoded, used) = decode_double_quoted_prefix(s)?;
    Some((decoded, &s[used..]))
}

fn decode_double_quoted_prefix(s: &str) -> Option<(String, usize)> {
    if !s.starts_with('"') {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = String::new();
    let mut idx: usize = 1;
    while idx < bytes.len() {
        if bytes[idx] == b'"' {
            return Some((out, idx.saturating_add(1)));
        }
        if bytes[idx] == b'\n' {
            out.push(' ');
            idx = idx.saturating_add(1);
            continue;
        }
        if bytes[idx] == b'\\' {
            let (piece, step) = decode_yaml_escape(&s[idx..]);
            out.push_str(&piece);
            idx = idx.saturating_add(step);
            continue;
        }
        let ch = s[idx..].chars().next()?;
        out.push(ch);
        idx = idx.saturating_add(ch.len_utf8());
    }
    None
}

fn decode_yaml_escape(s: &str) -> (String, usize) {
    assert!(s.starts_with('\\'));
    let Some(next) = s[1..].chars().next() else {
        return ("\\".to_owned(), 1);
    };
    let simple = match next {
        '0' => Some('\0'),
        'a' => Some('\x07'),
        'b' => Some('\x08'),
        't' | '\t' => Some('\t'),
        'n' => Some('\n'),
        'v' => Some('\x0B'),
        'f' => Some('\x0C'),
        'r' => Some('\r'),
        'e' => Some('\x1B'),
        ' ' => Some(' '),
        '"' => Some('"'),
        '/' => Some('/'),
        '\\' => Some('\\'),
        'N' => Some('\u{0085}'),
        '_' => Some('\u{00A0}'),
        'L' => Some('\u{2028}'),
        'P' => Some('\u{2029}'),
        _ => None,
    };
    if let Some(ch) = simple {
        return (ch.to_string(), 1usize.saturating_add(next.len_utf8()));
    }
    let hex_len: Option<usize> = match next {
        'x' => Some(2),
        'u' => Some(4),
        'U' => Some(8),
        _ => None,
    };
    if let Some(hlen) = hex_len {
        let total = 2usize.saturating_add(hlen);
        if s.len() >= total && s.is_char_boundary(total) {
            let hex_slice = &s[2..total];
            if hex_slice.bytes().all(|b| b.is_ascii_hexdigit()) {
                if let Ok(code) = u32::from_str_radix(hex_slice, 16)
                    && let Some(ch) = char::from_u32(code)
                {
                    return (ch.to_string(), total);
                }
                // Hex escapes naming no Unicode scalar (e.g. `\U00110000`) stay literally as written.
                return (s[..total].to_owned(), total);
            }
        }
    }
    // Unknown escapes (e.g. `\Users` or `\me`) stay literally as written.
    let step = 1usize.saturating_add(next.len_utf8());
    (s[..step].to_owned(), step)
}

fn flow_balanced(s: &str) -> bool {
    let mut depth: i32 = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for ch in s.chars() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        match ch {
            '\'' => in_single = true,
            '"' => in_double = true,
            '[' | '{' => depth = depth.saturating_add(1),
            ']' | '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    depth <= 0 && !in_single && !in_double
}
