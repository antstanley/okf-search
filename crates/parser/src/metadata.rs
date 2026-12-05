//! OKF v0.2 metadata interpreter: document classification, trust tiers, lifecycle/staleness,
//! `sources[]` extraction, and passive computation contract fields.

use std::collections::{BTreeMap, BTreeSet};

use okf_search_core::{ParseLimits, ParsedFieldRef, ParsedSourceDecl};
use okf_search_types::{
    ComputationMetadata, DeclaredTrustTier, Diagnostic, DiagnosticSeverity, DocumentKind,
    FieldRole, Frontmatter, LifecycleSummary, MetadataValue, RelativePath, Timestamp, TrustSummary,
    VerifiedEntry,
};

use crate::diagnostics::push_diag;

/// Interpreted frontmatter metadata ready to assemble into `ParsedDocument`.
#[derive(Debug)]
pub struct InterpretedMetadata {
    /// OKF §3.1 document classification.
    pub kind: DocumentKind,
    /// `okf_version` declared on root `index.md`, if present.
    pub okf_version: Option<String>,
    /// Authored non-empty `title`, or filename stem fallback.
    pub title: String,
    /// Authored non-empty `type`, if present.
    pub concept_type: Option<String>,
    /// Authored `description`, if present.
    pub description: Option<String>,
    /// Authored `resource`, if present.
    pub resource: Option<String>,
    /// Ordered deduplicated tags.
    pub tags: Vec<String>,
    /// Interpreted trust summary.
    pub trust: TrustSummary,
    /// Interpreted lifecycle and staleness summary.
    pub lifecycle: LifecycleSummary,
    /// Optional passive computation metadata.
    pub computation: Option<ComputationMetadata>,
    /// Extracted `sources[]` declarations.
    pub source_decls: Vec<ParsedSourceDecl>,
    /// Path-valued frontmatter field references (`computation`, `executor`, `attester`).
    pub field_refs: Vec<ParsedFieldRef>,
}

/// Classifies the document and interprets all OKF v0.2 metadata fields from `frontmatter`.
#[must_use]
pub fn interpret_metadata(
    relative_path: &RelativePath,
    frontmatter: Option<&Frontmatter>,
    lenient_dates: bool,
    limits: ParseLimits,
    diagnostics: &mut Vec<Diagnostic>,
) -> InterpretedMetadata {
    let kind = classify_document(relative_path, frontmatter);
    let fallback_title = relative_path.file_stem().to_owned();
    assert_ne!(fallback_title, "");

    let Some(fm) = frontmatter else {
        return InterpretedMetadata {
            kind,
            okf_version: None,
            title: fallback_title,
            concept_type: None,
            description: None,
            resource: None,
            tags: Vec::new(),
            trust: TrustSummary::default(),
            lifecycle: LifecycleSummary::default(),
            computation: None,
            source_decls: Vec::new(),
            field_refs: Vec::new(),
        };
    };

    let okf_version = non_empty_string_field(fm, "okf_version");
    let title = non_empty_string_field(fm, "title").unwrap_or(fallback_title);
    let concept_type = non_empty_string_field(fm, "type");
    let description = non_empty_string_field(fm, "description");
    let resource = non_empty_string_field(fm, "resource");
    let tags = extract_tags(fm);
    let lifecycle = extract_lifecycle(fm, lenient_dates, limits, diagnostics);
    // Spec 02: unterminated frontmatter must never reinterpret apparent text as verified metadata.
    let trust = if fm.closed {
        extract_trust(fm, lifecycle.generated_at.as_deref(), lenient_dates)
    } else {
        TrustSummary::default()
    };
    let (computation, field_refs) = extract_computation(fm);
    let source_decls = extract_sources(fm, limits, diagnostics);

    assert_ne!(title, "");
    InterpretedMetadata {
        kind,
        okf_version,
        title,
        concept_type,
        description,
        resource,
        tags,
        trust,
        lifecycle,
        computation,
        source_decls,
        field_refs,
    }
}

/// Classifies a Markdown document strictly according to OKF §3.1.
#[must_use]
pub fn classify_document(
    relative_path: &RelativePath,
    frontmatter: Option<&Frontmatter>,
) -> DocumentKind {
    assert_ne!(relative_path.file_name(), "");
    let kind = match relative_path.file_name() {
        "index.md" => DocumentKind::Index,
        "log.md" => DocumentKind::Log,
        _ => {
            if frontmatter.is_some_and(|fm| fm.present) {
                DocumentKind::Concept
            } else {
                DocumentKind::NonConformant
            }
        }
    };
    assert_ne!(kind, DocumentKind::Artifact);
    kind
}

fn non_empty_string_field(fm: &Frontmatter, key: &str) -> Option<String> {
    fm.raw_fields
        .get(key)
        .and_then(MetadataValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn extract_tags(fm: &Frontmatter) -> Vec<String> {
    let Some(val) = fm.raw_fields.get("tags") else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    match val {
        MetadataValue::List { items, .. } => {
            for item in items {
                if let Some(s) = item.as_str() {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                        out.push(trimmed.to_owned());
                    }
                }
            }
        }
        MetadataValue::String { value, .. } => {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_owned());
            }
        }
        MetadataValue::Null { .. } | MetadataValue::Map { .. } => {}
    }
    assert_eq!(
        out.len(),
        seen.len()
            .max(usize::from(out.len() == 1 && seen.is_empty()))
    );
    out
}

fn extract_lifecycle(
    fm: &Frontmatter,
    lenient_dates: bool,
    limits: ParseLimits,
    diagnostics: &mut Vec<Diagnostic>,
) -> LifecycleSummary {
    let status = non_empty_string_field(fm, "status").unwrap_or_else(|| "stable".to_owned());
    let generated_at = fm
        .raw_fields
        .get("generated")
        .and_then(|v| v.get_map_field("at"))
        .and_then(MetadataValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| non_empty_string_field(fm, "timestamp"));

    let (stale_after, stale_after_raw) = match fm.raw_fields.get("stale_after") {
        Some(val) => match val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => {
                let parsed = if lenient_dates {
                    match Timestamp::parse_lenient(raw) {
                        Ok((ts, used_fallback)) => {
                            if used_fallback {
                                push_diag(
                                    diagnostics,
                                    limits.diagnostics_per_document_max,
                                    "syntax",
                                    DiagnosticSeverity::Warning,
                                    Some(val.span()),
                                    "stale_after accepted via lenient_dates compatibility mode without explicit timezone offset",
                                );
                            }
                            Some(ts)
                        }
                        Err(_) => None,
                    }
                } else {
                    Timestamp::parse(raw).ok()
                };
                (parsed, Some(raw.to_owned()))
            }
            None => (None, None),
        },
        None => (None, None),
    };

    assert_ne!(status.trim(), "");
    LifecycleSummary {
        status,
        generated_at,
        stale_after,
        stale_after_raw,
        staleness: None,
    }
}

fn extract_trust(
    fm: &Frontmatter,
    generated_at: Option<&str>,
    lenient_dates: bool,
) -> TrustSummary {
    let Some(verified_val) = fm.raw_fields.get("verified") else {
        return TrustSummary::default();
    };

    let raw_items: Vec<&MetadataValue> = match verified_val {
        MetadataValue::Map { .. } => vec![verified_val],
        MetadataValue::List { items, .. } => items.iter().collect(),
        MetadataValue::Null { .. } | MetadataValue::String { .. } => {
            return TrustSummary {
                declared_trust_tier: DeclaredTrustTier::Invalid,
                verification_metadata_valid: false,
                verified_entries: Vec::new(),
                edited_after_verification: false,
            };
        }
    };

    if raw_items.is_empty() {
        return TrustSummary {
            declared_trust_tier: DeclaredTrustTier::Invalid,
            verification_metadata_valid: false,
            verified_entries: Vec::new(),
            edited_after_verification: false,
        };
    }

    let mut entries = Vec::with_capacity(raw_items.len());
    let mut all_valid = true;
    let mut any_valid = false;
    let mut any_human = false;
    let mut newest_verified_at: Option<Timestamp> = None;

    for item in raw_items {
        let entry = parse_verified_entry(item, lenient_dates, &mut newest_verified_at);
        if entry.valid {
            any_valid = true;
            if entry
                .by
                .as_deref()
                .is_some_and(|actor| actor.starts_with("human:"))
            {
                any_human = true;
            }
        } else {
            all_valid = false;
        }
        entries.push(entry);
    }

    let declared_trust_tier = if !any_valid {
        DeclaredTrustTier::Invalid
    } else if any_human {
        DeclaredTrustTier::HumanReviewed
    } else {
        DeclaredTrustTier::MachineConfirmed
    };

    let edited_after_verification = match (generated_at, newest_verified_at) {
        (Some(gen_str), Some(latest_ver)) => {
            parse_ts(gen_str, lenient_dates).is_some_and(|gen_ts| gen_ts > latest_ver)
        }
        _ => false,
    };

    assert!(!(declared_trust_tier == DeclaredTrustTier::Invalid && any_valid));
    TrustSummary {
        declared_trust_tier,
        verification_metadata_valid: all_valid,
        verified_entries: entries,
        edited_after_verification,
    }
}

fn parse_verified_entry(
    item: &MetadataValue,
    lenient_dates: bool,
    newest_verified_at: &mut Option<Timestamp>,
) -> VerifiedEntry {
    if item.as_map().is_none() {
        return VerifiedEntry {
            by: None,
            at: None,
            method: None,
            note: None,
            valid: false,
        };
    }
    let by = item
        .get_map_field("by")
        .and_then(MetadataValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let at = item
        .get_map_field("at")
        .and_then(MetadataValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let method = item
        .get_map_field("method")
        .and_then(MetadataValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let note = item
        .get_map_field("note")
        .and_then(MetadataValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let parsed_at = at.as_deref().and_then(|s| parse_ts(s, lenient_dates));
    let valid = by.is_some() && parsed_at.is_some();
    if valid && let Some(ts) = parsed_at {
        *newest_verified_at = match newest_verified_at.take() {
            Some(prev) if prev >= ts => Some(prev),
            _ => Some(ts),
        };
    }
    VerifiedEntry {
        by,
        at,
        method,
        note,
        valid,
    }
}

fn parse_ts(raw: &str, lenient: bool) -> Option<Timestamp> {
    if lenient {
        Timestamp::parse_lenient(raw).ok().map(|(ts, _)| ts)
    } else {
        Timestamp::parse(raw).ok()
    }
}

fn extract_computation(fm: &Frontmatter) -> (Option<ComputationMetadata>, Vec<ParsedFieldRef>) {
    let runtime = non_empty_string_field(fm, "runtime");
    let parameters = fm.raw_fields.get("parameters").cloned();
    let computation = fm.raw_fields.get("computation").cloned();
    let executor = fm.raw_fields.get("executor").cloned();
    let attester = fm.raw_fields.get("attester").cloned();

    let mut refs = Vec::new();
    collect_field_ref(computation.as_ref(), FieldRole::Computation, &mut refs);
    collect_field_ref(executor.as_ref(), FieldRole::Executor, &mut refs);
    collect_field_ref(attester.as_ref(), FieldRole::Attester, &mut refs);

    let has_any = runtime.is_some()
        || parameters.is_some()
        || computation.is_some()
        || executor.is_some()
        || attester.is_some();
    let meta = has_any.then_some(ComputationMetadata {
        runtime,
        parameters,
        computation,
        executor,
        attester,
    });
    (meta, refs)
}

fn collect_field_ref(val: Option<&MetadataValue>, role: FieldRole, out: &mut Vec<ParsedFieldRef>) {
    let Some(v) = val else {
        return;
    };
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            out.push(ParsedFieldRef {
                field_role: role,
                raw_value: trimmed.to_owned(),
                span: v.span(),
            });
        }
    } else if let Some(res_val) = v.get_map_field("resource")
        && let Some(s) = res_val.as_str()
    {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            out.push(ParsedFieldRef {
                field_role: role,
                raw_value: trimmed.to_owned(),
                span: res_val.span(),
            });
        }
    }
}

fn extract_sources(
    fm: &Frontmatter,
    limits: ParseLimits,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<ParsedSourceDecl> {
    let Some(items) = fm
        .raw_fields
        .get("sources")
        .and_then(MetadataValue::as_list)
    else {
        return Vec::new();
    };
    let mut id_counts: BTreeMap<String, usize> = BTreeMap::new();
    for item in items {
        if let Some(sid) = item
            .get_map_field("id")
            .and_then(MetadataValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let entry = id_counts.entry(sid.to_owned()).or_insert(0);
            *entry = entry.saturating_add(1);
        }
    }

    let mut warned_dup_ids = BTreeSet::new();
    let mut decls = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let source_id = item
            .get_map_field("id")
            .and_then(MetadataValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let duplicate_id = source_id
            .as_ref()
            .is_some_and(|sid| id_counts.get(sid).copied().unwrap_or(0) > 1);
        if duplicate_id
            && let Some(ref sid) = source_id
            && warned_dup_ids.insert(sid.clone())
        {
            push_diag(
                diagnostics,
                limits.diagnostics_per_document_max,
                "duplicate-source-id",
                DiagnosticSeverity::Warning,
                Some(item.span()),
                format!("multiple sources[] entries share duplicate id '{sid}'"),
            );
        }

        let resource = item
            .get_map_field("resource")
            .and_then(MetadataValue::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_default();
        let title = item
            .get_map_field("title")
            .and_then(MetadataValue::as_str)
            .map(ToOwned::to_owned);
        let author = item
            .get_map_field("author")
            .and_then(MetadataValue::as_str)
            .map(ToOwned::to_owned);
        let (usage_count, usage_count_raw) = match item
            .get_map_field("usage_count")
            .and_then(MetadataValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => match raw.parse::<u64>() {
                Ok(n) => (Some(n), None),
                Err(_) => (None, Some(raw.to_owned())),
            },
            None => (None, None),
        };
        let modified_at = item
            .get_map_field("modified_at")
            .or_else(|| item.get_map_field("last_modified"))
            .and_then(MetadataValue::as_str)
            .map(ToOwned::to_owned);
        let usage_window = item
            .get_map_field("usage_window")
            .and_then(MetadataValue::as_str)
            .map(ToOwned::to_owned);

        decls.push(ParsedSourceDecl {
            source_id,
            declaration_ordinal: u32::try_from(idx).unwrap_or(u32::MAX),
            duplicate_id,
            resource,
            title,
            author,
            usage_count,
            usage_count_raw,
            modified_at,
            usage_window,
            span: item.span(),
        });
    }
    assert_eq!(decls.len(), items.len());
    decls
}
