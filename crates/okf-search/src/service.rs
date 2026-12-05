//! Borrowed query service (`SearchService<'a>`) executing all six read operations against any
//! `IndexStore` and `SourceProvider`.

use okf_search_core::{Clock, IndexStore, QueryContext, QueryEngine, SourceProvider, WorkLimits};
use okf_search_types::{
    DiagnosticsRequest, DiagnosticsResult, FreshnessMode, LookupRequest, LookupResult, ReadRequest,
    ReadResult, RelationsRequest, RelationsResult, SearchRequest, SearchResult, StatusRequest,
    StatusResult, Timestamp,
};
use tracing::debug;

use crate::Result;

/// Scoped read service borrowed from a `KnowledgeIndex` or `MemoryIndex`.
pub struct SearchService<'a> {
    store: &'a dyn IndexStore,
    source: &'a dyn SourceProvider,
    clock: &'a dyn Clock,
    work_limits: WorkLimits,
    as_of: Option<Timestamp>,
    freshness: FreshnessMode,
}

impl<'a> SearchService<'a> {
    pub(crate) fn new(
        store: &'a dyn IndexStore,
        source: &'a dyn SourceProvider,
        clock: &'a dyn Clock,
        freshness: FreshnessMode,
    ) -> Self {
        assert_ne!(clock.now_utc().as_str(), "");
        Self {
            store,
            source,
            clock,
            work_limits: WorkLimits::default(),
            as_of: None,
            freshness,
        }
    }

    /// Overrides the base work limits applied to subsequent query calls on this service handle.
    #[must_use]
    pub const fn with_work_limits(mut self, limits: WorkLimits) -> Self {
        self.work_limits = limits;
        self
    }

    /// Pins the evaluation instant used for `stale_after` staleness checks when requests omit `as_of`.
    #[must_use]
    pub fn with_as_of(mut self, instant: Timestamp) -> Self {
        assert_ne!(instant.as_str(), "");
        self.as_of = Some(instant);
        self
    }

    /// Overrides the default freshness verification mode for subsequent query calls.
    #[must_use]
    pub const fn with_freshness(mut self, mode: FreshnessMode) -> Self {
        self.freshness = mode;
        self
    }

    fn query_context(&self) -> QueryContext<'a> {
        QueryContext {
            clock: self.clock,
            source: self.source,
            default_freshness: self.freshness,
            as_of_override: self.as_of.clone(),
            work_limits: self.work_limits,
        }
    }

    /// Executes exact or prefix navigation (`lookup`) with zero conceptual fallback.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] on invalid requests, missing index, or budget exhaustion.
    pub fn lookup(&self, request: &LookupRequest) -> Result<LookupResult> {
        debug!(by = ?request.by, "executing lookup");
        let qctx = self.query_context();
        QueryEngine::lookup(self.store, request, &qctx).map_err(Into::into)
    }

    /// Executes ranked, positional (`phrase`/`near`), or literal search.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] on invalid requests, missing index, or unavailable source text.
    pub fn search(&self, request: &SearchRequest) -> Result<SearchResult> {
        debug!(intent = ?request.intent, "executing search");
        let qctx = self.query_context();
        QueryEngine::search(self.store, request, &qctx).map_err(Into::into)
    }

    /// Executes bounded authored graph traversal (`relations`) from an anchor entity.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if the anchor entity does not exist or validation fails.
    pub fn relations(&self, request: &RelationsRequest) -> Result<RelationsResult> {
        debug!(seed_id = %request.seed_id, "executing relations");
        let qctx = self.query_context();
        QueryEngine::relations(self.store, request, &qctx).map_err(Into::into)
    }

    /// Executes hash-verified source slicing (`read`) for an entity or document path.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if the target is missing, drifted, or source bytes are unavailable.
    pub fn read(&self, request: &ReadRequest) -> Result<ReadResult> {
        debug!("executing read");
        let qctx = self.query_context();
        QueryEngine::read(self.store, request, &qctx).map_err(Into::into)
    }

    /// Returns committed generation metadata, counts, coverage, and optional staleness inspection.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if no generation exists or freshness inspection fails.
    pub fn status(&self, request: &StatusRequest) -> Result<StatusResult> {
        debug!("executing status");
        let qctx = self.query_context();
        QueryEngine::status(self.store, request, &qctx).map_err(Into::into)
    }

    /// Returns bounded conformance, metadata, and link/citation diagnostics.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] on invalid filter limits or missing generation.
    pub fn diagnostics(&self, request: &DiagnosticsRequest) -> Result<DiagnosticsResult> {
        debug!("executing diagnostics");
        let qctx = self.query_context();
        QueryEngine::diagnostics(self.store, request, &qctx).map_err(Into::into)
    }
}
