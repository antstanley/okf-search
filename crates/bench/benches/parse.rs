//! Criterion parse throughput benchmark over `inkling-research-graph` (or fallback corpus).

use std::fs;
use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use okf_search::{BundleKey, ContentHash, RelativePath};
use okf_search_bench::{CorpusScale, resolve_corpus_root, select_stratified_subset};
use okf_search_core::{DocumentParser, ParseInput, ParseLimits};
use okf_search_parser::OkfParser;

fn bench_parse(c: &mut Criterion) {
    let (_name, root) = resolve_corpus_root();
    let Ok(subset) = select_stratified_subset(&root, CorpusScale::Scale100) else {
        return;
    };
    let Ok(bk) = BundleKey::parse("bench") else {
        return;
    };
    let Ok(dummy_hash) = ContentHash::parse(
        "blake3:0000000000000000000000000000000000000000000000000000000000000000",
    ) else {
        return;
    };

    let mut docs: Vec<(RelativePath, String)> = Vec::new();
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

    let parser = OkfParser::new();
    let limits = ParseLimits::default();

    let mut group = c.benchmark_group("parse");
    group.sample_size(20);
    group.measurement_time(Duration::from_secs(5));
    group.throughput(Throughput::Bytes(total_bytes));

    group.bench_function("stratified_scale_100", |b| {
        b.iter(|| {
            let mut headings: usize = 0;
            for (rp, text) in &docs {
                let input = ParseInput {
                    bundle_key: &bk,
                    relative_path: rp,
                    text,
                    source_hash: &dummy_hash,
                    is_bundle_root: rp.as_str() == "index.md",
                    lenient_dates: false,
                };
                if let Ok(parsed) = parser.parse(&input, &limits) {
                    headings = headings.saturating_add(parsed.headings.len());
                }
            }
            black_box(headings)
        });
    });

    if let Some((first_rp, first_text)) = docs.first() {
        group.throughput(Throughput::Bytes(
            u64::try_from(first_text.len()).unwrap_or(0),
        ));
        group.bench_function("single_document", |b| {
            b.iter(|| {
                let input = ParseInput {
                    bundle_key: &bk,
                    relative_path: first_rp,
                    text: first_text,
                    source_hash: &dummy_hash,
                    is_bundle_root: first_rp.as_str() == "index.md",
                    lenient_dates: false,
                };
                black_box(parser.parse(&input, &limits))
            });
        });
    }

    group.finish();
}

criterion_group!(benches, bench_parse);
criterion_main!(benches);
