#![cfg(test)]
//! Differential parity, official-bundle, and property tests for `okf-search-parser`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use okf_search_core::{DocumentParser, ParseInput, ParseLimits};
use okf_search_parser::OkfParser;
use okf_search_types::{
    BundleKey, ContentHash, ContentStaleness, DeclaredTrustTier, DocumentKind, MetadataValue,
    RelativePath, SourceSpan, Timestamp,
};
use proptest::prelude::*;
use serde::Deserialize;
use serde_json::Value as JsonValue;

#[derive(Debug, Deserialize)]
struct CasesFile {
    cases: Vec<HelperCase>,
}

#[derive(Debug, Deserialize)]
struct HelperCase {
    name: String,
    path: String,
    fixture: Option<String>,
    source: Option<String>,
    #[serde(rename = "bundleRoot")]
    bundle_root: Option<bool>,
    now: Option<String>,
    expect: ExpectedCase,
}

#[derive(Debug, Deserialize)]
struct ExpectedCase {
    classify: String,
    #[serde(rename = "conceptId")]
    concept_id: String,
    frontmatter: ExpectedFrontmatter,
    #[serde(rename = "trustTier")]
    trust_tier: String,
    status: String,
    #[serde(rename = "isStale")]
    is_stale: Option<bool>,
    #[serde(rename = "generatedAt")]
    generated_at: Option<String>,
    #[serde(rename = "duplicateKeys")]
    duplicate_keys: Vec<ExpectedDupKey>,
    citations: ExpectedCitations,
    #[serde(rename = "legacyCitations")]
    legacy_citations: Option<Vec<String>>,
    conformance: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ExpectedFrontmatter {
    present: bool,
    closed: bool,
    value: Option<JsonValue>,
    unsupported: bool,
}

#[derive(Debug, Deserialize)]
struct ExpectedDupKey {
    key: String,
    count: usize,
    path: Vec<JsonValue>,
}

#[derive(Debug, Deserialize)]
struct ExpectedCitations {
    references: Vec<String>,
    definitions: Vec<String>,
    unresolved: Vec<String>,
    unused: Vec<String>,
}

fn fixtures_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("fixtures/tree-sitter-okf")
}

fn dummy_bundle_key() -> BundleKey {
    BundleKey::parse("test").expect("valid bundle key")
}

fn dummy_hash() -> ContentHash {
    ContentHash::parse("blake3:0000000000000000000000000000000000000000000000000000000000000000")
        .expect("valid hash")
}

fn parse_doc(
    parser: OkfParser,
    rel_path: &str,
    text: &str,
    is_bundle_root: bool,
    lenient_dates: bool,
) -> okf_search_core::ParsedDocument {
    let bk = dummy_bundle_key();
    let rp = RelativePath::parse(rel_path).expect("valid relative path");
    let hash = dummy_hash();
    parser
        .parse(
            &ParseInput {
                bundle_key: &bk,
                relative_path: &rp,
                text,
                source_hash: &hash,
                is_bundle_root,
                lenient_dates,
            },
            &ParseLimits::default(),
        )
        .unwrap_or_else(|e| panic!("failed to parse {rel_path}: {e}"))
}

fn metadata_to_json(val: &MetadataValue) -> JsonValue {
    match val {
        MetadataValue::Null { .. } => JsonValue::Null,
        MetadataValue::String { value, .. } => JsonValue::String(value.clone()),
        MetadataValue::List { items, .. } => {
            JsonValue::Array(items.iter().map(metadata_to_json).collect())
        }
        MetadataValue::Map { entries, .. } => {
            let mut map = serde_json::Map::new();
            for entry in entries {
                map.insert(entry.key.clone(), metadata_to_json(&entry.value));
            }
            JsonValue::Object(map)
        }
    }
}

fn frontmatter_raw_to_json(fields: &BTreeMap<String, MetadataValue>) -> JsonValue {
    let mut map = serde_json::Map::new();
    for (k, v) in fields {
        map.insert(k.clone(), metadata_to_json(v));
    }
    JsonValue::Object(map)
}

fn kind_to_case_str(kind: DocumentKind) -> &'static str {
    kind.as_str()
}

fn trust_to_case_str(tier: DeclaredTrustTier) -> &'static str {
    match tier {
        DeclaredTrustTier::HumanReviewed => "human-reviewed",
        DeclaredTrustTier::MachineConfirmed => "machine-confirmed",
        DeclaredTrustTier::Unverified => "unverified",
        DeclaredTrustTier::Invalid => "invalid",
    }
}

fn expected_dup_tuple(dup: &ExpectedDupKey) -> (Vec<String>, String, usize) {
    let path: Vec<String> = dup
        .path
        .iter()
        .map(|seg| match seg {
            JsonValue::String(s) => s.clone(),
            JsonValue::Number(n) => n.to_string(),
            other => other.to_string(),
        })
        .collect();
    (path, dup.key.clone(), dup.count)
}

fn compute_concept_key(relative_path: &str) -> String {
    relative_path
        .strip_suffix(".md")
        .or_else(|| relative_path.strip_suffix(".markdown"))
        .unwrap_or(relative_path)
        .to_owned()
}

fn assert_case_frontmatter(case: &HelperCase, parsed: &okf_search_core::ParsedDocument) {
    match (&parsed.frontmatter, case.expect.frontmatter.present) {
        (Some(fm), true) => {
            assert_eq!(
                fm.closed, case.expect.frontmatter.closed,
                "case '{}' frontmatter.closed mismatch",
                case.name
            );
            assert_eq!(
                fm.has_unsupported, case.expect.frontmatter.unsupported,
                "case '{}' frontmatter.unsupported mismatch",
                case.name
            );
            let actual_val = frontmatter_raw_to_json(&fm.raw_fields);
            let expected_val = case
                .expect
                .frontmatter
                .value
                .clone()
                .unwrap_or(JsonValue::Null);
            assert_eq!(
                actual_val, expected_val,
                "case '{}' frontmatter.value mismatch",
                case.name
            );
        }
        (None, false) => {
            assert!(!case.expect.frontmatter.closed);
            assert!(!case.expect.frontmatter.unsupported);
        }
        (other, expected_present) => {
            panic!(
                "case '{}' frontmatter presence mismatch: got {}, expected {expected_present}",
                case.name,
                other.is_some()
            );
        }
    }
}

fn assert_case_staleness(
    case: &HelperCase,
    text: &str,
    is_bundle_root: bool,
    parser: OkfParser,
    parsed: &okf_search_core::ParsedDocument,
) {
    let Some(now_str) = &case.now else {
        return;
    };
    let now = Timestamp::parse(now_str).expect("valid now timestamp");
    if case.name == "stale_after without an offset is UTC" {
        let strict_staleness = parsed.lifecycle.evaluate_staleness(&now);
        assert_eq!(
            strict_staleness,
            ContentStaleness::Unknown,
            "strict mode must not silently assume UTC for offsetless stale_after"
        );
        let lenient = parse_doc(parser, &case.path, text, is_bundle_root, true);
        assert_eq!(
            lenient.lifecycle.evaluate_staleness(&now),
            ContentStaleness::Stale,
            "lenient_dates=true must match tree-sitter-okf UTC behavior"
        );
        assert!(
            lenient
                .diagnostics
                .iter()
                .any(|d| d.code == "syntax" && d.message.contains("lenient_dates")),
            "lenient mode must emit a diagnostic when accepting offsetless stale_after"
        );
    } else {
        let actual_stale = match parsed.lifecycle.evaluate_staleness(&now) {
            ContentStaleness::Stale => Some(true),
            ContentStaleness::Fresh => Some(false),
            ContentStaleness::None | ContentStaleness::Unknown => None,
        };
        assert_eq!(
            actual_stale, case.expect.is_stale,
            "case '{}' isStale mismatch",
            case.name
        );
    }
}

fn assert_case_citations(case: &HelperCase, parsed: &okf_search_core::ParsedDocument) {
    let mut footnote_refs: Vec<String> = Vec::new();
    for r in &parsed.footnote_refs {
        if !footnote_refs.contains(&r.label) {
            footnote_refs.push(r.label.clone());
        }
    }
    let definition_labels: Vec<String> = parsed
        .footnote_defs
        .iter()
        .map(|d| d.label.clone())
        .collect();
    let declared_ids: BTreeSet<&str> = parsed
        .source_decls
        .iter()
        .filter_map(|s| s.source_id.as_deref())
        .collect();
    let ref_set: BTreeSet<&str> = footnote_refs.iter().map(String::as_str).collect();
    let unresolved: Vec<String> = footnote_refs
        .iter()
        .filter(|r| !declared_ids.contains(r.as_str()))
        .cloned()
        .collect();
    let unused: Vec<String> = parsed
        .source_decls
        .iter()
        .filter_map(|s| s.source_id.as_deref())
        .filter(|id| !ref_set.contains(*id))
        .map(str::to_owned)
        .collect();

    assert_eq!(
        footnote_refs, case.expect.citations.references,
        "case '{}' citations.references mismatch",
        case.name
    );
    assert_eq!(
        definition_labels, case.expect.citations.definitions,
        "case '{}' citations.definitions mismatch",
        case.name
    );
    assert_eq!(
        unresolved, case.expect.citations.unresolved,
        "case '{}' citations.unresolved mismatch",
        case.name
    );
    assert_eq!(
        unused, case.expect.citations.unused,
        "case '{}' citations.unused mismatch",
        case.name
    );
    assert_eq!(
        parsed.legacy_citations, case.expect.legacy_citations,
        "case '{}' legacyCitations mismatch",
        case.name
    );
}

fn assert_case_conformance(case: &HelperCase, text: &str, parser: OkfParser) {
    let is_bundle_root = case.bundle_root.unwrap_or(case.path == "index.md");
    let parsed = parse_doc(parser, &case.path, text, is_bundle_root, false);

    assert_eq!(
        kind_to_case_str(parsed.kind),
        case.expect.classify,
        "case '{}' classify mismatch",
        case.name
    );
    assert_eq!(
        compute_concept_key(&case.path),
        case.expect.concept_id,
        "case '{}' conceptId mismatch",
        case.name
    );

    assert_case_frontmatter(case, &parsed);
    assert_eq!(
        trust_to_case_str(parsed.trust.declared_trust_tier),
        case.expect.trust_tier,
        "case '{}' trustTier mismatch",
        case.name
    );
    assert_eq!(
        parsed.lifecycle.status, case.expect.status,
        "case '{}' status mismatch",
        case.name
    );
    assert_case_staleness(case, text, is_bundle_root, parser, &parsed);
    assert_eq!(
        parsed.lifecycle.generated_at, case.expect.generated_at,
        "case '{}' generatedAt mismatch",
        case.name
    );

    let actual_dups: BTreeSet<(Vec<String>, String, usize)> = parsed
        .frontmatter
        .as_ref()
        .map(|fm| {
            fm.duplicate_keys
                .iter()
                .map(|d| (d.path.clone(), d.key.clone(), d.spans.len()))
                .collect()
        })
        .unwrap_or_default();
    let expected_dups: BTreeSet<(Vec<String>, String, usize)> = case
        .expect
        .duplicate_keys
        .iter()
        .map(expected_dup_tuple)
        .collect();
    assert_eq!(
        actual_dups, expected_dups,
        "case '{}' duplicateKeys mismatch",
        case.name
    );

    assert_case_citations(case, &parsed);

    let core_conformance_codes: BTreeSet<&str> = [
        "frontmatter-required",
        "frontmatter-unterminated",
        "frontmatter-outside-subset",
        "type-required",
        "index-frontmatter",
        "log-date-heading",
    ]
    .into_iter()
    .collect();
    let actual_conformance: BTreeSet<String> = parsed
        .diagnostics
        .iter()
        .filter(|d| core_conformance_codes.contains(d.code.as_str()))
        .map(|d| d.code.clone())
        .collect();
    let expected_conformance: BTreeSet<String> = case.expect.conformance.iter().cloned().collect();
    assert_eq!(
        actual_conformance, expected_conformance,
        "case '{}' conformance codes mismatch",
        case.name
    );
}

#[test]
fn differential_parity_with_tree_sitter_okf_cases() {
    let root = fixtures_root();
    let cases_json = fs::read_to_string(root.join("cases.json")).expect("read cases.json");
    let cases_file: CasesFile = serde_json::from_str(&cases_json).expect("parse cases.json");
    assert_eq!(cases_file.cases.len(), 24);

    let parser = OkfParser::new();
    for case in &cases_file.cases {
        let text = if let Some(src) = &case.source {
            src.clone()
        } else if let Some(rel) = &case.fixture {
            fs::read_to_string(root.join("bundles").join(rel))
                .unwrap_or_else(|e| panic!("missing fixture {rel}: {e}"))
        } else {
            panic!("case '{}' has neither source nor fixture", case.name);
        };
        assert_case_conformance(case, &text, parser);
    }
}

#[test]
fn malformed_verified_yields_invalid_trust_tier() {
    let parser = OkfParser::new();
    let cases = [
        "---\ntype: Metric\nverified: []\n---\n# Empty\n",
        "---\ntype: Metric\nverified: \"not-a-map\"\n---\n# Bad\n",
        "---\ntype: Metric\nverified:\n  by: human:alice\n---\n# Missing at\n",
        "---\ntype: Metric\nverified:\n  by: human:alice\n  at: not-a-date\n---\n# Bad at\n",
    ];
    for doc in cases {
        let parsed = parse_doc(parser, "a.md", doc, false, false);
        assert_eq!(
            parsed.trust.declared_trust_tier,
            DeclaredTrustTier::Invalid,
            "doc:\n{doc}"
        );
        assert!(!parsed.trust.verification_metadata_valid, "doc:\n{doc}");
    }
}

fn walk_md_files(dir: &Path, root: &Path, out: &mut Vec<(String, PathBuf)>) {
    let entries = fs::read_dir(dir).expect("read_dir");
    for entry in entries {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            walk_md_files(&path, root, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("md") {
            let rel = path
                .strip_prefix(root)
                .expect("strip_prefix")
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
}

fn assert_valid_span(text: &str, span: SourceSpan, ctx: &str) {
    let len = text.len() as u64;
    assert!(
        span.byte_start <= span.byte_end && span.byte_end <= len,
        "{ctx}: out of bounds span {span:?} for len {len}"
    );
    let s = usize::try_from(span.byte_start).expect("usize");
    let e = usize::try_from(span.byte_end).expect("usize");
    assert!(text.is_char_boundary(s), "{ctx}: start not char boundary");
    assert!(text.is_char_boundary(e), "{ctx}: end not char boundary");
    assert!(span.start_line >= 1 && span.end_line >= span.start_line);
}

#[test]
fn parse_all_four_official_okf_bundles() {
    let bundles_dir = fixtures_root().join("bundles");
    let parser = OkfParser::new();
    let mut total_files = 0usize;

    for bundle_name in ["acme_retail", "crypto_bitcoin", "ga4", "stackoverflow"] {
        let bundle_root = bundles_dir.join(bundle_name);
        let mut files = Vec::new();
        walk_md_files(&bundle_root, &bundle_root, &mut files);
        assert_ne!(files.len(), 0, "bundle {bundle_name} should have md files");

        for (rel, full) in files {
            let text = fs::read_to_string(&full).expect("read bundle file");
            let parsed = parse_doc(parser, &rel, &text, rel == "index.md", false);

            assert_ne!(parsed.title, "");
            assert!(parsed.body_byte_start <= parsed.byte_len);
            for h in &parsed.headings {
                assert_valid_span(&text, h.heading_span, &rel);
                assert_valid_span(&text, h.section_span, &rel);
            }
            for l in &parsed.links {
                assert_valid_span(&text, l.span, &rel);
            }
            for r in &parsed.footnote_refs {
                assert_valid_span(&text, r.span, &rel);
            }
            for d in &parsed.footnote_defs {
                assert_valid_span(&text, d.span, &rel);
            }
            for t in &parsed.tables {
                assert_valid_span(&text, t.span, &rel);
            }
            for cb in &parsed.code_blocks {
                assert_valid_span(&text, cb.span, &rel);
            }
            total_files += 1;
        }
    }
    assert!(
        total_files >= 50,
        "expected >= 50 official OKF files, got {total_files}"
    );
}

#[test]
fn code_fences_inline_code_and_html_do_not_emit_links_or_footnotes() {
    let parser = OkfParser::new();
    let doc = concat!(
        "---\n",
        "type: Metric\n",
        "title: Code Isolation\n",
        "---\n",
        "# Body\n\n",
        "Inline `[not a link](a.md)` and `[^not-fn]`.\n\n",
        "```markdown\n",
        "[fenced link](b.md) and [^fenced-fn]\n",
        "```\n\n",
        "<div>[html link](c.md)</div>\n\n",
        "Real [link](real.md) and real[^real-fn].\n\n",
        "[^real-fn]: Real footnote.\n",
    );
    let parsed = parse_doc(parser, "test.md", doc, false, false);

    assert_eq!(parsed.links.len(), 1);
    assert_eq!(parsed.links[0].raw_destination, "real.md");
    assert_eq!(parsed.footnote_refs.len(), 1);
    assert_eq!(parsed.footnote_refs[0].label, "real-fn");
    assert_eq!(parsed.code_blocks.len(), 1);
    assert_eq!(
        parsed.code_blocks[0].fence_info.as_deref(),
        Some("markdown")
    );
}

#[test]
fn yaml_alias_bomb_and_deep_nesting_are_bounded() {
    let parser = OkfParser::new();
    let alias_bomb = concat!(
        "---\n",
        "type: Metric\n",
        "a: &a [x, x, x, x]\n",
        "b: &b [*a, *a, *a, *a]\n",
        "c: &c [*b, *b, *b, *b]\n",
        "d: &d [*c, *c, *c, *c]\n",
        "e: &e [*d, *d, *d, *d]\n",
        "f: &f [*e, *e, *e, *e]\n",
        "---\n",
    );
    let parsed = parse_doc(parser, "bomb.md", alias_bomb, false, false);
    assert!(
        parsed
            .frontmatter
            .as_ref()
            .is_some_and(|fm| fm.has_unsupported)
    );

    let mut deep = String::from("---\ntype: Metric\n");
    for i in 0..60usize {
        for _ in 0..i {
            deep.push_str("  ");
        }
        let _ = writeln!(deep, "k{i}:");
    }
    deep.push_str("---\n");
    let parsed_deep = parse_doc(parser, "deep.md", &deep, false, false);
    assert!(
        parsed_deep
            .frontmatter
            .as_ref()
            .is_some_and(|fm| fm.has_unsupported)
    );
}

#[test]
fn bom_and_crlf_preserve_valid_spans() {
    let parser = OkfParser::new();
    let doc =
        "\u{FEFF}---\r\ntype: Metric\r\ntitle: Hello\r\n---\r\n# Heading\r\n\r\nSee [x](x.md).\r\n";
    let parsed = parse_doc(parser, "bom.md", doc, false, false);
    assert_eq!(parsed.title, "Hello");
    assert_eq!(parsed.headings.len(), 1);
    assert_valid_span(doc, parsed.headings[0].heading_span, "bom heading");
    assert_eq!(parsed.links.len(), 1);
    assert_valid_span(doc, parsed.links[0].span, "bom link");
}

#[test]
fn body_citations_without_markdown_footnote_defs_are_extracted_and_isolated() {
    let parser = OkfParser::new();
    let doc = concat!(
        "---\n",
        "type: Metric\n",
        "title: Direct Frontmatter Citation\n",
        "sources:\n",
        "  - id: margin-std\n",
        "    resource: policies/margin-standard.md\n",
        "---\n",
        "# Definition\n\n",
        "Gross margin subtracts full COGS.[^margin-std] Missing cite.[^missing-src]\n\n",
        "Escaped \\[^not-a-cite], inline `[^code-cite]`, and [link text[^in-link]](a.md).\n\n",
        "```\n",
        "[^fenced-cite]\n",
        "```\n",
    );
    let parsed = parse_doc(parser, "cite.md", doc, false, false);
    let labels: Vec<&str> = parsed
        .footnote_refs
        .iter()
        .map(|r| r.label.as_str())
        .collect();
    assert_eq!(labels, vec!["margin-std", "missing-src"]);
    for r in &parsed.footnote_refs {
        assert_valid_span(doc, r.span, "bare citation");
        let s = usize::try_from(r.span.byte_start).expect("usize");
        let e = usize::try_from(r.span.byte_end).expect("usize");
        assert_eq!(&doc[s..e], format!("[^{}]", r.label));
    }
    let unresolved: Vec<&str> = parsed
        .diagnostics
        .iter()
        .filter(|d| d.code == "unresolved-citation")
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(unresolved.len(), 1);
    assert!(unresolved[0].contains("missing-src"));
}

#[test]
fn compact_sequence_and_flow_map_duplicate_keys_emit_once_without_double_counting() {
    let parser = OkfParser::new();
    let doc = concat!(
        "---\n",
        "type: Metric\n",
        "items:\n",
        "  - id: one\n",
        "    dup: first\n",
        "    dup: second\n",
        "flow_dup: { a: 1, a: 2 }\n",
        "---\n",
        "Body.\n",
    );
    let parsed = parse_doc(parser, "dups.md", doc, false, false);
    let fm = parsed.frontmatter.as_ref().expect("frontmatter");
    let dup_entries: Vec<(&[String], &str, usize)> = fm
        .duplicate_keys
        .iter()
        .map(|d| (d.path.as_slice(), d.key.as_str(), d.spans.len()))
        .collect();
    assert_eq!(
        dup_entries,
        vec![
            (&["items".to_owned(), "0".to_owned()][..], "dup", 2),
            (&["flow_dup".to_owned()][..], "a", 2),
        ]
    );
    let dup_diags = parsed
        .diagnostics
        .iter()
        .filter(|d| d.code == "duplicate-key")
        .count();
    assert_eq!(dup_diags, 2);
}

#[test]
fn unterminated_frontmatter_never_claims_verified_trust_and_values_cap_bounds_containers() {
    let parser = OkfParser::new();
    let unterminated = concat!(
        "---\n",
        "type: Metric\n",
        "verified:\n",
        "  - by: human:alice@acme\n",
        "    at: 2026-07-01T00:00:00Z\n",
        "# Missing closing delimiter\n",
    );
    let parsed_unterm = parse_doc(parser, "unterm.md", unterminated, false, false);
    assert_eq!(
        parsed_unterm.trust.declared_trust_tier,
        DeclaredTrustTier::Unverified
    );
    assert!(
        parsed_unterm
            .diagnostics
            .iter()
            .any(|d| d.code == "frontmatter-unterminated")
    );

    // Exceed FRONTMATTER_VALUES_MAX (4096) with 4500 top-level keys and verify container is capped.
    let mut big_fm = String::from("---\ntype: Metric\n");
    for i in 0..4500usize {
        let _ = writeln!(big_fm, "k{i}: v{i}");
    }
    big_fm.push_str("---\nBody.\n");
    let parsed_big = parse_doc(parser, "big.md", &big_fm, false, false);
    let fm = parsed_big.frontmatter.as_ref().expect("fm");
    assert!(fm.partial_coverage);
    assert!(
        fm.raw_fields.len() <= okf_search_types::limits::FRONTMATTER_VALUES_MAX,
        "raw_fields len {} exceeded FRONTMATTER_VALUES_MAX",
        fm.raw_fields.len()
    );
}

proptest! {
    #[test]
    fn parser_never_panics_and_emits_valid_spans(input in "\\PC{0,512}") {
        let parser = OkfParser::new();
        let parsed = parse_doc(parser, "fuzz.md", &input, false, false);
        prop_assert!(parsed.body_byte_start <= parsed.byte_len);
        for h in &parsed.headings {
            assert_valid_span(&input, h.heading_span, "fuzz heading");
            assert_valid_span(&input, h.section_span, "fuzz section");
        }
        for l in &parsed.links {
            assert_valid_span(&input, l.span, "fuzz link");
        }
        for r in &parsed.footnote_refs {
            assert_valid_span(&input, r.span, "fuzz fn ref");
        }
        for d in &parsed.footnote_defs {
            assert_valid_span(&input, d.span, "fuzz fn def");
        }
    }
}
