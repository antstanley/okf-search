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
        /// Optional output JSON file path (writes to stdout when omitted).
        #[arg(long, short = 'o')]
        output: Option<PathBuf>,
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
            output,
        } => cmd_run(&queries, corpus, &arm, split.into(), scale.into(), output),
        EvalCommand::Diff {
            baseline,
            candidate,
            tolerance,
        } => cmd_diff(&baseline, &candidate, tolerance),
        EvalCommand::Oracle { corpus, scale } => cmd_oracle(corpus, scale.into()),
    }
}

fn cmd_run(
    queries: &Path,
    corpus: Option<PathBuf>,
    arm: &str,
    split: EvalSplit,
    scale: CorpusScale,
    output: Option<PathBuf>,
) -> Result<ExitCode, BenchError> {
    let parsed_arm = EvalArm::parse(arm)?;
    let suite: Vec<AccuracyQuery> = serde_json::from_str(&fs::read_to_string(queries)?)?;
    let revision = suite
        .first()
        .map_or_else(|| "unknown".to_owned(), |q| q.corpus_revision.clone());

    let (corpus_name, corpus_root) = resolve_named_corpus(corpus);
    let (_staged_guard, effective_root) = if scale == CorpusScale::Full {
        (None, corpus_root)
    } else {
        let subset = select_stratified_subset(&corpus_root, scale)?;
        let staged = stage_subset_tempdir(&corpus_root, &subset)?;
        let p = staged.path().to_path_buf();
        (Some(staged), p)
    };

    let store_tmp = TempDir::new()?;
    let bk = BundleKey::parse("corpus")?;
    let opts = OpenOptions {
        bundles: vec![BundleConfig::from_root(bk, effective_root)],
        store_dir: Some(store_tmp.path().to_path_buf()),
        ..OpenOptions::default()
    };
    let mut idx = KnowledgeIndex::open(opts)?;
    idx.reindex()?;

    let as_of = Timestamp::parse("2026-12-05T00:00:00Z")?;
    let svc = idx.search().with_as_of(as_of);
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
