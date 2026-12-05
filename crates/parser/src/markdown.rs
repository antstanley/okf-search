//! `pulldown-cmark` GFM Markdown body walker extracting headings, tables, code fences, links,
//! footnote citations, footnote definitions, and legacy `# Citations` lists with exact byte spans.

use std::collections::BTreeMap;

use okf_search_core::{
    ParseLimits, ParsedCodeBlock, ParsedFootnoteDef, ParsedFootnoteRef, ParsedHeading, ParsedLink,
    ParsedTable,
};
use okf_search_types::{Diagnostic, DiagnosticSeverity, SourceSpan};
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::diagnostics::push_diag;
use crate::line_index::LineIndex;

/// Extracted Markdown body structures with absolute document UTF-8 byte/line spans.
#[derive(Debug, Default)]
pub struct BodyParseOutput {
    /// Headings with computed nested section spans.
    pub headings: Vec<ParsedHeading>,
    /// Extracted Markdown links and images (outside code blocks, inline code, and raw HTML).
    pub links: Vec<ParsedLink>,
    /// Extracted body `[^label]` footnote references.
    pub footnote_refs: Vec<ParsedFootnoteRef>,
    /// Extracted `[^label]: ...` footnote definitions.
    pub footnote_defs: Vec<ParsedFootnoteDef>,
    /// Extracted GFM tables with header spans.
    pub tables: Vec<ParsedTable>,
    /// Extracted fenced and indented code blocks.
    pub code_blocks: Vec<ParsedCodeBlock>,
    /// Legacy `# Citations` bullet items (OKF §13.1), when present.
    pub legacy_citations: Option<Vec<String>>,
}

struct HeadingBuilder {
    level: u8,
    start: usize,
    text: String,
}

struct TableBuilder {
    start: usize,
    header_span: Option<SourceSpan>,
}

struct WalkState<'a> {
    body: &'a str,
    body_offset: usize,
    line_index: &'a LineIndex,
    limits: ParseLimits,
    out: BodyParseOutput,
    heading: Option<HeadingBuilder>,
    table: Option<TableBuilder>,
    table_head_start: Option<usize>,
    code_block: Option<(usize, Option<String>)>,
    footnote_def: Option<(String, usize)>,
    footnote_dup_counts: BTreeMap<String, u32>,
    in_citations_section: bool,
    citations_list_depth: usize,
    citation_item_start: Option<usize>,
    legacy_items: Vec<String>,
    link_limit_warned: bool,
    link_depth: u32,
    text_run: Option<(usize, usize)>,
}

/// Parses the Markdown body starting at `body_byte_start` using `pulldown-cmark` GFM mode.
#[must_use]
pub fn parse_markdown_body(
    full_text: &str,
    body_byte_start: usize,
    line_index: &LineIndex,
    limits: ParseLimits,
    diagnostics: &mut Vec<Diagnostic>,
) -> BodyParseOutput {
    assert!(body_byte_start <= full_text.len());
    assert!(full_text.is_char_boundary(body_byte_start));
    if body_byte_start >= full_text.len() {
        return BodyParseOutput::default();
    }
    let body = &full_text[body_byte_start..];
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS;

    let mut ws = WalkState {
        body,
        body_offset: body_byte_start,
        line_index,
        limits,
        out: BodyParseOutput::default(),
        heading: None,
        table: None,
        table_head_start: None,
        code_block: None,
        footnote_def: None,
        footnote_dup_counts: BTreeMap::new(),
        in_citations_section: false,
        citations_list_depth: 0,
        citation_item_start: None,
        legacy_items: Vec::new(),
        link_limit_warned: false,
        link_depth: 0,
        text_run: None,
    };

    for (event, range) in Parser::new_ext(body, opts).into_offset_iter() {
        handle_event(&mut ws, event, range, diagnostics);
    }
    flush_text_run(&mut ws);

    finalize_section_spans(&mut ws.out.headings, full_text.len(), line_index);
    if !ws.legacy_items.is_empty() {
        ws.out.legacy_citations = Some(ws.legacy_items);
    }
    ws.out
}

fn handle_event(
    ws: &mut WalkState<'_>,
    event: Event<'_>,
    range: std::ops::Range<usize>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let abs_start = ws.body_offset.saturating_add(range.start);
    let abs_end = ws.body_offset.saturating_add(range.end);

    match event {
        Event::Start(tag) => {
            flush_text_run(ws);
            handle_start_tag(ws, tag, abs_start, abs_end, range.start, diagnostics);
        }
        Event::End(tag_end) => {
            flush_text_run(ws);
            handle_end_tag(ws, tag_end, abs_end, range.end, diagnostics);
        }
        Event::Text(t) => {
            if let Some(ref mut hb) = ws.heading {
                hb.text.push_str(&t);
            }
            record_plain_text_span(ws, &t, range);
        }
        Event::Code(t) => {
            flush_text_run(ws);
            if let Some(ref mut hb) = ws.heading {
                hb.text.push_str(&t);
            }
        }
        Event::SoftBreak | Event::HardBreak => {
            flush_text_run(ws);
            if let Some(ref mut hb) = ws.heading {
                hb.text.push(' ');
            }
        }
        Event::FootnoteReference(label) => {
            flush_text_run(ws);
            ws.out.footnote_refs.push(ParsedFootnoteRef {
                span: ws.line_index.span(abs_start, abs_end),
                label: label.into_string(),
            });
        }
        _ => {
            flush_text_run(ws);
        }
    }
}

fn handle_start_tag(
    ws: &mut WalkState<'_>,
    tag: Tag<'_>,
    abs_start: usize,
    abs_end: usize,
    rel_start: usize,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match tag {
        Tag::Heading { level, .. } => {
            ws.heading = Some(HeadingBuilder {
                level: heading_level_u8(level),
                start: abs_start,
                text: String::new(),
            });
        }
        Tag::Table(_) => {
            ws.table = Some(TableBuilder {
                start: abs_start,
                header_span: None,
            });
        }
        Tag::TableHead => {
            ws.table_head_start = Some(abs_start);
        }
        Tag::CodeBlock(kind) => {
            let info = match kind {
                CodeBlockKind::Fenced(raw_info) => {
                    let first = raw_info.split_whitespace().next().unwrap_or("");
                    (!first.is_empty()).then(|| first.to_owned())
                }
                CodeBlockKind::Indented => None,
            };
            ws.code_block = Some((abs_start, info));
        }
        Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
            ws.link_depth = ws.link_depth.saturating_add(1);
            let max_links = usize::try_from(ws.limits.links_per_document_max).unwrap_or(usize::MAX);
            if ws.out.links.len() < max_links {
                ws.out.links.push(ParsedLink {
                    span: ws.line_index.span(abs_start, abs_end),
                    raw_destination: dest_url.into_string(),
                    in_footnote_label: ws.footnote_def.as_ref().map(|(l, _)| l.clone()),
                });
            } else if !ws.link_limit_warned {
                ws.link_limit_warned = true;
                push_diag(
                    diagnostics,
                    ws.limits.diagnostics_per_document_max,
                    "syntax",
                    DiagnosticSeverity::Warning,
                    Some(ws.line_index.span(abs_start, abs_end)),
                    "document exceeded links_per_document_max; remaining links omitted",
                );
            }
        }
        Tag::FootnoteDefinition(label) => {
            ws.footnote_def = Some((label.into_string(), abs_start));
        }
        Tag::List(_) if ws.in_citations_section => {
            ws.citations_list_depth = ws.citations_list_depth.saturating_add(1);
        }
        Tag::Item if ws.in_citations_section && ws.citations_list_depth == 1 => {
            ws.citation_item_start = Some(rel_start);
        }
        _ => {}
    }
}

fn handle_end_tag(
    ws: &mut WalkState<'_>,
    tag_end: TagEnd,
    abs_end: usize,
    rel_end: usize,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match tag_end {
        TagEnd::Heading(_) => {
            if let Some(hb) = ws.heading.take() {
                let rendered = collapse_heading_whitespace(&hb.text);
                let hspan = ws.line_index.span(hb.start, abs_end);
                if rendered.is_empty() {
                    push_diag(
                        diagnostics,
                        ws.limits.diagnostics_per_document_max,
                        "syntax",
                        DiagnosticSeverity::Warning,
                        Some(hspan),
                        "empty Markdown heading produces no section",
                    );
                } else {
                    ws.in_citations_section = rendered.eq_ignore_ascii_case("citations");
                    ws.citations_list_depth = 0;
                    ws.out.headings.push(ParsedHeading {
                        level: hb.level,
                        text: rendered,
                        heading_span: hspan,
                        section_span: hspan,
                    });
                }
            }
        }
        TagEnd::TableHead => {
            if let Some(start) = ws.table_head_start.take()
                && let Some(ref mut tb) = ws.table
            {
                tb.header_span = Some(ws.line_index.span(start, abs_end));
            }
        }
        TagEnd::Table => {
            if let Some(tb) = ws.table.take() {
                let full_span = ws.line_index.span(tb.start, abs_end);
                let header_span = tb.header_span.unwrap_or(full_span);
                ws.out.tables.push(ParsedTable {
                    span: full_span,
                    header_span,
                });
            }
        }
        TagEnd::CodeBlock => {
            if let Some((start, fence_info)) = ws.code_block.take() {
                ws.out.code_blocks.push(ParsedCodeBlock {
                    span: ws.line_index.span(start, abs_end),
                    fence_info,
                });
            }
        }
        TagEnd::Link | TagEnd::Image => {
            ws.link_depth = ws.link_depth.saturating_sub(1);
        }
        TagEnd::FootnoteDefinition => {
            if let Some((label, start)) = ws.footnote_def.take() {
                let entry = ws.footnote_dup_counts.entry(label.clone()).or_insert(0);
                let duplicate_ordinal = *entry;
                *entry = entry.saturating_add(1);
                ws.out.footnote_defs.push(ParsedFootnoteDef {
                    span: ws.line_index.span(start, abs_end),
                    label,
                    duplicate_ordinal,
                });
            }
        }
        TagEnd::List(_) if ws.in_citations_section => {
            ws.citations_list_depth = ws.citations_list_depth.saturating_sub(1);
        }
        TagEnd::Item if ws.in_citations_section && ws.citations_list_depth == 1 => {
            if let Some(item_start) = ws.citation_item_start.take()
                && item_start <= rel_end
                && rel_end <= ws.body.len()
            {
                let raw = &ws.body[item_start..rel_end];
                let cleaned = strip_list_marker(raw);
                if !cleaned.is_empty() {
                    ws.legacy_items.push(cleaned);
                }
            }
        }
        _ => {}
    }
}

fn finalize_section_spans(
    headings: &mut [ParsedHeading],
    total_len: usize,
    line_index: &LineIndex,
) {
    for i in 0..headings.len() {
        let level = headings[i].level;
        let start = usize::try_from(headings[i].heading_span.byte_start).unwrap_or(total_len);
        let mut end = total_len;
        for next in &headings[i.saturating_add(1)..] {
            if next.level <= level {
                end = usize::try_from(next.heading_span.byte_start).unwrap_or(total_len);
                break;
            }
        }
        let end = end.max(usize::try_from(headings[i].heading_span.byte_end).unwrap_or(start));
        headings[i].section_span = line_index.span(start, end);
    }
}

fn heading_level_u8(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn collapse_heading_whitespace(raw: &str) -> String {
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
            out.push(ch);
        }
    }
    out
}

fn strip_list_marker(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))
        .unwrap_or(trimmed);
    stripped.trim().to_owned()
}

/// Buffers contiguous literal unescaped `Event::Text` spans outside code blocks and links so that
/// OKF §5.1 `[^source-id]` citations without a body `[^source-id]:` footnote definition are
/// still extracted (GFM `pulldown-cmark` only emits `Event::FootnoteReference` when defined).
fn record_plain_text_span(ws: &mut WalkState<'_>, text: &str, range: std::ops::Range<usize>) {
    if ws.code_block.is_some() || ws.link_depth > 0 {
        flush_text_run(ws);
        return;
    }
    let is_literal = ws.body.get(range.start..range.end) == Some(text);
    if !is_literal {
        flush_text_run(ws);
        return;
    }
    match ws.text_run {
        Some((start, end)) if end == range.start => {
            ws.text_run = Some((start, range.end));
        }
        Some(_) => {
            flush_text_run(ws);
            ws.text_run = Some((range.start, range.end));
        }
        None => {
            ws.text_run = Some((range.start, range.end));
        }
    }
}

fn is_backslash_escaped(bytes: &[u8], pos: usize) -> bool {
    let mut backslashes = 0usize;
    let mut cursor = pos;
    while cursor > 0 {
        cursor = cursor.saturating_sub(1);
        if bytes[cursor] == b'\\' {
            backslashes = backslashes.saturating_add(1);
        } else {
            break;
        }
    }
    (backslashes & 1) == 1
}

fn flush_text_run(ws: &mut WalkState<'_>) {
    let Some((run_start, run_end)) = ws.text_run.take() else {
        return;
    };
    assert!(run_start <= run_end && run_end <= ws.body.len());
    let body_bytes = ws.body.as_bytes();
    let slice = &ws.body[run_start..run_end];
    let bytes = slice.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let open_pos = run_start.saturating_add(i);
        if bytes[i] == b'['
            && bytes.get(i.saturating_add(1)) == Some(&b'^')
            && !is_backslash_escaped(body_bytes, open_pos)
        {
            let label_start = i.saturating_add(2);
            let mut j = label_start;
            while j < bytes.len() {
                let b = bytes[j];
                if b == b']'
                    || b == b'['
                    || b == b'^'
                    || b.is_ascii_whitespace()
                    || b == b'\r'
                    || b == b'\n'
                {
                    break;
                }
                j = j.saturating_add(1);
            }
            let close_pos = run_start.saturating_add(j);
            if j > label_start
                && bytes.get(j) == Some(&b']')
                && !is_backslash_escaped(body_bytes, close_pos)
            {
                let label = &slice[label_start..j];
                let abs_start = ws.body_offset.saturating_add(open_pos);
                let abs_end = ws.body_offset.saturating_add(close_pos.saturating_add(1));
                ws.out.footnote_refs.push(ParsedFootnoteRef {
                    span: ws.line_index.span(abs_start, abs_end),
                    label: label.to_owned(),
                });
                i = j.saturating_add(1);
                continue;
            }
        }
        i = i.saturating_add(1);
    }
}
