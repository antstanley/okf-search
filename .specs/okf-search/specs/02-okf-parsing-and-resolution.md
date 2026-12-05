# 02 — OKF Parsing and Link Resolution

**Status:** Draft · **Date:** 2026-12-05 · **Owner:** Ant Stanley · **Scope:** okf-search

This page specifies the pure-Rust OKF v0.2 document parser (`okf-search-parser`), the frontmatter metadata and trust/lifecycle interpreter, per-claim footnote citation joining, and the bundle-scoped link and path resolver (`okf-search-core`). Entity shapes referenced here are defined in [01-domain-model.md](01-domain-model.md) and [`canonical-types.schema.json`](canonical-types.schema.json).

---

## Responsibilities

1. Parse one UTF-8 OKF Markdown document once into a single bounded `ParsedDocument` containing document classification, structured OKF-YAML frontmatter, hierarchical sections, GFM table/fence markers, links, footnotes, source declarations, and diagnostics.
2. Interpret OKF v0.2 metadata fields (`type`, `title`, `description`, `resource`, `tags`, `okf_version`, `sources[]`, `generated`, `verified`, `status`, `stale_after`, and computation contract fields) while preserving raw values and unknown keys.
3. Join claim footnote references (`[^id]`) to `sources[].id` strictly by authored label, preserving unresolved labels, duplicates, and unused sources.
4. Resolve authored Markdown links and path-valued frontmatter fields within a registered bundle boundary safely and deterministically.
5. Maintain differential behavioral parity against pinned `tree-sitter-okf` helper fixtures (`test/helpers/cases.json`) and official OKF example bundles.

This subsystem does **not** own: parsing programming languages inside fenced code blocks, executing computations/attesters, fetching remote URLs, reading files from disk, or mutating any index store.

---

## Port contract

Defined in `okf-search-core`, implemented by `OkfParser` in `okf-search-parser`.

```rust
pub struct ParseInput<'a> {
    pub bundle_key: &'a BundleKey,
    pub relative_path: &'a RelativePath,
    pub text: &'a str,
    pub source_hash: &'a ContentHash,
    pub is_bundle_root: bool,
}

pub trait DocumentParser: Send + Sync {
    fn parser_version(&self) -> u32;
    fn parse(
        &self,
        input: &ParseInput<'_>,
        limits: &ParseLimits,
    ) -> Result<ParsedDocument, ParseError>;
}
```

Invariants enforced at the port boundary:

- Every `SourceSpan` returned inside `ParsedDocument` satisfies `byte_start <= byte_end <= input.text.len()`, lies on UTF-8 character boundaries, and uses one-based display lines consistent with both LF and CRLF inputs.
- A leading UTF-8 BOM (`\u{FEFF}`) at byte 0 is skipped when matching the opening `---` frontmatter delimiter without shifting recorded byte offsets.
- Untrusted or malformed input never panics. Syntax errors, unsupported YAML constructs, and missing fields emit `Diagnostic` records; only hard resource-limit exhaustion (`ParseLimits`) or internal invariant failure returns `ParseError` to quarantine the document.

---

## Document classification and OKF-YAML frontmatter

### Classification order (OKF §3.1)

1. Basename `index.md` → `DocumentKind::Index` (reserved; never produces a `Concept`).
2. Basename `log.md` → `DocumentKind::Log` (reserved; never produces a `Concept`).
3. Present frontmatter block → `DocumentKind::Concept`.
4. Non-reserved `.md` without frontmatter → `DocumentKind::NonConformant` (remains searchable as prose with a `frontmatter-required` diagnostic; never invents conformance).

### OKF-YAML subset profile

Frontmatter obeys the normative OKF-YAML subset pinned by `tree-sitter-okf` (`docs/okf-yaml.md`):

- **Delimiters:** Opening `---` followed by LF or CRLF at byte 0 (after optional BOM). Leading blank lines or `----` are not delimiters. Closing `---` at column 0 terminates frontmatter (lenient trailing text on the closing line is accepted). Missing closing `---` sets `closed = false`, leaves body empty, and emits `frontmatter-unterminated`; apparent body text is never reinterpreted as verified metadata.
- **Supported syntax:** Block and flow mappings/sequences (including zero-indented block sequences and compact `- key: value`), plain/single-quoted/double-quoted/block (`|` and `>`) scalars with YAML 1.2 chomping and escapes, quoted keys, empty values (`null`), comments, `%YAML`/`%TAG` directives, anchors (`&a`), and bounded aliases (`*a`). Merge keys (`<<`) parse as ordinary keys without applying merges.
- **String scalar baseline:** Scalars are never implicitly typed as booleans, numbers, or dates. Known fields are parsed explicitly with raw authored strings preserved on failure.
- **Duplicate keys:** Last-value wins for the interpreted view; every duplicate occurrence is recorded with its key path and `SourceSpan` alongside a `duplicate-key` warning.
- **Out-of-subset constructs:** Explicit complex keys (`? key`), collection/alias keys, unbalanced flow collections, nesting deeper than `MAX_FRONTMATTER_DEPTH` (48), and other unsupported YAML features set `has_unsupported = true` and `partial_coverage = true` and emit `frontmatter-outside-subset` rather than rejecting the bundle.

### Trust, lifecycle, and staleness rules

| Field | Interpretation rule |
|---|---|
| `declared_trust_tier` | `unverified` when `verified` is absent; `human_reviewed` when at least one valid mapping entry has `by` starting with `human:`; `machine_confirmed` when all valid entries have non-empty non-`human:` `by`; `invalid` when `verified` is present but empty, non-mapping, or contains no valid entry. A bare mapping normalizes to a one-element list. |
| `verification_metadata_valid` | `true` only when every `verified` entry is a mapping with non-empty `by` and a valid timestamp `at` (or when `verified` is absent). Never elevates trust or claims cryptographic verification. |
| `edited_after_verification` | Advisory boolean set when `generated.at` (or explicitly supplied file modification time) is later than the newest valid `verified[].at`; never mutates `declared_trust_tier`. |
| `lifecycle_status` | Defaults to `"stable"` when `status` is absent or empty; retains unknown authored strings verbatim. |
| `content_staleness` | Evaluated against request-pinned `as_of`: `none` when `stale_after` is absent; `fresh` when `as_of < stale_after`; `stale` when `as_of >= stale_after`; `unknown` when unparseable. Default profile requires offset-bearing ISO 8601 (`Z` or `±hh:mm`); opt-in compatibility mode accepts date-only strings (midnight UTC) with a diagnostic. |
| `generated_at` | Reads `generated.at`, falling back to v0.1 `timestamp` when `generated` is absent. |
| `computation` | Preserves `runtime`, `parameters`, `computation`, `executor`, and `attester` fields (including path-valued references and receipt declarations) as structured discovery metadata without executing anything. |

---

## Markdown body, sections, and attribution

```
  Captured UTF-8 Bytes
          │
          ▼
  ┌───────────────────┐     ┌─────────────────────────────────────┐
  │ Frontmatter split │────►│ OKF-YAML scanner -> Frontmatter     │
  └─────────┬─────────┘     │   + SourceDeclaration[] + trust     │
            │               └──────────────────┬──────────────────┘
            ▼                                  │
  ┌───────────────────┐                        │ join by sources[].id
  │ GFM body parser   │                        ▼
  │  · ATX/Setext     │────► Sections · Regions (tables/fences)
  │  · Links/Images   │────► ReferenceOccurrence[] (links_to / cites)
  │  · Footnotes      │────► FootnoteDefinition[] (shared across citers)
  └───────────────────┘
```

- **Sections:** Powered by `pulldown-cmark` (CommonMark + GFM tables and footnotes with exact UTF-8 byte offsets), both ATX headings (stripping optional trailing `#` runs preceded by whitespace) and Setext headings build a strict nested `Section` tree under the owning `Concept` or reserved `DocumentRecord`. Empty headings emit a diagnostic and produce no section. Heading display text strips emphasis/code markers, link destinations, footnote markers, and HTML tags while decoding backslash escapes and HTML entities.
- **Source regions:** Body text is partitioned along section boundaries, GFM table boundaries (capturing the table header span), and fenced/indented code-block boundaries into bounded retrieval windows (`SOURCE_UNIT_LINES_MAX`).
- **Links and exclusions:** Inline links, full/collapsed/shortcut reference links, and inline/reference images emit `links_to` `ReferenceOccurrence` records owned by their innermost section, concept, document, or footnote definition. Links inside fenced code blocks, indented code blocks, inline code spans, and raw HTML blocks are ignored. Reference link labels normalize per CommonMark (trim, collapse internal whitespace, Unicode case-fold).
- **Per-claim attribution:** Every `[^label]` footnote reference joins strictly against `sources[].id` using exact case-sensitive matching (never list index or footnote prose). If two `sources[]` entries declare the same `id`, the parser emits `duplicate-source-id` and refuses to join arbitrarily. Unresolved footnote labels and unused source declarations are retained explicitly. Links inside a `FootnoteDefinition` attach to the `fn_` record linked to every citing occurrence rather than only the first citing section.

### Conformance diagnostics

| Code | Severity | Trigger |
|---|---|---|
| `frontmatter-required` | error | Non-reserved `.md` lacks frontmatter |
| `frontmatter-unterminated` | error | Opening `---` has no closing column-0 `---` |
| `type-required` | error | Concept frontmatter lacks a non-empty string `type` |
| `index-frontmatter` | error | `index.md` carries frontmatter other than root `okf_version` |
| `log-date-heading` | error | Level-2 heading in `log.md` is not `YYYY-MM-DD` |
| `frontmatter-outside-subset` | warning | Frontmatter contains unsupported YAML construct |
| `duplicate-key` | warning | Same mapping contains repeated key |
| `duplicate-source-id` | warning | Multiple `sources[]` entries share one `id` |
| `unresolved-citation` | info | Body `[^label]` matches no unique `sources[].id` |
| `syntax` | warning | Recoverable Markdown or structural anomaly |

---

## Link resolution and safety rules

`LinkResolver` in `okf-search-core` resolves `links_to`, local `cites`, and `field_ref` (`computation`, `executor`, `attester`) occurrences against the admitted file set of the owning bundle alone.

1. **Component separation:** Preserve raw authored destination, decoded path, optional `?query`, and optional `#fragment` independently.
2. **Resource classification:** URI schemes (`^[A-Za-z][A-Za-z0-9+.-]*:`) and scheme-relative `//host` classify as `external_uri`. Strings containing whitespace classify as `scope_descriptor`. Ambiguous spellings without path structure remain `unclassified` and retain their raw value.
3. **Single-pass decoding:** Decode Markdown escapes/entities once during parsing, then percent-decode `%XX` once during resolution (malformed `%` sequences or invalid UTF-8 remain literal). Reject NUL bytes and platform-absolute or drive-letter paths (`C:\...`) as `unsupported`.
4. **Bundle-root anchoring:** Leading `/` resolves from the registered bundle root (subdirectory `index.md` files never reset `/`). Relative paths resolve from the referring document's parent directory. Normalize `.` and `..`; climbing above bundle root returns `TargetState::OutsideBundle`.
5. **Directory targets:** Paths ending in `/` (or `.`, `..`) select `<dir>/index.md` when admitted; if absent and the directory contains admitted entries, return `TargetState::Directory` (navigable listing) rather than fabricating a document.
6. **Extensionless convenience:** For extensionless non-directory paths, try in deterministic order: exact authored path, `<path>.md`, `<path>/index.md`. When multiple candidates exist, select by precedence and attach a collision diagnostic.
7. **Path-valued frontmatter fallback:** When `compat_root_fallback` is enabled (default), relative path-valued frontmatter fields (`sources[].resource`, `computation`, `executor`, `attester`) try document-relative first, then bundle-root-relative, returning the resolution method (`document_relative` vs `bundle_root_fallback`) and emitting a warning if both exist. Strict mode disables fallback.
8. **Fragment preservation:** Same-document `#anchor` resolves to the owning document with `fragment = Some("anchor")` marked unverified; cross-document fragments preserve the anchor without claiming section-ID resolution.
9. **Admission isolation:** Targets excluded by admission policy return `TargetState::Excluded` and never leak titles, snippets, or metadata. Resolution never jumps across registered bundles, falls back to global title lookup, or follows symlinks.

---

## Implementation layout

```
crates/parser/src/
├── lib.rs             OkfParser implementing core::ports::DocumentParser
├── frontmatter.rs     OKF-YAML scanner, value tree, scalar escapes, aliases
├── markdown.rs        pulldown-cmark GFM block/inline walker, headings, links, footnotes
├── metadata.rs        Trust tier, lifecycle, ISO 8601 staleness, computation extraction
└── diagnostics.rs     OKF conformance checks and bounded diagnostic emission

crates/core/src/
└── resolve.rs         LinkResolver, percent-decode, path normalization, target states
```

---

## Assumptions and open questions

**Assumptions**

- Pure-Rust Markdown parsing (such as `pulldown-cmark` configured with GFM tables and footnotes, paired with a dedicated OKF-YAML scanner) yields exact byte spans compatible with `tree-sitter-okf` fixtures.
- All admitted OKF files are UTF-8 encoded; invalid UTF-8 or NUL-bearing binary files are excluded before parsing.

**Decisions**

- *Malformed `verified` handling.* **Return `DeclaredTrustTier::Invalid` and `verification_metadata_valid = false` on empty or malformed `verified` blocks.** Treating malformed entries as `unverified` hides authoring bugs, while treating them as `machine_confirmed` fabricates trust; an explicit `invalid` state resolves the discrepancy noted between `graph-search` and `tree-sitter-okf` helpers.
- *Footnote join policy.* **Exact case-sensitive match against `sources[].id` with no arbitrary duplicate join.** OKF §5.1 joins claims to source IDs explicitly; normalizing case or picking the first duplicate could silently attribute a claim to the wrong evidence source.
- *Markdown parser substrate.* **Use `pulldown-cmark` paired with a dedicated pure-Rust OKF-YAML frontmatter scanner.** `pulldown-cmark` is pure Rust (`wasm32-unknown-unknown` clean), implements full CommonMark + GFM tables + footnotes with exact byte ranges, and avoids writing and fuzzing a custom CommonMark parser from scratch.
- *Strict ISO 8601 `stale_after` default.* **Require offset-bearing ISO 8601 (`Z` or `±hh:mm`) by default per OKF v0.2, with date-only compatibility behind an explicit `lenient_dates` option.** Enforcing the specification default prevents host-timezone ambiguity while still letting callers opt into bare dates when needed.
- *Symlink policy.* **Do not follow symlinks during enumeration or link resolution.** Following symlinks enables bundle-boundary escape and creates non-portable behavior relative to virtual/WASM bundles.

**Open questions**

(None at this stage.)
