//! Criterion parse throughput benchmarks covering Spec 08 single-document stress cases
//! (`pagedattention.md`, `W2626778328.md`, 854-line `source-bbc76866b234f6fa.md`, 2.40 MiB
//! `index.md`) and multi-scale corpus parsing (`scale_100`, `scale_1k`, `scale_5k`, `full`).

use std::fs;
use std::hint::black_box;
use std::path::Path;
use std::time::Duration;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use okf_search::{BundleKey, ContentHash, RelativePath};
use okf_search_bench::{
    CorpusScale, log_resource_line, resolve_bench_scales, resolve_corpus_root,
    select_stratified_subset,
};
use okf_search_core::{DocumentParser, ParseInput, ParseLimits};
use okf_search_parser::OkfParser;

const NAMED_STRESS_DOCS: &[(&str, &str)] = &[
    ("doc_pagedattention", "notes/papers/pagedattention.md"),
    (
        "doc_dense_citations_w2626778328",
        "notes/expanded/W2626778328.md",
    ),
    (
        "doc_854line_web_note",
        "notes/web/sol/source-bbc76866b234f6fa.md",
    ),
    ("doc_root_index_md", "index.md"),
];

struct ParseCtx {
    bk: BundleKey,
    dummy_hash: ContentHash,
    parser: OkfParser,
    limits: ParseLimits,
}

fn bench_parse(c: &mut Criterion) {
    let (_name, root) = resolve_corpus_root();
    let Ok(bk) = BundleKey::parse("bench") else {
        return;
    };
    let Ok(dummy_hash) = ContentHash::parse(
        "blake3:0000000000000000000000000000000000000000000000000000000000000000",
    ) else {
        return;
    };
    let ctx = ParseCtx {
        bk,
        dummy_hash,
        parser: OkfParser::new(),
        limits: ParseLimits::default(),
    };

    bench_named_documents(c, &root, &ctx);
    for scale in resolve_bench_scales(&[CorpusScale::Scale100]) {
        bench_corpus_scale(c, &root, scale, &ctx);
    }
}

fn bench_named_documents(c: &mut Criterion, root: &Path, ctx: &ParseCtx) {
    let mut group = c.benchmark_group("parse_docs");
    let mut ran_named = false;

    for &(bench_id, rel) in NAMED_STRESS_DOCS {
        let Ok(text) = fs::read_to_string(root.join(rel)) else {
            continue;
        };
        let Ok(rp) = RelativePath::parse(rel) else {
            continue;
        };
        ran_named = true;
        bench_one_doc(&mut group, bench_id, &rp, &text, ctx);
    }

    if !ran_named
        && let Ok(subset) = select_stratified_subset(root, CorpusScale::Scale100)
        && let Some(first_rel) = subset.first()
        && let Ok(rp) = RelativePath::parse(first_rel)
        && let Ok(text) = fs::read_to_string(root.join(first_rel))
    {
        bench_one_doc(&mut group, "single_document", &rp, &text, ctx);
    }
    group.finish();
}

fn bench_one_doc(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    bench_id: &str,
    rp: &RelativePath,
    text: &str,
    ctx: &ParseCtx,
) {
    let bytes = u64::try_from(text.len()).unwrap_or(0);
    let is_large = bytes >= 256 * 1024;
    let (samples, secs) = if is_large {
        CorpusScale::Scale1k.criterion_timing(false)
    } else {
        CorpusScale::Scale100.criterion_timing(true)
    };
    group.sample_size(samples);
    group.measurement_time(Duration::from_secs(secs));
    group.throughput(Throughput::Bytes(bytes));

    let input = ParseInput {
        bundle_key: &ctx.bk,
        relative_path: rp,
        text,
        source_hash: &ctx.dummy_hash,
        is_bundle_root: rp.as_str() == "index.md",
        lenient_dates: false,
    };
    if let Ok(parsed) = ctx.parser.parse(&input, &ctx.limits) {
        log_resource_line(
            &format!("parse_docs/{bench_id}"),
            &format!(
                "bytes={bytes} headings={} links={} footnotes={} sources={}",
                parsed.headings.len(),
                parsed.links.len(),
                parsed.footnote_refs.len(),
                parsed.source_decls.len()
            ),
        );
    }
    group.bench_function(bench_id, |b| {
        b.iter(|| black_box(ctx.parser.parse(&input, &ctx.limits)));
    });
}

fn bench_corpus_scale(c: &mut Criterion, root: &Path, scale: CorpusScale, ctx: &ParseCtx) {
    let Ok(subset) = select_stratified_subset(root, scale) else {
        return;
    };
    let mut docs: Vec<(RelativePath, String)> = Vec::with_capacity(subset.len());
    let mut total_bytes: u64 = 0;
    for rel in &subset {
        if let Ok(rp) = RelativePath::parse(rel)
            && let Ok(text) = fs::read_to_string(root.join(rel))
        {
            total_bytes = total_bytes.saturating_add(u64::try_from(text.len()).unwrap_or(0));
            docs.push((rp, text));
        }
    }
    if docs.is_empty() {
        return;
    }

    log_corpus_parse_stats(scale, &docs, total_bytes, ctx);

    let (samples, secs) = scale.criterion_timing(false);
    let mut group = c.benchmark_group("parse");
    group.sample_size(samples);
    group.measurement_time(Duration::from_secs(secs));
    group.throughput(Throughput::Bytes(total_bytes));

    group.bench_function(format!("corpus_{}", scale.as_str()), |b| {
        b.iter(|| {
            let mut headings: usize = 0;
            for (rp, text) in &docs {
                let input = ParseInput {
                    bundle_key: &ctx.bk,
                    relative_path: rp,
                    text,
                    source_hash: &ctx.dummy_hash,
                    is_bundle_root: rp.as_str() == "index.md",
                    lenient_dates: false,
                };
                if let Ok(parsed) = ctx.parser.parse(&input, &ctx.limits) {
                    headings = headings.saturating_add(parsed.headings.len());
                }
            }
            black_box(headings)
        });
    });
    group.finish();
}

fn log_corpus_parse_stats(
    scale: CorpusScale,
    docs: &[(RelativePath, String)],
    total_bytes: u64,
    ctx: &ParseCtx,
) {
    let mut total_headings: usize = 0;
    let mut total_links: usize = 0;
    let mut total_citations: usize = 0;
    for (rp, text) in docs {
        let input = ParseInput {
            bundle_key: &ctx.bk,
            relative_path: rp,
            text,
            source_hash: &ctx.dummy_hash,
            is_bundle_root: rp.as_str() == "index.md",
            lenient_dates: false,
        };
        if let Ok(parsed) = ctx.parser.parse(&input, &ctx.limits) {
            total_headings = total_headings.saturating_add(parsed.headings.len());
            total_links = total_links.saturating_add(parsed.links.len());
            total_citations = total_citations.saturating_add(parsed.footnote_refs.len());
        }
    }
    log_resource_line(
        &format!("parse/{}", scale.as_str()),
        &format!(
            "docs={} bytes={total_bytes} headings={total_headings} links={total_links} citations={total_citations}",
            docs.len()
        ),
    );
}

criterion_group!(benches, bench_parse);
criterion_main!(benches);
