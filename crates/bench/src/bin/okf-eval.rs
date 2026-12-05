//! Deterministic IR and attribution accuracy evaluator binary (`okf-eval`) outputting canonical
//! `AccuracyRunReport` JSON and per-family regression diffs.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use clap::{Parser, Subcommand, ValueEnum};
use okf_search::{
    AccuracyQuery, AccuracyRunReport, BundleConfig, BundleKey, EvalSplit, KnowledgeIndex,
    OpenOptions, Timestamp,
};
use okf_search_bench::metrics::{EvalArm, EvalRunConfig, diff_reports, evaluate_suite};
use okf_search_bench::oracle::scan_corpus_oracle;
use okf_search_bench::{
    BenchError, CorpusScale, resolve_corpus_root, select_stratified_subset, stage_subset_tempdir,
};
use tempfile::TempDir;

#[derive(Debug, Parser)]
#[command(
    name = "okf-eval",
    about = "Deterministic accuracy evaluator for okf-search"
)]
struct Cli {
    #[command(subcommand)]
    command: EvalCommand,
}

#[derive(Debug, Subcommand)]
enum EvalCommand {
    /// Run an evaluation suite and emit canonical `AccuracyRunReport` JSON.
    Run {
        /// Path to ground-truth `AccuracyQuery[]` JSON file.
        #[arg(long)]
        queries: PathBuf,
        /// Optional corpus directory (defaults to `OKF_BENCH_CORPUS` or `../inkling-research-graph`).
        #[arg(long)]
        corpus: Option<PathBuf>,
        /// Equal-budget ablation arm (`auto`, `metadata_only`, `body_only`, `bm25f`, `identifiers`,
        /// `no_nav_credit`, `relation_links`, `relation_citations`, `relation_both`, `literal_baseline`).
        #[arg(long, default_value = "auto")]
        arm: String,
        /// Evaluation split (`dev` or `held_out`).
        #[arg(long, value_enum, default_value_t = CliSplit::Dev)]
        split: CliSplit,
        /// Stratified corpus scale (`100`, `1k`, `5k`, `full`).
        #[arg(long, value_enum, default_value_t = CliScale::Full)]
        scale: CliScale,
        /// Optional persistent store directory (reuses an existing indexed generation when present).
        #[arg(long)]
        store: Option<PathBuf>,
        /// Optional output JSON file path (writes to stdout when omitted).
        #[arg(long, short = 'o')]
        output: Option<PathBuf>,
    },
    /// Run all 10 equal-budget ablation arms over one pinned index, writing `<arm>.json` files.
    Ablation {
        /// Path to ground-truth `AccuracyQuery[]` JSON file.
        #[arg(long)]
        queries: PathBuf,
        /// Optional corpus directory (defaults to `OKF_BENCH_CORPUS` or `../inkling-research-graph`).
        #[arg(long)]
        corpus: Option<PathBuf>,
        /// Evaluation split (`dev` or `held_out`).
        #[arg(long, value_enum, default_value_t = CliSplit::Dev)]
        split: CliSplit,
        /// Stratified corpus scale (`100`, `1k`, `5k`, `full`).
        #[arg(long, value_enum, default_value_t = CliScale::Full)]
        scale: CliScale,
        /// Optional persistent store directory (reused if already indexed).
        #[arg(long)]
        store: Option<PathBuf>,
        /// Directory where per-arm `<arm>.json` reports are written.
        #[arg(long, short = 'o')]
        output_dir: PathBuf,
    },
    /// Compare baseline and candidate `AccuracyRunReport` JSON files per family.
    Diff {
        /// Baseline `AccuracyRunReport` JSON file.
        baseline: PathBuf,
        /// Candidate `AccuracyRunReport` JSON file.
        candidate: PathBuf,
        /// Regression tolerance (default `0.005`).
        #[arg(long, default_value_t = 0.005)]
        tolerance: f64,
    },
    /// Run the independent parser-free corpus citation oracle over a corpus.
    Oracle {
        /// Corpus directory to scan.
        #[arg(long)]
        corpus: Option<PathBuf>,
        /// Stratified scale tier.
        #[arg(long, value_enum, default_value_t = CliScale::Scale100)]
        scale: CliScale,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliSplit {
    Dev,
    #[value(name = "held_out")]
    HeldOut,
}

impl From<CliSplit> for EvalSplit {
    fn from(value: CliSplit) -> Self {
        match value {
            CliSplit::Dev => Self::Dev,
            CliSplit::HeldOut => Self::HeldOut,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliScale {
    #[value(name = "100")]
    Scale100,
    #[value(name = "1k")]
    Scale1k,
    #[value(name = "5k")]
    Scale5k,
    Full,
}

impl From<CliScale> for CorpusScale {
    fn from(value: CliScale) -> Self {
        match value {
            CliScale::Scale100 => Self::Scale100,
            CliScale::Scale1k => Self::Scale1k,
            CliScale::Scale5k => Self::Scale5k,
            CliScale::Full => Self::Full,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(err) => {
            let _ = writeln!(io::stderr().lock(), "okf-eval error: {err}");
            ExitCode::from(1)
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode, BenchError> {
    match cli.command {
        EvalCommand::Run {
            queries,
            corpus,
            arm,
            split,
            scale,
            store,
            output,
        } => cmd_run(
            &queries,
            corpus,
            &arm,
            split.into(),
            scale.into(),
            store,
            output,
        ),
        EvalCommand::Ablation {
            queries,
            corpus,
            split,
            scale,
            store,
            output_dir,
        } => cmd_ablation(
            &queries,
            corpus,
            split.into(),
            scale.into(),
            store,
            &output_dir,
        ),
        EvalCommand::Diff {
            baseline,
            candidate,
            tolerance,
        } => cmd_diff(&baseline, &candidate, tolerance),
        EvalCommand::Oracle { corpus, scale } => cmd_oracle(corpus, scale.into()),
    }
}

#[allow(clippy::too_many_arguments)]
fn cmd_run(
    queries: &Path,
    corpus: Option<PathBuf>,
    arm: &str,
    split: EvalSplit,
    scale: CorpusScale,
    store: Option<PathBuf>,
    output: Option<PathBuf>,
) -> Result<ExitCode, BenchError> {
    let parsed_arm = EvalArm::parse(arm)?;
    let suite: Vec<AccuracyQuery> = serde_json::from_str(&fs::read_to_string(queries)?)?;
    let revision = suite
        .first()
        .map_or_else(|| "unknown".to_owned(), |q| q.corpus_revision.clone());

    let (corpus_name, _staged_guard, _store_guard, idx) =
        open_or_index_corpus(corpus, scale, store)?;
    let as_of = Timestamp::parse("2026-12-05T00:00:00Z")?;
    let svc = idx
        .search()
        .with_as_of(as_of)
        .with_freshness(okf_search::FreshnessMode::Unchecked);
    let eval_start = Instant::now();
    let mut report = evaluate_suite(
        &svc,
        &suite,
        EvalRunConfig {
            corpus_name: &corpus_name,
            corpus_revision: &revision,
            arm: parsed_arm,
            split,
            elapsed_ms: 0,
        },
    )?;
    report.elapsed_ms = u64::try_from(eval_start.elapsed().as_millis()).unwrap_or(u64::MAX);

    let json = serde_json::to_string_pretty(&report)?;
    if let Some(out_path) = output {
        fs::write(&out_path, format!("{json}\n"))?;
    } else {
        writeln!(io::stdout().lock(), "{json}")?;
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_ablation(
    queries: &Path,
    corpus: Option<PathBuf>,
    split: EvalSplit,
    scale: CorpusScale,
    store: Option<PathBuf>,
    output_dir: &Path,
) -> Result<ExitCode, BenchError> {
    let suite: Vec<AccuracyQuery> = serde_json::from_str(&fs::read_to_string(queries)?)?;
    let revision = suite
        .first()
        .map_or_else(|| "unknown".to_owned(), |q| q.corpus_revision.clone());
    fs::create_dir_all(output_dir)?;

    let (corpus_name, _staged_guard, _store_guard, idx) =
        open_or_index_corpus(corpus, scale, store)?;
    let as_of = Timestamp::parse("2026-12-05T00:00:00Z")?;
    let svc = idx
        .search()
        .with_as_of(as_of)
        .with_freshness(okf_search::FreshnessMode::Unchecked);

    let mut out = io::stdout().lock();
    for &arm in EvalArm::ALL {
        let eval_start = Instant::now();
        let mut report = evaluate_suite(
            &svc,
            &suite,
            EvalRunConfig {
                corpus_name: &corpus_name,
                corpus_revision: &revision,
                arm,
                split,
                elapsed_ms: 0,
            },
        )?;
        report.elapsed_ms = u64::try_from(eval_start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let file = output_dir.join(format!("{}.json", arm.as_str()));
        fs::write(
            &file,
            format!("{}\n", serde_json::to_string_pretty(&report)?),
        )?;
        writeln!(
            out,
            "{:<20} hit@1={:.3} hit@3={:.3} hit@8={:.3} mrr@10={:.3} ndcg@10={:.3} reg={:.3} attr_p={:.3} attr_r={:.3} bytes={:.0} ms={}",
            arm.as_str(),
            report.overall.hit_at_1,
            report.overall.hit_at_3,
            report.overall.hit_at_8,
            report.overall.mrr_at_10,
            report.overall.ndcg_at_10,
            report.overall.region_recall,
            report.overall.attribution_precision,
            report.overall.attribution_recall,
            report.overall.mean_bytes_to_evidence,
            report.elapsed_ms,
        )?;
    }
    Ok(ExitCode::SUCCESS)
}

fn open_or_index_corpus(
    corpus: Option<PathBuf>,
    scale: CorpusScale,
    store: Option<PathBuf>,
) -> Result<(String, Option<TempDir>, Option<TempDir>, KnowledgeIndex), BenchError> {
    let (corpus_name, corpus_root) = resolve_named_corpus(corpus);
    let (staged_guard, effective_root) = if scale == CorpusScale::Full {
        (None, corpus_root)
    } else {
        let subset = select_stratified_subset(&corpus_root, scale)?;
        let staged = stage_subset_tempdir(&corpus_root, &subset)?;
        let p = staged.path().to_path_buf();
        (Some(staged), p)
    };

    let (store_guard, store_path) = if let Some(p) = store {
        (None, p)
    } else {
        let tmp = TempDir::new()?;
        let p = tmp.path().to_path_buf();
        (Some(tmp), p)
    };
    let bk = BundleKey::parse("corpus")?;
    let opts = OpenOptions {
        bundles: vec![BundleConfig::from_root(bk, effective_root)],
        store_dir: Some(store_path),
        ..OpenOptions::default()
    };
    let mut idx = KnowledgeIndex::open(opts)?;
    let already_indexed = idx
        .search()
        .with_freshness(okf_search::FreshnessMode::Unchecked)
        .status(&okf_search::StatusRequest::default())
        .is_ok_and(|s| s.indexed);
    if !already_indexed {
        idx.reindex()?;
    }
    Ok((corpus_name, staged_guard, store_guard, idx))
}

fn cmd_diff(baseline: &Path, candidate: &Path, tolerance: f64) -> Result<ExitCode, BenchError> {
    if !tolerance.is_finite() || tolerance < 0.0 {
        return Err(BenchError::Invalid(format!(
            "tolerance must be a finite non-negative number, got {tolerance}"
        )));
    }
    let base: AccuracyRunReport = serde_json::from_str(&fs::read_to_string(baseline)?)?;
    let cand: AccuracyRunReport = serde_json::from_str(&fs::read_to_string(candidate)?)?;
    let regressions = diff_reports(&base, &cand, tolerance);
    if regressions.is_empty() {
        writeln!(
            io::stdout().lock(),
            "no per-family regressions detected (tolerance={tolerance})"
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    let mut err_out = io::stderr().lock();
    for reg in &regressions {
        writeln!(
            err_out,
            "REGRESSION [{}] {}: baseline={:.4} -> candidate={:.4}",
            reg.scope, reg.metric, reg.baseline, reg.candidate
        )?;
    }
    Ok(ExitCode::from(1))
}

fn cmd_oracle(corpus: Option<PathBuf>, scale: CorpusScale) -> Result<ExitCode, BenchError> {
    let (_, root) = resolve_named_corpus(corpus);
    let subset = select_stratified_subset(&root, scale)?;
    let facts = scan_corpus_oracle(&root, &subset)?;
    let total_joined: usize = facts.values().map(|f| f.joined_source_ids.len()).sum();
    writeln!(
        io::stdout().lock(),
        "oracle scanned {} docs, joined {} citation-to-source links",
        facts.len(),
        total_joined
    )?;
    Ok(ExitCode::SUCCESS)
}

fn resolve_named_corpus(corpus: Option<PathBuf>) -> (String, PathBuf) {
    match corpus {
        Some(p) => {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("corpus")
                .to_owned();
            (name, p)
        }
        None => resolve_corpus_root(),
    }
}
