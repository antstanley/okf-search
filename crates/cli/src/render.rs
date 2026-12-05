//! Text renderer, bounded compact JSON `CliEnvelope` serializer, and deterministic exit-code
//! mapping for `okf-search-cli`.

use std::io::{self, Write};
use std::process::ExitCode;

use okf_search::{
    CliEnvelope, CliResultPayload, CountPrecision, DiagnosticsResult, ErrorCode, ErrorEnvelope,
    LookupResult, ReadResult, RelationsResult, SearchItem, SearchResult, StatusResult, SyncReport,
    limits::{RESPONSE_BYTES_MAX, WIRE_SCHEMA_VERSION},
};
use serde_json::{Map, Value};

use crate::CliError;

/// CLI output rendering mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputFormat {
    /// Concise human-readable terminal text.
    Text,
    /// Single compact JSON `CliEnvelope` on stdout (`ErrorEnvelope` on stderr on error).
    Json,
}

/// Process exit code when `--fail-if-stale` detects live source drift.
pub(crate) const EXIT_CODE_STALE: u8 = 3;

/// Maps a canonical wire `ErrorCode` to the documented CLI process exit code (`1`, `2`, `4`, `5`).
pub(crate) fn exit_code_for_error(code: ErrorCode) -> ExitCode {
    match code {
        ErrorCode::NotIndexed => ExitCode::from(4),
        ErrorCode::IncompatibleIndex => ExitCode::from(5),
        ErrorCode::InvalidRequest
        | ErrorCode::InvalidConfig
        | ErrorCode::AmbiguousEntity
        | ErrorCode::ResultBudgetExceeded
        | ErrorCode::ReadOnly => ExitCode::from(2),
        ErrorCode::IoError
        | ErrorCode::CorruptStore
        | ErrorCode::CorruptSnapshot
        | ErrorCode::SourceUnavailable
        | ErrorCode::SourceMismatch
        | ErrorCode::Cancelled
        | ErrorCode::DeadlineExceeded
        | ErrorCode::IncompleteMaintenance
        | ErrorCode::IndeterminateCommit
        | ErrorCode::NotFound => ExitCode::from(1),
    }
}

/// Emits one formatted command result to stdout, enforcing `RESPONSE_BYTES_MAX` under JSON mode.
pub(crate) fn emit_result(
    format: OutputFormat,
    command: &str,
    request: Map<String, Value>,
    payload: CliResultPayload,
) -> Result<(), CliError> {
    assert_ne!(command.trim(), "");
    let mut stdout = io::stdout().lock();
    match format {
        OutputFormat::Json => {
            let envelope = CliEnvelope {
                schema_version: WIRE_SCHEMA_VERSION,
                command: command.to_owned(),
                request,
                result: payload,
            };
            let json = serde_json::to_string(&envelope).map_err(|e| {
                CliError::operational(
                    ErrorCode::IoError,
                    format!("failed serializing CliEnvelope: {e}"),
                )
            })?;
            let byte_len = u64::try_from(json.len()).unwrap_or(u64::MAX);
            if byte_len > RESPONSE_BYTES_MAX {
                return Err(CliError::usage(
                    ErrorCode::ResultBudgetExceeded,
                    format!(
                        "serialized CLI JSON response ({byte_len} bytes) exceeds RESPONSE_BYTES_MAX ({RESPONSE_BYTES_MAX})"
                    ),
                ));
            }
            writeln!(stdout, "{json}").map_err(|e| stdout_io_err(&e))?;
        }
        OutputFormat::Text => {
            render_text(&mut stdout, command, &payload).map_err(|e| stdout_io_err(&e))?;
        }
    }
    Ok(())
}

/// Emits a structured `ErrorEnvelope` JSON document (or prefixed text line) to stderr and nothing
/// to stdout.
pub(crate) fn emit_error(format: OutputFormat, code: ErrorCode, message: &str) {
    let mut stderr = io::stderr().lock();
    match format {
        OutputFormat::Json => {
            let env = ErrorEnvelope::new(code, message);
            let line = serde_json::to_string(&env).unwrap_or_else(|_| {
                r#"{"code":"io_error","message":"failed serializing error envelope"}"#.to_owned()
            });
            let _ = writeln!(stderr, "{line}");
        }
        OutputFormat::Text => {
            let _ = writeln!(stderr, "error[{}]: {message}", code.as_str());
        }
    }
}

fn render_text(out: &mut impl Write, command: &str, payload: &CliResultPayload) -> io::Result<()> {
    match payload {
        CliResultPayload::Status(s) => render_status(out, command, s),
        CliResultPayload::Sync(r) => render_sync(out, command, r),
        CliResultPayload::Lookup(l) => render_lookup(out, l),
        CliResultPayload::Search(s) => render_search(out, s),
        CliResultPayload::Relations(r) => render_relations(out, r),
        CliResultPayload::Read(r) => render_read(out, r),
        CliResultPayload::Diagnostics(d) => render_diagnostics(out, d),
    }
}

fn render_status(out: &mut impl Write, command: &str, s: &StatusResult) -> io::Result<()> {
    writeln!(out, "{command}: indexed={}", s.indexed)?;
    if let Some(gen_info) = &s.generation {
        writeln!(
            out,
            "  generation={} docs={} concepts={} sections={} sources={} edges={} artifacts={} diagnostics={}",
            gen_info.generation_id,
            gen_info.counts.documents,
            gen_info.counts.concepts,
            gen_info.counts.sections,
            gen_info.counts.sources,
            gen_info.counts.edges,
            gen_info.counts.artifacts,
            gen_info.counts.diagnostics,
        )?;
        writeln!(out, "  coverage.complete={}", gen_info.coverage.complete)?;
    }
    writeln!(
        out,
        "  stale={} changed_count={}",
        s.context.staleness.changed_count > 0,
        s.context.staleness.changed_count
    )?;
    Ok(())
}

fn render_sync(out: &mut impl Write, command: &str, r: &SyncReport) -> io::Result<()> {
    writeln!(
        out,
        "{command}: generation={} parsed={} rebound={} retained={} removed={} quarantined={} docs={} concepts={}",
        r.generation_id,
        r.parsed_documents,
        r.rebound_documents,
        r.retained_documents,
        r.removed_documents,
        r.quarantined_documents,
        r.counts.documents,
        r.counts.concepts,
    )
}

fn render_lookup(out: &mut impl Write, l: &LookupResult) -> io::Result<()> {
    writeln!(
        out,
        "lookup: {} matches (ambiguous={})",
        format_count(l.total_matches),
        l.ambiguous
    )?;
    for item in &l.items {
        render_item_summary(out, item)?;
    }
    Ok(())
}

fn render_search(out: &mut impl Write, s: &SearchResult) -> io::Result<()> {
    writeln!(
        out,
        "search: {} items (total={})",
        s.items.len(),
        format_count(s.total_matches)
    )?;
    for item in &s.items {
        render_item_summary(out, item)?;
        for ex in &item.excerpts {
            let preview = ex.text.lines().next().unwrap_or("");
            writeln!(
                out,
                "    L{}-{}: {preview}",
                ex.span.start_line, ex.span.end_line
            )?;
        }
    }
    Ok(())
}

fn render_item_summary(out: &mut impl Write, item: &SearchItem) -> io::Result<()> {
    let score_str = item
        .score
        .map(|sc| format!(" score={sc:.3}"))
        .unwrap_or_default();
    writeln!(
        out,
        "  [{}] {}:{} — {}{score_str}",
        item.entity_id, item.bundle_key, item.relative_path, item.title
    )
}

fn render_relations(out: &mut impl Write, r: &RelationsResult) -> io::Result<()> {
    writeln!(
        out,
        "relations: seed={} nodes={} edges={} occurrences={}",
        r.seed_id,
        r.nodes.len(),
        r.edges.len(),
        r.occurrences.len()
    )?;
    for edge in &r.edges {
        writeln!(
            out,
            "  {} --({:?}/{:?})--> {} (x{})",
            edge.from_id, edge.kind, edge.target_state, edge.to_display, edge.occurrence_count
        )?;
    }
    Ok(())
}

fn render_read(out: &mut impl Write, r: &ReadResult) -> io::Result<()> {
    for ex in &r.excerpts {
        writeln!(
            out,
            "# {}:{} L{}-{} ({})",
            ex.bundle_key, ex.relative_path, ex.span.start_line, ex.span.end_line, ex.source_hash
        )?;
        writeln!(out, "{}", ex.text)?;
    }
    Ok(())
}

fn render_diagnostics(out: &mut impl Write, d: &DiagnosticsResult) -> io::Result<()> {
    writeln!(
        out,
        "diagnostics: {} shown (total={})",
        d.diagnostics.len(),
        format_count(d.total_diagnostics)
    )?;
    for diag in &d.diagnostics {
        let loc = diag
            .relative_path
            .as_ref()
            .map_or_else(|| "-".to_owned(), |p| p.as_str().to_owned());
        writeln!(
            out,
            "  [{:?}] {} ({loc}): {}",
            diag.severity, diag.code, diag.message
        )?;
    }
    Ok(())
}

fn format_count(count: CountPrecision) -> String {
    match count {
        CountPrecision::Exact { value } => value.to_string(),
        CountPrecision::AtLeast { value } => format!(">={value}"),
        CountPrecision::Unknown => "unknown".to_owned(),
    }
}

fn stdout_io_err(err: &io::Error) -> CliError {
    CliError::operational(ErrorCode::IoError, format!("failed writing stdout: {err}"))
}
