//! Local command-line client binary (`okf-search`) delegating exclusively to `okf-search` and
//! `okf-search-types`.

mod args;
mod render;
mod snapshot_io;

use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use okf_search::{
    AccessMode, BundleConfig, BundleKey, BundleRegistration, CliResultPayload, ConfigFile,
    DiagnosticsRequest, EntityId, ErrorCode, FreshnessMode, KnowledgeIndex, LineSpan,
    LookupRequest, MemoryIndex, OpenOptions, QueryFilters, QueryLimits, ReadRequest, ReadTarget,
    RelationsRequest, RelativePath, ResultContext, SearchOptions, SearchRequest,
    ShardedSnapshotOptions, SnapshotOptions, StatusRequest, StatusResult, Timestamp,
    limits::{
        DOCUMENT_BYTES_HARD_MAX, RESPONSE_BYTES_MAX, RESPONSE_BYTES_MIN,
        SHARD_TARGET_RAW_BYTES_DEFAULT, WIRE_SCHEMA_VERSION,
    },
};
use serde_json::{Map, Value, json};
use thiserror::Error;
use tracing_subscriber::EnvFilter;

use crate::args::{
    Cli, Command, DiagnosticsArgs, ExportArgs, ExportFormat, FilterArgs, ImportArgs, LookupArgs,
    ReadArgs, RelationsArgs, RemoveArgs, SearchArgs, UpsertArgs,
};
use crate::render::{EXIT_CODE_STALE, OutputFormat, emit_error, emit_result, exit_code_for_error};
use crate::snapshot_io::{
    read_sharded_bundle, read_snapshot_file, write_file_atomic, write_sharded_bundle,
};

/// Typed CLI error mapping cleanly to canonical `ErrorCode` and exit codes.
#[derive(Debug, Error)]
pub enum CliError {
    /// Operational or usage error with canonical wire `ErrorCode`.
    #[error("{message}")]
    Coded {
        /// Wire error code.
        code: ErrorCode,
        /// Human-readable error message.
        message: String,
    },
    /// Stale index detected while `--fail-if-stale` was enabled (exit code 3).
    #[error("stale index detected ({changed_count} changed files)")]
    StaleIndex {
        /// Number of drifted files observed.
        changed_count: u64,
    },
}

impl CliError {
    /// Creates an operational error with `code`.
    #[must_use]
    pub fn operational(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Coded {
            code,
            message: message.into(),
        }
    }

    /// Creates a usage/input error with `code`.
    #[must_use]
    pub fn usage(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Coded {
            code,
            message: message.into(),
        }
    }
}

impl From<okf_search::Error> for CliError {
    fn from(err: okf_search::Error) -> Self {
        Self::Coded {
            code: err.code(),
            message: err.to_string(),
        }
    }
}

impl From<okf_search::TypeError> for CliError {
    fn from(err: okf_search::TypeError) -> Self {
        Self::Coded {
            code: ErrorCode::InvalidRequest,
            message: err.to_string(),
        }
    }
}

enum Backend {
    Native(Box<KnowledgeIndex>),
    Snapshot {
        index: Box<MemoryIndex>,
        path: PathBuf,
    },
}

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().collect();
    let wants_json = raw_args
        .iter()
        .any(|a| a == "--json" || a == "--format=json")
        || raw_args
            .windows(2)
            .any(|w| w[0] == "--format" && w[1] == "json");

    let cli = match Cli::try_parse_from(&raw_args) {
        Ok(c) => c,
        Err(err) => {
            if err.use_stderr() {
                if wants_json {
                    emit_error(
                        OutputFormat::Json,
                        ErrorCode::InvalidRequest,
                        &err.to_string(),
                    );
                } else {
                    let _ = err.print();
                }
                return ExitCode::from(2);
            }
            let _ = err.print();
            return ExitCode::SUCCESS;
        }
    };

    init_tracing(cli.quiet, cli.verbose);
    let format = cli.output_format();

    match dispatch(&cli, format) {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::StaleIndex { changed_count }) => {
            emit_error(
                format,
                ErrorCode::SourceMismatch,
                &format!("index is stale ({changed_count} changed files)"),
            );
            ExitCode::from(EXIT_CODE_STALE)
        }
        Err(CliError::Coded { code, message }) => {
            emit_error(format, code, &message);
            exit_code_for_error(code)
        }
    }
}

fn init_tracing(quiet: bool, verbose: bool) {
    let level = if quiet {
        "error"
    } else if verbose {
        "debug"
    } else {
        "warn"
    };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(level));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .without_time()
        .try_init();
}

fn dispatch(cli: &Cli, format: OutputFormat) -> Result<(), CliError> {
    let as_of = parse_optional_timestamp(cli.as_of.as_deref())?;
    let freshness = resolve_freshness(cli);

    match &cli.command {
        Command::Init => cmd_init(cli, format, as_of),
        Command::Index => cmd_index_or_sync(cli, format, false),
        Command::Sync => cmd_index_or_sync(cli, format, true),
        Command::Upsert(args) => cmd_upsert(cli, args, format),
        Command::Remove(args) => cmd_remove(cli, args, format),
        Command::Export(args) => cmd_export(cli, args, format, as_of),
        Command::Import(args) => cmd_import(cli, args, format),
        Command::Status => cmd_status(cli, format, freshness, as_of),
        Command::Diagnostics(args) => cmd_diagnostics(cli, args, format, freshness, as_of),
        Command::Lookup(args) => cmd_lookup(cli, args, format, freshness, as_of),
        Command::Search(args) => cmd_search(cli, args, format, freshness, as_of),
        Command::Relations(args) => cmd_relations(cli, args, format, freshness, as_of),
        Command::Read(args) => cmd_read(cli, args, format, freshness, as_of),
    }
}

fn cmd_init(cli: &Cli, format: OutputFormat, as_of: Option<Timestamp>) -> Result<(), CliError> {
    if cli.read_only {
        return Err(CliError::usage(
            ErrorCode::ReadOnly,
            "cannot run `init` with --read-only",
        ));
    }
    let opts = build_open_options(cli)?;
    let store_dir = opts.resolved_store_dir();
    let cfg_path = cli.config.clone().unwrap_or_else(|| {
        cli.root
            .clone()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".okf-search")
            .join("config.toml")
    });
    let cfg = ConfigFile {
        store_dir: Some(store_dir.clone()),
        freshness: Some(opts.freshness),
        retain_source_text: Some(opts.retain_source_text),
        compat_root_fallback: Some(opts.compat_root_fallback),
        lenient_dates: Some(opts.lenient_dates),
        bundles: opts.bundles.clone(),
    };
    cfg.save_to_path(&cfg_path)?;

    let idx = KnowledgeIndex::open(opts)?;
    let status = execute_status_on_native(&idx, FreshnessMode::Unchecked, as_of)?;
    let mut req = Map::new();
    req.insert("config".to_owned(), json!(cfg_path.display().to_string()));
    req.insert("store".to_owned(), json!(store_dir.display().to_string()));
    emit_result(
        format,
        "init",
        req,
        CliResultPayload::Status(Box::new(status)),
    )
}

fn cmd_index_or_sync(cli: &Cli, format: OutputFormat, is_sync: bool) -> Result<(), CliError> {
    if cli.snapshot.is_some() {
        return Err(CliError::usage(
            ErrorCode::InvalidRequest,
            "`index` and `sync` operate on filesystem bundles, not --snapshot",
        ));
    }
    let opts = build_open_options(cli)?;
    let mut idx = KnowledgeIndex::open(opts)?;
    let report = if is_sync { idx.sync()? } else { idx.reindex()? };
    let cmd = if is_sync { "sync" } else { "index" };
    emit_result(
        format,
        cmd,
        Map::new(),
        CliResultPayload::Sync(Box::new(report)),
    )
}

fn cmd_upsert(cli: &Cli, args: &UpsertArgs, format: OutputFormat) -> Result<(), CliError> {
    if cli.read_only {
        return Err(CliError::usage(
            ErrorCode::ReadOnly,
            "cannot run `upsert` with --read-only",
        ));
    }
    let bundle_key = BundleKey::parse(&args.bundle_key)?;
    let rel_path = RelativePath::parse(&args.path)?;
    let content = read_upsert_content(args)?;

    let report = match open_backend(cli, true)? {
        Backend::Native(mut idx) => idx.upsert_document(&bundle_key, &rel_path, &content)?,
        Backend::Snapshot { mut index, path } => {
            let status = index.search().status(&StatusRequest::default())?;
            let already_registered = status
                .context
                .bundles
                .iter()
                .any(|b| b.bundle_key == bundle_key);
            if !already_registered {
                let reg = BundleRegistration::with_defaults(bundle_key.clone());
                index.register_bundle(reg)?;
            }
            let rep = index.upsert_document(&bundle_key, &rel_path, &content)?;
            let bytes = index.export_snapshot(SnapshotOptions::default())?;
            write_file_atomic(&path, &bytes)?;
            rep
        }
    };

    let mut req = Map::new();
    req.insert("bundle_key".to_owned(), json!(bundle_key.as_str()));
    req.insert("relative_path".to_owned(), json!(rel_path.as_str()));
    emit_result(
        format,
        "upsert",
        req,
        CliResultPayload::Sync(Box::new(report)),
    )
}

fn cmd_remove(cli: &Cli, args: &RemoveArgs, format: OutputFormat) -> Result<(), CliError> {
    if cli.read_only {
        return Err(CliError::usage(
            ErrorCode::ReadOnly,
            "cannot run `remove` with --read-only",
        ));
    }
    let bundle_key = BundleKey::parse(&args.bundle_key)?;
    let rel_path = RelativePath::parse(&args.path)?;

    let report = match open_backend(cli, false)? {
        Backend::Native(mut idx) => idx.remove_document(&bundle_key, &rel_path)?,
        Backend::Snapshot { mut index, path } => {
            let rep = index.remove_document(&bundle_key, &rel_path)?;
            let bytes = index.export_snapshot(SnapshotOptions::default())?;
            write_file_atomic(&path, &bytes)?;
            rep
        }
    };

    let mut req = Map::new();
    req.insert("bundle_key".to_owned(), json!(bundle_key.as_str()));
    req.insert("relative_path".to_owned(), json!(rel_path.as_str()));
    emit_result(
        format,
        "remove",
        req,
        CliResultPayload::Sync(Box::new(report)),
    )
}

fn cmd_export(
    cli: &Cli,
    args: &ExportArgs,
    format: OutputFormat,
    as_of: Option<Timestamp>,
) -> Result<(), CliError> {
    let backend = open_backend(cli, false)?;
    let include_source_text = !args.no_source;
    let compression = args.compression.into();

    let mut req = Map::new();
    req.insert(
        "output".to_owned(),
        json!(args.output.display().to_string()),
    );
    req.insert("include_source_text".to_owned(), json!(include_source_text));
    req.insert("compression".to_owned(), json!(compression));

    match args.export_format {
        ExportFormat::Single => {
            let opts = SnapshotOptions {
                include_source_text,
                compression,
            };
            let bytes = match &backend {
                Backend::Native(idx) => idx.export_snapshot(opts)?,
                Backend::Snapshot { index, .. } => index.export_snapshot(opts)?,
            };
            write_file_atomic(&args.output, &bytes)?;
            req.insert("format".to_owned(), json!("single"));
            req.insert("bytes_written".to_owned(), json!(bytes.len()));
        }
        ExportFormat::Sharded => {
            let opts = ShardedSnapshotOptions {
                include_source_text,
                include_deps: true,
                compression,
                target_shard_raw_bytes: args
                    .target_shard_bytes
                    .unwrap_or(SHARD_TARGET_RAW_BYTES_DEFAULT),
            };
            let bundle = match &backend {
                Backend::Native(idx) => idx.export_sharded_snapshot(opts)?,
                Backend::Snapshot { index, .. } => index.export_sharded_snapshot(opts)?,
            };
            write_sharded_bundle(&args.output, &bundle)?;
            req.insert("format".to_owned(), json!("sharded"));
            req.insert("shard_count".to_owned(), json!(bundle.shards.len()));
        }
    }

    let status = run_status_on_backend(&backend, FreshnessMode::Unchecked, as_of)?;
    emit_result(
        format,
        "export",
        req,
        CliResultPayload::Status(Box::new(status)),
    )
}

fn cmd_import(cli: &Cli, args: &ImportArgs, format: OutputFormat) -> Result<(), CliError> {
    if cli.read_only {
        return Err(CliError::usage(
            ErrorCode::ReadOnly,
            "cannot run `import` with --read-only",
        ));
    }
    let opts = build_open_options(cli)?;
    let store_dir = opts.resolved_store_dir();

    let idx = if args.input.is_dir()
        || args
            .input
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("osnm"))
    {
        let (manifest_bytes, frames) = read_sharded_bundle(&args.input)?;
        KnowledgeIndex::from_sharded_snapshot(&store_dir, &manifest_bytes, &frames, opts)?
    } else {
        let snap_bytes = read_snapshot_file(&args.input)?;
        KnowledgeIndex::from_snapshot(&store_dir, &snap_bytes, opts)?
    };

    let status = execute_status_on_native(&idx, FreshnessMode::Unchecked, None)?;
    let mut req = Map::new();
    req.insert("input".to_owned(), json!(args.input.display().to_string()));
    emit_result(
        format,
        "import",
        req,
        CliResultPayload::Status(Box::new(status)),
    )
}

fn cmd_status(
    cli: &Cli,
    format: OutputFormat,
    freshness: FreshnessMode,
    as_of: Option<Timestamp>,
) -> Result<(), CliError> {
    let backend = open_backend(cli, false)?;
    let status = run_status_on_backend(&backend, freshness, as_of)?;
    check_fail_if_stale(cli.fail_if_stale, &status.context)?;
    emit_result(
        format,
        "status",
        Map::new(),
        CliResultPayload::Status(Box::new(status)),
    )
}

fn cmd_diagnostics(
    cli: &Cli,
    args: &DiagnosticsArgs,
    format: OutputFormat,
    freshness: FreshnessMode,
    as_of: Option<Timestamp>,
) -> Result<(), CliError> {
    let backend = open_backend(cli, false)?;
    let bundle_keys: Vec<BundleKey> = args
        .bundle_keys
        .iter()
        .map(BundleKey::parse)
        .collect::<Result<_, _>>()?;
    let request = DiagnosticsRequest {
        bundle_keys,
        severities: args.severities.iter().copied().map(Into::into).collect(),
        codes: args.codes.clone(),
        limit: args.limit,
    };
    let result = with_service(&backend, freshness, as_of, |svc| svc.diagnostics(&request))?;
    check_fail_if_stale(cli.fail_if_stale, &result.context)?;
    emit_result(
        format,
        "diagnostics",
        request_to_map(&request),
        CliResultPayload::Diagnostics(Box::new(result)),
    )
}

fn cmd_lookup(
    cli: &Cli,
    args: &LookupArgs,
    format: OutputFormat,
    freshness: FreshnessMode,
    as_of: Option<Timestamp>,
) -> Result<(), CliError> {
    let backend = open_backend(cli, false)?;
    let request = LookupRequest {
        by: args.by.into(),
        value: args.value.clone(),
        filters: build_filters(&args.filters)?,
        limit: args.limit,
        as_of: as_of.clone(),
    };
    let result = with_service(&backend, freshness, as_of, |svc| svc.lookup(&request))?;
    check_fail_if_stale(cli.fail_if_stale, &result.context)?;
    emit_result(
        format,
        "lookup",
        request_to_map(&request),
        CliResultPayload::Lookup(Box::new(result)),
    )
}

fn cmd_search(
    cli: &Cli,
    args: &SearchArgs,
    format: OutputFormat,
    freshness: FreshnessMode,
    as_of: Option<Timestamp>,
) -> Result<(), CliError> {
    let backend = open_backend(cli, false)?;
    let options = SearchOptions {
        analysis: args.analysis.map(Into::into),
        ranking: args.ranking.map(Into::into),
        normalization: args.normalization.map(Into::into),
        phrase_gap: args.phrase_gap,
        near_window: args.near_window,
        ignore_case: args.ignore_case.then_some(true),
        navigation_credit: args.no_navigation_credit.then_some(false),
        relation_context: args.relation_context.map(Into::into),
        context_lines: args.context_lines,
        explain: args.explain.then_some(true),
        ..SearchOptions::default()
    };
    let limits = (args.limit.is_some() || args.max_bytes.is_some()).then_some(QueryLimits {
        limit: args.limit,
        max_bytes: args.max_bytes,
        ..QueryLimits::default()
    });
    let request = SearchRequest {
        query: args.query.clone(),
        intent: args.intent.map(Into::into),
        granularity: args.granularity.map(Into::into),
        detail: Some(args.detail.into()),
        filters: build_filters(&args.filters)?,
        options: Some(options),
        limits,
        as_of: as_of.clone(),
    };
    let req_map = request_to_map(&request);
    let mut exec_req = request;
    if format == OutputFormat::Json {
        let cap = json_payload_budget("search", &req_map, args.max_bytes);
        let lim = exec_req.limits.get_or_insert_with(QueryLimits::default);
        lim.max_bytes = Some(cap);
    }
    let result = with_service(&backend, freshness, as_of, |svc| svc.search(&exec_req))?;
    check_fail_if_stale(cli.fail_if_stale, &result.context)?;
    emit_result(
        format,
        "search",
        req_map,
        CliResultPayload::Search(Box::new(result)),
    )
}

fn cmd_relations(
    cli: &Cli,
    args: &RelationsArgs,
    format: OutputFormat,
    freshness: FreshnessMode,
    as_of: Option<Timestamp>,
) -> Result<(), CliError> {
    let backend = open_backend(cli, false)?;
    let seed_id = EntityId::parse(&args.entity_id)?;
    let request = RelationsRequest {
        seed_id,
        direction: args.direction.map(Into::into),
        kinds: args.kinds.iter().copied().map(Into::into).collect(),
        field_roles: args.field_roles.iter().copied().map(Into::into).collect(),
        target_states: args.target_states.iter().copied().map(Into::into).collect(),
        depth: args.depth,
        filters: build_filters(&args.filters)?,
        limits: None,
        as_of: as_of.clone(),
    };
    let result = with_service(&backend, freshness, as_of, |svc| svc.relations(&request))?;
    check_fail_if_stale(cli.fail_if_stale, &result.context)?;
    emit_result(
        format,
        "relations",
        request_to_map(&request),
        CliResultPayload::Relations(Box::new(result)),
    )
}

fn cmd_read(
    cli: &Cli,
    args: &ReadArgs,
    format: OutputFormat,
    freshness: FreshnessMode,
    as_of: Option<Timestamp>,
) -> Result<(), CliError> {
    let backend = open_backend(cli, false)?;
    let lines = parse_line_span(args.lines.as_deref())?;
    let target = parse_read_target(args, lines)?;
    let request = ReadRequest {
        target,
        context_lines: args.context_lines,
        max_bytes: args.max_bytes,
        as_of: as_of.clone(),
    };
    let req_map = request_to_map(&request);
    let mut exec_req = request;
    if format == OutputFormat::Json {
        exec_req.max_bytes = Some(json_payload_budget("read", &req_map, args.max_bytes));
    }
    let result = with_service(&backend, freshness, as_of, |svc| svc.read(&exec_req))?;
    check_fail_if_stale(cli.fail_if_stale, &result.context)?;
    emit_result(
        format,
        "read",
        req_map,
        CliResultPayload::Read(Box::new(result)),
    )
}

fn open_backend(cli: &Cli, allow_create_snapshot: bool) -> Result<Backend, CliError> {
    if let Some(snap_path) = &cli.snapshot {
        let index = if snap_path.exists() {
            let bytes = read_snapshot_file(snap_path)?;
            MemoryIndex::from_snapshot(&bytes)?
        } else if allow_create_snapshot && !cli.read_only {
            MemoryIndex::new()
        } else {
            return Err(CliError::operational(
                ErrorCode::NotIndexed,
                format!("snapshot file '{}' does not exist", snap_path.display()),
            ));
        };
        return Ok(Backend::Snapshot {
            index: Box::new(index),
            path: snap_path.clone(),
        });
    }
    let opts = build_open_options(cli)?;
    let idx = KnowledgeIndex::open(opts)?;
    Ok(Backend::Native(Box::new(idx)))
}

fn build_open_options(cli: &Cli) -> Result<OpenOptions, CliError> {
    let mut opts = load_base_config_options(cli)?;

    if !cli.bundles.is_empty() {
        let mut parsed = Vec::with_capacity(cli.bundles.len());
        for spec in &cli.bundles {
            let Some((key_raw, dir_raw)) = spec.split_once('=') else {
                return Err(CliError::usage(
                    ErrorCode::InvalidConfig,
                    format!("--bundle must have form KEY=DIR, got '{spec}'"),
                ));
            };
            let key = BundleKey::parse(key_raw)?;
            parsed.push(BundleConfig::from_root(key, PathBuf::from(dir_raw)));
        }
        opts.bundles = parsed;
    } else if opts.bundles.is_empty()
        && let Some(root) = &cli.root
    {
        let key = BundleKey::parse("default")?;
        opts.bundles = vec![BundleConfig::from_root(key, root.clone())];
    } else if opts.bundles.is_empty() && cli.store.is_none() {
        let key = BundleKey::parse("default")?;
        opts.bundles = vec![BundleConfig::from_root(key, PathBuf::from("."))];
    }

    if let Some(store) = &cli.store {
        opts.store_dir = Some(store.clone());
    }
    opts.access = if cli.read_only {
        AccessMode::ReadOnly
    } else {
        AccessMode::ReadWrite
    };
    opts.freshness = resolve_freshness(cli);
    opts.show_host_paths = cli.show_host_paths;
    Ok(opts)
}

fn load_base_config_options(cli: &Cli) -> Result<OpenOptions, CliError> {
    if let Some(cfg_path) = &cli.config {
        if matches!(cli.command, Command::Init) && !cfg_path.exists() {
            return Ok(OpenOptions::default());
        }
        let cfg = ConfigFile::load_from_path(cfg_path)?;
        return Ok(cfg.into_open_options());
    }
    let default_cfg = cli
        .root
        .clone()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".okf-search")
        .join("config.toml");
    if cli.bundles.is_empty() && cli.store.is_none() && default_cfg.is_file() {
        let cfg = ConfigFile::load_from_path(&default_cfg)?;
        return Ok(cfg.into_open_options());
    }
    Ok(OpenOptions::default())
}

fn resolve_freshness(cli: &Cli) -> FreshnessMode {
    if let Some(f) = cli.freshness {
        return f.into();
    }
    if cli.snapshot.is_some() {
        FreshnessMode::Unchecked
    } else {
        FreshnessMode::Metadata
    }
}

fn with_service<T>(
    backend: &Backend,
    freshness: FreshnessMode,
    as_of: Option<Timestamp>,
    f: impl FnOnce(okf_search::SearchService<'_>) -> okf_search::Result<T>,
) -> Result<T, CliError> {
    let svc = match backend {
        Backend::Native(idx) => idx.search(),
        Backend::Snapshot { index, .. } => index.search(),
    };
    let svc = svc.with_freshness(freshness);
    let svc = match as_of {
        Some(ts) => svc.with_as_of(ts),
        None => svc,
    };
    f(svc).map_err(Into::into)
}

fn execute_status_on_native(
    idx: &KnowledgeIndex,
    freshness: FreshnessMode,
    as_of: Option<Timestamp>,
) -> Result<StatusResult, CliError> {
    let req = StatusRequest {
        freshness: Some(freshness),
        as_of: as_of.clone(),
    };
    let svc = idx.search().with_freshness(freshness);
    let svc = match as_of {
        Some(ts) => svc.with_as_of(ts),
        None => svc,
    };
    svc.status(&req).map_err(Into::into)
}

fn run_status_on_backend(
    backend: &Backend,
    freshness: FreshnessMode,
    as_of: Option<Timestamp>,
) -> Result<StatusResult, CliError> {
    let req = StatusRequest {
        freshness: Some(freshness),
        as_of: as_of.clone(),
    };
    with_service(backend, freshness, as_of, |svc| svc.status(&req))
}

fn check_fail_if_stale(fail_if_stale: bool, context: &ResultContext) -> Result<(), CliError> {
    if fail_if_stale && context.staleness.changed_count > 0 {
        return Err(CliError::StaleIndex {
            changed_count: context.staleness.changed_count,
        });
    }
    Ok(())
}

fn build_filters(args: &FilterArgs) -> Result<Option<QueryFilters>, CliError> {
    let bundle_keys: Vec<BundleKey> = args
        .bundle_keys
        .iter()
        .map(BundleKey::parse)
        .collect::<Result<_, _>>()?;
    let filters = QueryFilters {
        bundle_keys,
        path_glob: args.path_glob.clone(),
        entity_kinds: args.entity_kinds.iter().copied().map(Into::into).collect(),
        concept_types: args.concept_types.clone(),
        resource: args.resource.clone(),
        tags_any: args.tags_any.clone(),
        tags_all: args.tags_all.clone(),
        lifecycle_statuses: args.lifecycle_statuses.clone(),
        trust_tiers: args.trust_tiers.iter().copied().map(Into::into).collect(),
        verification_valid: args.verification_valid,
        staleness: args.staleness.iter().copied().map(Into::into).collect(),
    };
    let is_empty = filters == QueryFilters::default();
    Ok((!is_empty).then_some(filters))
}

fn read_upsert_content(args: &UpsertArgs) -> Result<String, CliError> {
    if let Some(path) = &args.file {
        return fs::read_to_string(path).map_err(|e| {
            CliError::operational(
                ErrorCode::IoError,
                format!("failed reading upsert file '{}': {e}", path.display()),
            )
        });
    }
    if args.stdin {
        let cap_plus_one = DOCUMENT_BYTES_HARD_MAX.saturating_add(1);
        let mut raw = Vec::new();
        io::stdin()
            .take(cap_plus_one)
            .read_to_end(&mut raw)
            .map_err(|e| {
                CliError::operational(ErrorCode::IoError, format!("failed reading stdin: {e}"))
            })?;
        let read_len = u64::try_from(raw.len()).unwrap_or(u64::MAX);
        if read_len > DOCUMENT_BYTES_HARD_MAX {
            return Err(CliError::usage(
                ErrorCode::InvalidRequest,
                format!(
                    "stdin document exceeds DOCUMENT_BYTES_HARD_MAX ({DOCUMENT_BYTES_HARD_MAX})"
                ),
            ));
        }
        return String::from_utf8(raw).map_err(|e| {
            CliError::usage(
                ErrorCode::InvalidRequest,
                format!("stdin document is not valid UTF-8: {e}"),
            )
        });
    }
    Err(CliError::usage(
        ErrorCode::InvalidRequest,
        "`upsert` requires either --file <PATH> or --stdin",
    ))
}

fn parse_optional_timestamp(raw: Option<&str>) -> Result<Option<Timestamp>, CliError> {
    match raw {
        Some(s) => Ok(Some(Timestamp::parse(s)?)),
        None => Ok(None),
    }
}

fn parse_line_span(raw: Option<&str>) -> Result<Option<LineSpan>, CliError> {
    let Some(spec) = raw else {
        return Ok(None);
    };
    let (start, end) = if let Some((a, b)) = spec.split_once("..") {
        let s: u32 = a.parse().map_err(|_| {
            CliError::usage(
                ErrorCode::InvalidRequest,
                format!("invalid start line in --lines '{spec}'"),
            )
        })?;
        let e: u32 = b.parse().map_err(|_| {
            CliError::usage(
                ErrorCode::InvalidRequest,
                format!("invalid end line in --lines '{spec}'"),
            )
        })?;
        (s, e)
    } else {
        let n: u32 = spec.parse().map_err(|_| {
            CliError::usage(
                ErrorCode::InvalidRequest,
                format!("invalid --lines value '{spec}' (expected N or START..END)"),
            )
        })?;
        (n, n)
    };
    Ok(Some(LineSpan::new(start, end)?))
}

fn parse_read_target(args: &ReadArgs, lines: Option<LineSpan>) -> Result<ReadTarget, CliError> {
    if let (Some(bk), Some(p)) = (&args.bundle_key, &args.path) {
        return Ok(ReadTarget::Coordinates {
            bundle_key: BundleKey::parse(bk)?,
            relative_path: RelativePath::parse(p)?,
            lines,
        });
    }
    if args.bundle_key.is_some() || args.path.is_some() {
        return Err(CliError::usage(
            ErrorCode::InvalidRequest,
            "`read` requires both --bundle and --path when using explicit coordinate flags",
        ));
    }
    let Some(raw) = &args.target else {
        return Err(CliError::usage(
            ErrorCode::InvalidRequest,
            "`read` requires <ENTITY_ID | BUNDLE:PATH> or --bundle <K> --path <P>",
        ));
    };
    if let Ok(entity_id) = EntityId::parse(raw) {
        if lines.is_some() {
            return Err(CliError::usage(
                ErrorCode::InvalidRequest,
                "--lines is only valid with document coordinates, not opaque EntityId",
            ));
        }
        return Ok(ReadTarget::Entity { entity_id });
    }
    if let Some((bk, p)) = raw.split_once(':') {
        return Ok(ReadTarget::Coordinates {
            bundle_key: BundleKey::parse(bk)?,
            relative_path: RelativePath::parse(p)?,
            lines,
        });
    }
    Err(CliError::usage(
        ErrorCode::InvalidRequest,
        format!("invalid read target '{raw}' (expected EntityId or <bundle>:<path>)"),
    ))
}

fn request_to_map<T: serde::Serialize>(req: &T) -> Map<String, Value> {
    match serde_json::to_value(req) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// Computes inner payload `max_bytes` leaving room for the outer `CliEnvelope` wrapper so
/// compact JSON output never exceeds `RESPONSE_BYTES_MAX`.
fn json_payload_budget(command: &str, request: &Map<String, Value>, user_cap: Option<u64>) -> u64 {
    let shell = json!({
        "schema_version": WIRE_SCHEMA_VERSION,
        "command": command,
        "request": request,
        "result": null,
    });
    let overhead =
        serde_json::to_vec(&shell).map_or(256, |v| u64::try_from(v.len()).unwrap_or(256));
    let max_inner = RESPONSE_BYTES_MAX
        .saturating_sub(overhead)
        .max(RESPONSE_BYTES_MIN);
    match user_cap {
        Some(requested) => requested.min(max_inner),
        None => max_inner,
    }
}

#[cfg(test)]
mod tests {
    use super::Cli;
    use clap::CommandFactory;

    #[test]
    fn clap_command_definition_has_no_flag_conflicts() {
        Cli::command().debug_assert();
    }
}
