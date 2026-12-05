//! Bundle-scoped link, citation, and frontmatter path resolution (`LinkResolver`).
//!
//! Enforces all 9 resolution and safety rules from `02-okf-parsing-and-resolution.md`:
//! single-pass percent decoding, NUL/drive-letter rejection, bundle-root anchoring,
//! `.`/`..` boundary checks, directory index fallback, extensionless convenience with
//! collision diagnostics, frontmatter root fallback, fragment preservation, and
//! admission-exclusion isolation.

use std::collections::{BTreeMap, BTreeSet};

use okf_search_types::{
    BundleKey, Diagnostic, DiagnosticSeverity, DocumentId, DocumentKind, EntityId, RelativePath,
    ResolutionMethod, ResourceKind, SourceSpan, TargetResolution, TargetState,
};

/// Decomposed authored destination components.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestinationParts {
    /// Path portion before `?` or `#`.
    pub path_part: String,
    /// Optional `?query` string without leading `?`.
    pub query: Option<String>,
    /// Optional `#fragment` string without leading `#`.
    pub fragment: Option<String>,
}

/// Admitted target entry visible to `LinkResolver` within one bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmittedTarget {
    /// Target entity ID (`con_` for concepts, `doc_` for reserved/non-conformant/artifacts).
    pub entity_id: EntityId,
    /// Owning document ID.
    pub document_id: DocumentId,
    /// Document kind.
    pub kind: DocumentKind,
    /// Display name (concept title or relative path).
    pub display: String,
}

/// Bundle-local view of admitted targets, directories, and explicitly excluded paths.
#[derive(Debug, Clone, Default)]
pub struct BundleTargetIndex {
    /// Admitted targets keyed by normalized bundle-relative path.
    pub targets: BTreeMap<String, AdmittedTarget>,
    /// Non-empty directory prefixes containing at least one admitted entry.
    pub directories: BTreeSet<String>,
    /// Explicitly excluded bundle-relative paths (never leaked in results).
    pub excluded_paths: BTreeSet<String>,
}

impl BundleTargetIndex {
    /// Registers an admitted target and all its ancestor directory prefixes.
    pub fn insert_admitted(&mut self, relative_path: &RelativePath, target: AdmittedTarget) {
        assert_ne!(relative_path.as_str(), "");
        let mut dir = relative_path.parent_dir();
        while !dir.is_empty() {
            self.directories.insert(dir.to_owned());
            dir = match dir.rsplit_once('/') {
                Some((parent, _)) => parent,
                None => "",
            };
        }
        self.targets
            .insert(relative_path.as_str().to_owned(), target);
        assert!(self.targets.contains_key(relative_path.as_str()));
    }
}

/// Outcome of resolving one reference occurrence, including dependency tracking sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolutionOutcome {
    /// Decoded path component when applicable.
    pub decoded_path: Option<String>,
    /// Preserved query component.
    pub query: Option<String>,
    /// Preserved fragment component.
    pub fragment: Option<String>,
    /// Structured target resolution.
    pub resolution: TargetResolution,
    /// Display label (`to_display` on `RelationEdge`).
    pub target_display: String,
    /// Normalized positive target paths resolved to.
    pub positive_targets: Vec<String>,
    /// Higher-precedence candidate paths whose creation would alter resolution.
    pub negative_candidates: Vec<String>,
    /// `<dir>/index.md` paths whose creation/removal affects directory targets.
    pub directory_index_deps: Vec<String>,
    /// Optional resolution diagnostic (collision or fallback ambiguity).
    pub diagnostic: Option<Diagnostic>,
}

/// Context needed to resolve a single reference occurrence inside one document.
#[derive(Debug, Clone, Copy)]
pub struct ResolveContext<'a> {
    /// Owning bundle key.
    pub bundle_key: &'a BundleKey,
    /// Referring document ID.
    pub document_id: &'a DocumentId,
    /// Referring entity ID (concept or document) for same-document `#fragment`.
    pub self_entity_id: &'a EntityId,
    /// Referring document's normalized path.
    pub source_path: &'a RelativePath,
    /// Span of the reference occurrence (used for optional diagnostics).
    pub span: SourceSpan,
    /// `true` for path-valued frontmatter fields eligible for `compat_root_fallback`.
    pub is_frontmatter_path: bool,
    /// Whether `compat_root_fallback` is enabled for frontmatter relative paths.
    pub compat_root_fallback: bool,
}

/// Splits an authored destination into path, optional `?query`, and optional `#fragment`.
#[must_use]
pub fn split_destination(raw: &str) -> DestinationParts {
    let (before_frag, fragment) = match raw.split_once('#') {
        Some((head, frag)) => (head, Some(frag.to_owned())),
        None => (raw, None),
    };
    let (path_part, query) = match before_frag.split_once('?') {
        Some((head, q)) => (head.to_owned(), Some(q.to_owned())),
        None => (before_frag.to_owned(), None),
    };
    assert!(path_part.len() <= raw.len());
    assert!(fragment.as_ref().is_none_or(|f| f.len() <= raw.len()));
    DestinationParts {
        path_part,
        query,
        fragment,
    }
}

/// Classifies an authored `sources[].resource` string into `ResourceKind`.
#[must_use]
pub fn classify_resource(raw: &str) -> ResourceKind {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ResourceKind::Unclassified;
    }
    if has_windows_drive_prefix(trimmed) {
        return ResourceKind::LocalPath;
    }
    if trimmed.starts_with("//") || has_uri_scheme(trimmed) {
        return ResourceKind::ExternalUri;
    }
    if trimmed.chars().any(char::is_whitespace) {
        return ResourceKind::ScopeDescriptor;
    }
    let parts = split_destination(trimmed);
    let looks_like_path = parts.path_part.contains('/')
        || parts.path_part.starts_with('.')
        || parts.path_part.contains('\\')
        || has_file_extension(&parts.path_part);
    let kind = if looks_like_path {
        ResourceKind::LocalPath
    } else {
        ResourceKind::Unclassified
    };
    assert!(
        kind != ResourceKind::ExternalUri || trimmed.contains(':') || trimmed.starts_with("//")
    );
    kind
}

/// Performs single-pass RFC 3986 `%XX` percent-decoding while leaving malformed sequences or
/// invalid UTF-8 bytes literal.
#[must_use]
pub fn percent_decode_once(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut idx: usize = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%' {
            let (decoded, consumed) = decode_percent_run(bytes, idx);
            out.push_str(&decoded);
            idx = idx.saturating_add(consumed);
        } else {
            let ch = input[idx..].chars().next().unwrap_or('\0');
            out.push(ch);
            idx = idx.saturating_add(ch.len_utf8());
        }
    }
    assert!(out.len() <= input.len());
    assert_eq!(idx, bytes.len());
    out
}

/// Resolves one authored Markdown link or path-valued frontmatter reference against `index`.
#[must_use]
pub fn resolve_reference(
    ctx: &ResolveContext<'_>,
    raw_destination: &str,
    index: &BundleTargetIndex,
) -> ResolutionOutcome {
    assert_ne!(ctx.source_path.as_str(), "");
    let parts = split_destination(raw_destination);

    if raw_destination.as_bytes().contains(&0) || has_unsupported_path_syntax(&parts.path_part) {
        return simple_outcome(raw_destination, None, parts, TargetState::Unsupported, None);
    }
    if parts.path_part.starts_with("//") || has_uri_scheme(&parts.path_part) {
        return simple_outcome(raw_destination, None, parts, TargetState::External, None);
    }
    if parts.path_part.is_empty() {
        return resolve_same_document_fragment(ctx, raw_destination, parts);
    }

    let decoded = percent_decode_once(&parts.path_part);
    if decoded.as_bytes().contains(&0) || has_unsupported_path_syntax(&decoded) {
        return simple_outcome(
            raw_destination,
            Some(decoded),
            parts,
            TargetState::Unsupported,
            None,
        );
    }

    let is_root_anchored = decoded.starts_with('/');
    let base_dir = if is_root_anchored {
        ""
    } else {
        ctx.source_path.parent_dir()
    };
    let primary_method = if is_root_anchored {
        ResolutionMethod::BundleRoot
    } else {
        ResolutionMethod::DocumentRelative
    };

    let primary = resolve_relative_to_base(
        ctx,
        raw_destination,
        &decoded,
        &parts,
        base_dir,
        primary_method,
        index,
    );

    if ctx.is_frontmatter_path
        && ctx.compat_root_fallback
        && !is_root_anchored
        && !ctx.source_path.parent_dir().is_empty()
    {
        return apply_frontmatter_fallback(ctx, raw_destination, &decoded, &parts, primary, index);
    }

    assert!(
        primary.resolution.state != TargetState::Resolved || primary.resolution.target_id.is_some()
    );
    primary
}

fn apply_frontmatter_fallback(
    ctx: &ResolveContext<'_>,
    raw_destination: &str,
    decoded: &str,
    parts: &DestinationParts,
    mut primary: ResolutionOutcome,
    index: &BundleTargetIndex,
) -> ResolutionOutcome {
    assert!(ctx.is_frontmatter_path);
    assert!(ctx.compat_root_fallback);
    // Never bypass an excluded document-relative target via root fallback.
    if primary.resolution.state == TargetState::Excluded {
        return primary;
    }
    let fallback = resolve_relative_to_base(
        ctx,
        raw_destination,
        decoded,
        parts,
        "",
        ResolutionMethod::BundleRootFallback,
        index,
    );
    if primary.resolution.state == TargetState::Resolved {
        if fallback.resolution.state == TargetState::Resolved
            && fallback.resolution.target_path != primary.resolution.target_path
            && primary.diagnostic.is_none()
        {
            primary.diagnostic = Some(make_warning(
                ctx,
                "syntax",
                "frontmatter relative path exists at both document-relative and bundle-root locations",
            ));
        }
        primary
            .negative_candidates
            .extend(fallback.positive_targets);
        primary
            .negative_candidates
            .extend(fallback.negative_candidates);
        primary
            .directory_index_deps
            .extend(fallback.directory_index_deps);
        return primary;
    }
    if fallback.resolution.state == TargetState::Resolved
        || fallback.resolution.state == TargetState::Directory
        || fallback.resolution.state == TargetState::Excluded
    {
        let mut chosen = fallback;
        chosen
            .negative_candidates
            .extend(primary.negative_candidates);
        chosen
            .directory_index_deps
            .extend(primary.directory_index_deps);
        return chosen;
    }
    primary
        .negative_candidates
        .extend(fallback.negative_candidates);
    primary
        .directory_index_deps
        .extend(fallback.directory_index_deps);
    primary
}

#[allow(clippy::too_many_arguments)] // Internal helper threading decoded link components and base method.
fn resolve_relative_to_base(
    ctx: &ResolveContext<'_>,
    raw_destination: &str,
    decoded: &str,
    parts: &DestinationParts,
    base_dir: &str,
    base_method: ResolutionMethod,
    index: &BundleTargetIndex,
) -> ResolutionOutcome {
    let trailing_slash = decoded.ends_with('/') || decoded == "." || decoded == "..";
    let Some(normalized) = normalize_bundle_path(base_dir, decoded) else {
        return simple_outcome(
            raw_destination,
            Some(decoded.to_owned()),
            parts.clone(),
            TargetState::OutsideBundle,
            None,
        );
    };
    if trailing_slash || normalized.is_empty() {
        return resolve_directory_target(ctx, raw_destination, decoded, &normalized, parts, index);
    }
    if index.excluded_paths.contains(&normalized) {
        return excluded_outcome(raw_destination, decoded, &normalized, parts);
    }

    let has_ext = has_file_extension(&normalized);
    if has_ext {
        return resolve_exact_candidate(
            raw_destination,
            decoded,
            &normalized,
            parts,
            base_method,
            index,
        );
    }
    resolve_extensionless(
        ctx,
        raw_destination,
        decoded,
        &normalized,
        parts,
        base_method,
        index,
    )
}

fn resolve_exact_candidate(
    raw_destination: &str,
    decoded: &str,
    normalized: &str,
    parts: &DestinationParts,
    method: ResolutionMethod,
    index: &BundleTargetIndex,
) -> ResolutionOutcome {
    assert_ne!(normalized, "");
    if let Some(target) = index.targets.get(normalized) {
        return ResolutionOutcome {
            decoded_path: Some(decoded.to_owned()),
            query: parts.query.clone(),
            fragment: parts.fragment.clone(),
            resolution: TargetResolution {
                state: TargetState::Resolved,
                method: Some(method),
                target_id: Some(target.entity_id.clone()),
                target_path: Some(normalized.to_owned()),
                fragment_unverified: parts.fragment.clone(),
            },
            target_display: target.display.clone(),
            positive_targets: vec![normalized.to_owned()],
            negative_candidates: Vec::new(),
            directory_index_deps: Vec::new(),
            diagnostic: None,
        };
    }
    assert!(!index.targets.contains_key(normalized));
    ResolutionOutcome {
        decoded_path: Some(decoded.to_owned()),
        query: parts.query.clone(),
        fragment: parts.fragment.clone(),
        resolution: TargetResolution {
            state: TargetState::Missing,
            method: None,
            target_id: None,
            target_path: Some(normalized.to_owned()),
            fragment_unverified: parts.fragment.clone(),
        },
        target_display: raw_destination.to_owned(),
        positive_targets: Vec::new(),
        negative_candidates: vec![normalized.to_owned()],
        directory_index_deps: Vec::new(),
        diagnostic: None,
    }
}

#[allow(clippy::too_many_arguments)] // Internal helper threading extensionless candidate resolution context.
fn resolve_extensionless(
    ctx: &ResolveContext<'_>,
    raw_destination: &str,
    decoded: &str,
    normalized: &str,
    parts: &DestinationParts,
    base_method: ResolutionMethod,
    index: &BundleTargetIndex,
) -> ResolutionOutcome {
    assert_ne!(normalized, "");
    let md_candidate = format!("{normalized}.md");
    let dir_index = format!("{normalized}/index.md");
    let candidates = [
        (normalized.to_owned(), base_method),
        (md_candidate.clone(), ResolutionMethod::ExtensionlessMd),
        (dir_index.clone(), ResolutionMethod::DirectoryIndex),
    ];

    let mut matched: Vec<(&String, ResolutionMethod, &AdmittedTarget)> = Vec::new();
    let mut negative = Vec::new();
    for (cand, method) in &candidates {
        if let Some(target) = index.targets.get(cand) {
            matched.push((cand, *method, target));
        } else if matched.is_empty() {
            if index.excluded_paths.contains(cand) {
                return excluded_outcome(raw_destination, decoded, cand, parts);
            }
            negative.push(cand.clone());
        }
    }

    if let Some((chosen_path, chosen_method, target)) = matched.first() {
        let diag = if matched.len() > 1 {
            Some(make_warning(
                ctx,
                "syntax",
                "extensionless link matches multiple candidate files; selected highest precedence",
            ))
        } else {
            None
        };
        assert_ne!(matched.len(), 0);
        return ResolutionOutcome {
            decoded_path: Some(decoded.to_owned()),
            query: parts.query.clone(),
            fragment: parts.fragment.clone(),
            resolution: TargetResolution {
                state: TargetState::Resolved,
                method: Some(*chosen_method),
                target_id: Some(target.entity_id.clone()),
                target_path: Some((*chosen_path).clone()),
                fragment_unverified: parts.fragment.clone(),
            },
            target_display: target.display.clone(),
            positive_targets: vec![(*chosen_path).clone()],
            negative_candidates: negative,
            directory_index_deps: vec![dir_index],
            diagnostic: diag,
        };
    }

    if index.directories.contains(normalized) {
        return ResolutionOutcome {
            decoded_path: Some(decoded.to_owned()),
            query: parts.query.clone(),
            fragment: parts.fragment.clone(),
            resolution: TargetResolution {
                state: TargetState::Directory,
                method: Some(base_method),
                target_id: None,
                target_path: Some(normalized.to_owned()),
                fragment_unverified: parts.fragment.clone(),
            },
            target_display: raw_destination.to_owned(),
            positive_targets: vec![normalized.to_owned()],
            negative_candidates: negative,
            directory_index_deps: vec![dir_index],
            diagnostic: None,
        };
    }

    ResolutionOutcome {
        decoded_path: Some(decoded.to_owned()),
        query: parts.query.clone(),
        fragment: parts.fragment.clone(),
        resolution: TargetResolution {
            state: TargetState::Missing,
            method: None,
            target_id: None,
            target_path: Some(normalized.to_owned()),
            fragment_unverified: parts.fragment.clone(),
        },
        target_display: raw_destination.to_owned(),
        positive_targets: Vec::new(),
        negative_candidates: negative,
        directory_index_deps: vec![dir_index],
        diagnostic: None,
    }
}

fn resolve_directory_target(
    _ctx: &ResolveContext<'_>,
    raw_destination: &str,
    decoded: &str,
    normalized_dir: &str,
    parts: &DestinationParts,
    index: &BundleTargetIndex,
) -> ResolutionOutcome {
    let dir_index = if normalized_dir.is_empty() {
        "index.md".to_owned()
    } else {
        format!("{normalized_dir}/index.md")
    };
    if index.excluded_paths.contains(&dir_index) {
        return excluded_outcome(raw_destination, decoded, &dir_index, parts);
    }
    if let Some(target) = index.targets.get(&dir_index) {
        assert_ne!(target.display, "");
        return ResolutionOutcome {
            decoded_path: Some(decoded.to_owned()),
            query: parts.query.clone(),
            fragment: parts.fragment.clone(),
            resolution: TargetResolution {
                state: TargetState::Resolved,
                method: Some(ResolutionMethod::DirectoryIndex),
                target_id: Some(target.entity_id.clone()),
                target_path: Some(dir_index.clone()),
                fragment_unverified: parts.fragment.clone(),
            },
            target_display: target.display.clone(),
            positive_targets: vec![dir_index.clone()],
            negative_candidates: Vec::new(),
            directory_index_deps: vec![dir_index],
            diagnostic: None,
        };
    }
    let dir_exists = if normalized_dir.is_empty() {
        !index.targets.is_empty()
    } else {
        index.directories.contains(normalized_dir)
    };
    let state = if dir_exists {
        TargetState::Directory
    } else {
        TargetState::Missing
    };
    assert!(matches!(
        state,
        TargetState::Directory | TargetState::Missing
    ));
    ResolutionOutcome {
        decoded_path: Some(decoded.to_owned()),
        query: parts.query.clone(),
        fragment: parts.fragment.clone(),
        resolution: TargetResolution {
            state,
            method: dir_exists.then_some(ResolutionMethod::DirectoryIndex),
            target_id: None,
            target_path: (!normalized_dir.is_empty()).then(|| normalized_dir.to_owned()),
            fragment_unverified: parts.fragment.clone(),
        },
        target_display: raw_destination.to_owned(),
        positive_targets: if dir_exists && !normalized_dir.is_empty() {
            vec![normalized_dir.to_owned()]
        } else {
            Vec::new()
        },
        negative_candidates: {
            let mut neg = vec![dir_index.clone()];
            // Record missing directory path so creating any file under `normalized_dir/` rebinds `Missing -> Directory`.
            if !dir_exists && !normalized_dir.is_empty() {
                neg.push(normalized_dir.to_owned());
            }
            neg
        },
        directory_index_deps: vec![dir_index],
        diagnostic: None,
    }
}

fn resolve_same_document_fragment(
    ctx: &ResolveContext<'_>,
    _raw_destination: &str,
    parts: DestinationParts,
) -> ResolutionOutcome {
    assert_ne!(ctx.source_path.as_str(), "");
    assert_ne!(ctx.self_entity_id.as_str(), "");
    ResolutionOutcome {
        decoded_path: Some(ctx.source_path.as_str().to_owned()),
        query: parts.query,
        fragment: parts.fragment.clone(),
        resolution: TargetResolution {
            state: TargetState::Resolved,
            method: Some(ResolutionMethod::SameDocumentFragment),
            target_id: Some(ctx.self_entity_id.clone()),
            target_path: Some(ctx.source_path.as_str().to_owned()),
            fragment_unverified: parts.fragment,
        },
        target_display: ctx.source_path.as_str().to_owned(),
        positive_targets: vec![ctx.source_path.as_str().to_owned()],
        negative_candidates: Vec::new(),
        directory_index_deps: Vec::new(),
        diagnostic: None,
    }
}

fn excluded_outcome(
    raw_destination: &str,
    decoded: &str,
    candidate: &str,
    parts: &DestinationParts,
) -> ResolutionOutcome {
    assert_ne!(candidate, "");
    ResolutionOutcome {
        decoded_path: Some(decoded.to_owned()),
        query: parts.query.clone(),
        fragment: parts.fragment.clone(),
        resolution: TargetResolution {
            state: TargetState::Excluded,
            method: None,
            target_id: None,
            target_path: None,
            fragment_unverified: parts.fragment.clone(),
        },
        target_display: raw_destination.to_owned(),
        positive_targets: Vec::new(),
        negative_candidates: vec![candidate.to_owned()],
        directory_index_deps: Vec::new(),
        diagnostic: None,
    }
}

fn simple_outcome(
    raw_destination: &str,
    decoded_path: Option<String>,
    parts: DestinationParts,
    state: TargetState,
    diagnostic: Option<Diagnostic>,
) -> ResolutionOutcome {
    assert_ne!(state, TargetState::Resolved);
    ResolutionOutcome {
        decoded_path,
        query: parts.query,
        fragment: parts.fragment.clone(),
        resolution: TargetResolution {
            state,
            method: None,
            target_id: None,
            target_path: None,
            fragment_unverified: parts.fragment,
        },
        target_display: raw_destination.to_owned(),
        positive_targets: Vec::new(),
        negative_candidates: Vec::new(),
        directory_index_deps: Vec::new(),
        diagnostic,
    }
}

fn make_warning(ctx: &ResolveContext<'_>, code: &str, message: &str) -> Diagnostic {
    assert_ne!(code, "");
    assert_ne!(message, "");
    Diagnostic {
        code: code.to_owned(),
        severity: DiagnosticSeverity::Warning,
        bundle_key: Some(ctx.bundle_key.clone()),
        document_id: Some(ctx.document_id.clone()),
        relative_path: Some(ctx.source_path.clone()),
        span: Some(ctx.span),
        message: message.to_owned(),
    }
}

/// Resolves `decoded` relative to `base_dir`, returning `None` if `..` climbs above bundle root.
#[must_use]
pub fn normalize_bundle_path(base_dir: &str, decoded: &str) -> Option<String> {
    let mut stack: Vec<&str> = Vec::new();
    if !decoded.starts_with('/') && !base_dir.is_empty() {
        for seg in base_dir.split('/') {
            if !seg.is_empty() {
                stack.push(seg);
            }
        }
    }
    let trimmed = decoded.trim_start_matches('/');
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            stack.pop()?;
        } else {
            stack.push(seg);
        }
    }
    let joined = stack.join("/");
    assert!(!joined.starts_with('/'));
    assert!(!joined.ends_with('/'));
    Some(joined)
}

fn has_uri_scheme(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    if has_windows_drive_prefix(s) {
        return false;
    }
    for (idx, &b) in bytes.iter().enumerate().skip(1) {
        if b == b':' {
            return idx >= 2;
        }
        if !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) {
            return false;
        }
    }
    false
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && matches!(b.get(2), Some(b'\\' | b'/') | None)
}

fn has_unsupported_path_syntax(path: &str) -> bool {
    path.as_bytes().contains(&0)
        || has_windows_drive_prefix(path)
        || path.starts_with('\\')
        || path.contains('\\')
}

fn has_file_extension(path: &str) -> bool {
    let file_name = match path.rsplit_once('/') {
        Some((_, tail)) => tail,
        None => path,
    };
    match file_name.rsplit_once('.') {
        Some((stem, ext)) => !stem.is_empty() && !ext.is_empty(),
        None => false,
    }
}

fn decode_percent_run(bytes: &[u8], start: usize) -> (String, usize) {
    assert_eq!(bytes[start], b'%');
    let mut raw_bytes = Vec::new();
    let mut cursor = start;
    while cursor.saturating_add(2) < bytes.len() && bytes[cursor] == b'%' {
        let Some(hi) = hex_val(bytes[cursor.saturating_add(1)]) else {
            break;
        };
        let Some(lo) = hex_val(bytes[cursor.saturating_add(2)]) else {
            break;
        };
        raw_bytes.push((hi << 4) | lo);
        cursor = cursor.saturating_add(3);
    }
    if raw_bytes.is_empty() {
        return ("%".to_owned(), 1);
    }
    let consumed = cursor.saturating_sub(start);
    assert!(consumed >= 3);
    match String::from_utf8(raw_bytes) {
        Ok(valid) => (valid, consumed),
        Err(_) => (
            String::from_utf8_lossy(&bytes[start..cursor]).into_owned(),
            consumed,
        ),
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b.saturating_sub(b'0')),
        b'a'..=b'f' => Some(b.saturating_sub(b'a').saturating_add(10)),
        b'A'..=b'F' => Some(b.saturating_sub(b'A').saturating_add(10)),
        _ => None,
    }
}
