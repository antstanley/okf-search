//! WebAssembly (`wasm-bindgen`) adapter exposing `WasmOkfIndex` for universal Node.js and Web
//! browser usage with zero OS, filesystem, ambient clock, or C dependencies.

pub mod error;

use js_sys::{Array, Object, Reflect, Uint8Array};
use okf_search_core::id_gen::shard_bucket;
use okf_search_core::sharded::{
    export_sharded_snapshot, load_shard_into_store, open_from_shard_manifest,
};
use okf_search_core::snapshot::{decode_snapshot, encode_snapshot};
use okf_search_core::{
    FixedClock, IndexStore, MemoryStore, NullSourceProvider, Projector, ProjectorConfig,
    QueryContext, QueryEngine, WorkLimits,
};
use okf_search_parser::OkfParser;
use okf_search_types::{
    BundleKey, BundleRegistration, DiagnosticsRequest, DocumentInput, ErrorCode, FreshnessMode,
    LookupRequest, MutationOp, ReadRequest, RelationsRequest, RelativePath, SearchRequest,
    ShardedSnapshotOptions, SnapshotOptions, StatusRequest, Timestamp,
};
use serde::Deserialize;
use wasm_bindgen::prelude::*;

pub use crate::error::WasmError;

/// Result alias for `okf-search-wasm`.
pub type Result<T> = std::result::Result<T, WasmError>;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateIndexOptions {
    #[serde(default)]
    compat_root_fallback: Option<bool>,
    #[serde(default)]
    lenient_dates: Option<bool>,
    #[serde(default)]
    as_of: Option<Timestamp>,
}

/// WebAssembly-exported OKF v0.2 knowledge index backed by `MemoryStore` and `OkfParser`.
#[wasm_bindgen]
pub struct WasmOkfIndex {
    store: MemoryStore,
    parser: OkfParser,
    clock: FixedClock,
    config: ProjectorConfig,
    disposed: bool,
}

#[wasm_bindgen]
impl WasmOkfIndex {
    /// Creates an empty OKF index configured from an optional JSON options string.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` `JsValue` if `options_json` is invalid.
    #[wasm_bindgen(js_name = create)]
    pub fn create(options_json: &str) -> std::result::Result<Self, JsValue> {
        let opts: CreateIndexOptions = parse_optional_json(options_json)?;
        let clock = opts.as_of.map_or_else(FixedClock::default, FixedClock::new);
        let config = ProjectorConfig {
            retain_source_text: true,
            compat_root_fallback: opts.compat_root_fallback.unwrap_or(true),
            lenient_dates: opts.lenient_dates.unwrap_or(false),
        };
        Ok(Self {
            store: MemoryStore::new(),
            parser: OkfParser::new(),
            clock,
            config,
            disposed: false,
        })
    }

    /// Reconstructs an index from verified single-file `OSNP` snapshot bytes.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` on snapshot corruption or version mismatch.
    #[wasm_bindgen(js_name = fromSnapshot)]
    pub fn from_snapshot(
        snapshot_bytes: &[u8],
        options_json: &str,
    ) -> std::result::Result<Self, JsValue> {
        let opts: CreateIndexOptions = parse_optional_json(options_json)?;
        let state = decode_snapshot(snapshot_bytes).map_err(WasmError::from)?;
        let clock = opts.as_of.map_or_else(
            || FixedClock::new(state.generation.created_at.clone()),
            FixedClock::new,
        );
        let config = ProjectorConfig {
            retain_source_text: true,
            compat_root_fallback: opts.compat_root_fallback.unwrap_or(true),
            lenient_dates: opts.lenient_dates.unwrap_or(false),
        };
        Ok(Self {
            store: MemoryStore::from_state(state),
            parser: OkfParser::new(),
            clock,
            config,
            disposed: false,
        })
    }

    /// Initializes a progressively hydrating sharded index from `manifest.osnm` bytes.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` if the manifest fails validation.
    #[wasm_bindgen(js_name = fromShardManifest)]
    pub fn from_shard_manifest(manifest_bytes: &[u8]) -> std::result::Result<Self, JsValue> {
        let store = open_from_shard_manifest(manifest_bytes).map_err(WasmError::from)?;
        Ok(Self {
            store,
            parser: OkfParser::new(),
            clock: FixedClock::default(),
            config: ProjectorConfig::default(),
            disposed: false,
        })
    }

    /// Verifies and hydrates one `.osns` shard frame, returning `ShardLoadState` JSON.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` if disposed or shard verification fails.
    #[wasm_bindgen(js_name = loadShard)]
    pub fn load_shard(&mut self, shard_bytes: &[u8]) -> std::result::Result<String, JsValue> {
        self.ensure_alive()?;
        let state = load_shard_into_store(&mut self.store, shard_bytes).map_err(WasmError::from)?;
        to_json_string(&state)
    }

    /// Returns the deterministic hash bucket index for `(bundle_key, relative_path)` if sharded.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` if disposed or arguments fail validation.
    #[wasm_bindgen(js_name = shardBucketFor)]
    pub fn shard_bucket_for(
        &self,
        bundle_key: &str,
        relative_path: &str,
    ) -> std::result::Result<Option<u32>, JsValue> {
        self.ensure_alive()?;
        let bk = BundleKey::parse(bundle_key).map_err(WasmError::from)?;
        let rp = RelativePath::parse(relative_path).map_err(WasmError::from)?;
        let Some(manifest) = self.store.shard_manifest() else {
            return Ok(None);
        };
        Ok(Some(shard_bucket(&bk, &rp, manifest.shard_count)))
    }

    /// Returns the current `ShardLoadState` JSON (or `"null"` when not sharded).
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` if disposed.
    #[wasm_bindgen(js_name = shardState)]
    pub fn shard_state(&self) -> std::result::Result<String, JsValue> {
        self.ensure_alive()?;
        let state = self
            .store
            .current_state_arc()
            .and_then(|s| s.shard_state.clone());
        to_json_string(&state)
    }

    /// Registers a bundle namespace from a `BundleRegistration` JSON string.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` if disposed, invalid, or duplicate.
    #[wasm_bindgen(js_name = registerBundle)]
    pub fn register_bundle(
        &mut self,
        bundle_json: &str,
        now_iso: &str,
    ) -> std::result::Result<(), JsValue> {
        self.ensure_alive()?;
        self.update_clock(now_iso)?;
        let bundle: BundleRegistration =
            serde_json::from_str(bundle_json).map_err(WasmError::from)?;
        let _report = self.run_mutations(&[MutationOp::RegisterBundle { bundle }])?;
        Ok(())
    }

    /// Unregisters a bundle namespace and deletes all its derived entities, returning `SyncReport` JSON.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` if disposed or bundle does not exist.
    #[wasm_bindgen(js_name = unregisterBundle)]
    pub fn unregister_bundle(
        &mut self,
        bundle_key: &str,
        now_iso: &str,
    ) -> std::result::Result<String, JsValue> {
        self.ensure_alive()?;
        self.update_clock(now_iso)?;
        let bk = BundleKey::parse(bundle_key).map_err(WasmError::from)?;
        let report = self.run_mutations(&[MutationOp::UnregisterBundle { bundle_key: bk }])?;
        to_json_string(&report)
    }

    /// Upserts one UTF-8 OKF document and repairs affected dependents, returning `MutationReport` JSON.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` on validation or mutation failure.
    #[wasm_bindgen(js_name = upsertDocument)]
    pub fn upsert_document(
        &mut self,
        bundle_key: &str,
        relative_path: &str,
        content: &str,
        now_iso: &str,
    ) -> std::result::Result<String, JsValue> {
        self.ensure_alive()?;
        self.update_clock(now_iso)?;
        let bk = BundleKey::parse(bundle_key).map_err(WasmError::from)?;
        let rp = RelativePath::parse(relative_path).map_err(WasmError::from)?;
        let report = self.run_mutations(&[MutationOp::UpsertDocument {
            bundle_key: bk,
            relative_path: rp,
            content: content.to_owned(),
        }])?;
        to_json_string(&report)
    }

    /// Removes one document and repairs incoming dependents, returning `MutationReport` JSON.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` on validation or mutation failure.
    #[wasm_bindgen(js_name = removeDocument)]
    pub fn remove_document(
        &mut self,
        bundle_key: &str,
        relative_path: &str,
        now_iso: &str,
    ) -> std::result::Result<String, JsValue> {
        self.ensure_alive()?;
        self.update_clock(now_iso)?;
        let bk = BundleKey::parse(bundle_key).map_err(WasmError::from)?;
        let rp = RelativePath::parse(relative_path).map_err(WasmError::from)?;
        let report = self.run_mutations(&[MutationOp::RemoveDocument {
            bundle_key: bk,
            relative_path: rp,
        }])?;
        to_json_string(&report)
    }

    /// Registers one non-Markdown local artifact link target, returning `MutationReport` JSON.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` on validation or mutation failure.
    #[wasm_bindgen(js_name = upsertArtifact)]
    pub fn upsert_artifact(
        &mut self,
        bundle_key: &str,
        relative_path: &str,
        now_iso: &str,
    ) -> std::result::Result<String, JsValue> {
        self.ensure_alive()?;
        self.update_clock(now_iso)?;
        let bk = BundleKey::parse(bundle_key).map_err(WasmError::from)?;
        let rp = RelativePath::parse(relative_path).map_err(WasmError::from)?;
        let report = self.run_mutations(&[MutationOp::UpsertArtifact {
            bundle_key: bk,
            relative_path: rp,
        }])?;
        to_json_string(&report)
    }

    /// Removes one non-Markdown local artifact link target, returning `MutationReport` JSON.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` on validation or mutation failure.
    #[wasm_bindgen(js_name = removeArtifact)]
    pub fn remove_artifact(
        &mut self,
        bundle_key: &str,
        relative_path: &str,
        now_iso: &str,
    ) -> std::result::Result<String, JsValue> {
        self.ensure_alive()?;
        self.update_clock(now_iso)?;
        let bk = BundleKey::parse(bundle_key).map_err(WasmError::from)?;
        let rp = RelativePath::parse(relative_path).map_err(WasmError::from)?;
        let report = self.run_mutations(&[MutationOp::RemoveArtifact {
            bundle_key: bk,
            relative_path: rp,
        }])?;
        to_json_string(&report)
    }

    /// Atomically replaces one bundle's entire document set from `DocumentInput[]` JSON.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` on validation or mutation failure.
    #[wasm_bindgen(js_name = replaceBundle)]
    pub fn replace_bundle(
        &mut self,
        bundle_key: &str,
        documents_json: &str,
        now_iso: &str,
    ) -> std::result::Result<String, JsValue> {
        self.ensure_alive()?;
        self.update_clock(now_iso)?;
        let bk = BundleKey::parse(bundle_key).map_err(WasmError::from)?;
        let documents: Vec<DocumentInput> =
            serde_json::from_str(documents_json).map_err(WasmError::from)?;
        let report = self.run_mutations(&[MutationOp::ReplaceBundle {
            bundle_key: bk,
            documents,
        }])?;
        to_json_string(&report)
    }

    /// Applies an atomic batch of `MutationOp[]` JSON operations, returning `MutationReport` JSON.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` on validation or mutation failure.
    #[wasm_bindgen(js_name = applyBatch)]
    pub fn apply_batch(
        &mut self,
        ops_json: &str,
        now_iso: &str,
    ) -> std::result::Result<String, JsValue> {
        self.ensure_alive()?;
        self.update_clock(now_iso)?;
        let ops: Vec<MutationOp> = serde_json::from_str(ops_json).map_err(WasmError::from)?;
        let report = self.run_mutations(&ops)?;
        to_json_string(&report)
    }

    /// Exports a compressed single-file `OSNP` snapshot as raw bytes (`Uint8Array` in JS).
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` if disposed or empty.
    #[wasm_bindgen(js_name = toSnapshot)]
    pub fn to_snapshot(&self, options_json: &str) -> std::result::Result<Vec<u8>, JsValue> {
        self.ensure_alive()?;
        let opts: SnapshotOptions = parse_optional_json(options_json)?;
        let snap = self.store.snapshot().map_err(WasmError::from)?;
        encode_snapshot(snap.state(), opts)
            .map_err(WasmError::from)
            .map_err(Into::into)
    }

    /// Exports a compressed sharded `OSNM`/`OSNS` bundle as a JS object with `Uint8Array` payloads.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` if disposed or empty.
    #[wasm_bindgen(js_name = toShardedSnapshot)]
    pub fn to_sharded_snapshot(&self, options_json: &str) -> std::result::Result<Object, JsValue> {
        self.ensure_alive()?;
        let opts: ShardedSnapshotOptions = parse_optional_json(options_json)?;
        let snap = self.store.snapshot().map_err(WasmError::from)?;
        let bundle = export_sharded_snapshot(snap.state(), opts).map_err(WasmError::from)?;

        let out = Object::new();
        let manifest_json = to_json_string(&bundle.manifest)?;
        let manifest_arr = Uint8Array::from(bundle.manifest_bytes.as_slice());
        set_js_prop(&out, "manifest_json", &JsValue::from_str(&manifest_json))?;
        set_js_prop(&out, "manifest_bytes", &manifest_arr.into())?;

        let shards_arr = Array::new();
        for shard in &bundle.shards {
            let entry = Object::new();
            let desc_json = to_json_string(&shard.descriptor)?;
            let bytes_arr = Uint8Array::from(shard.bytes.as_slice());
            set_js_prop(&entry, "descriptor_json", &JsValue::from_str(&desc_json))?;
            set_js_prop(&entry, "bytes", &bytes_arr.into())?;
            shards_arr.push(&entry);
        }
        set_js_prop(&out, "shards", &shards_arr.into())?;
        Ok(out)
    }

    /// Executes `lookup` from a canonical JSON `LookupRequest`, returning `LookupResult` JSON.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` on validation or query error.
    #[wasm_bindgen(js_name = lookup)]
    pub fn lookup(&self, request_json: &str) -> std::result::Result<String, JsValue> {
        self.ensure_alive()?;
        let req: LookupRequest = serde_json::from_str(request_json).map_err(WasmError::from)?;
        let qctx = self.query_context(req.as_of.clone());
        let res = QueryEngine::lookup(&self.store, &req, &qctx).map_err(WasmError::from)?;
        to_json_string(&res)
    }

    /// Executes `search` from a canonical JSON `SearchRequest`, returning `SearchResult` JSON.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` on validation or query error.
    #[wasm_bindgen(js_name = search)]
    pub fn search(&self, request_json: &str) -> std::result::Result<String, JsValue> {
        self.ensure_alive()?;
        let req: SearchRequest = serde_json::from_str(request_json).map_err(WasmError::from)?;
        let qctx = self.query_context(req.as_of.clone());
        let res = QueryEngine::search(&self.store, &req, &qctx).map_err(WasmError::from)?;
        to_json_string(&res)
    }

    /// Executes `relations` from a canonical JSON `RelationsRequest`, returning `RelationsResult` JSON.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` on validation or query error.
    #[wasm_bindgen(js_name = relations)]
    pub fn relations(&self, request_json: &str) -> std::result::Result<String, JsValue> {
        self.ensure_alive()?;
        let req: RelationsRequest = serde_json::from_str(request_json).map_err(WasmError::from)?;
        let qctx = self.query_context(req.as_of.clone());
        let res = QueryEngine::relations(&self.store, &req, &qctx).map_err(WasmError::from)?;
        to_json_string(&res)
    }

    /// Executes `read` from a canonical JSON `ReadRequest`, returning `ReadResult` JSON.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` on validation or source unavailability.
    #[wasm_bindgen(js_name = read)]
    pub fn read(&self, request_json: &str) -> std::result::Result<String, JsValue> {
        self.ensure_alive()?;
        let req: ReadRequest = serde_json::from_str(request_json).map_err(WasmError::from)?;
        let qctx = self.query_context(req.as_of.clone());
        let res = QueryEngine::read(&self.store, &req, &qctx).map_err(WasmError::from)?;
        to_json_string(&res)
    }

    /// Executes `status` from an optional JSON `StatusRequest`, returning `StatusResult` JSON.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` on validation or query error.
    #[wasm_bindgen(js_name = status)]
    pub fn status(&self, request_json: &str) -> std::result::Result<String, JsValue> {
        self.ensure_alive()?;
        let req: StatusRequest = parse_optional_json(request_json)?;
        let qctx = self.query_context(req.as_of.clone());
        let res = QueryEngine::status(&self.store, &req, &qctx).map_err(WasmError::from)?;
        to_json_string(&res)
    }

    /// Executes `diagnostics` from an optional JSON `DiagnosticsRequest`, returning `DiagnosticsResult` JSON.
    ///
    /// # Errors
    ///
    /// Returns a JSON-encoded `ErrorEnvelope` on validation or query error.
    #[wasm_bindgen(js_name = diagnostics)]
    pub fn diagnostics(&self, request_json: &str) -> std::result::Result<String, JsValue> {
        self.ensure_alive()?;
        let req: DiagnosticsRequest = parse_optional_json(request_json)?;
        let qctx = self.query_context(None);
        let res = QueryEngine::diagnostics(&self.store, &req, &qctx).map_err(WasmError::from)?;
        to_json_string(&res)
    }

    /// Deterministically releases all in-memory index allocations and marks this handle disposed.
    #[wasm_bindgen(js_name = dispose)]
    pub fn dispose(&mut self) {
        self.store = MemoryStore::new();
        self.disposed = true;
    }
}

impl WasmOkfIndex {
    fn ensure_alive(&self) -> Result<()> {
        if self.disposed {
            return Err(WasmError::coded(
                ErrorCode::InvalidRequest,
                "OkfIndex has been disposed",
            ));
        }
        Ok(())
    }

    fn update_clock(&mut self, now_iso: &str) -> Result<()> {
        if !now_iso.trim().is_empty() {
            let ts = Timestamp::parse(now_iso)?;
            self.clock = FixedClock::new(ts);
        }
        Ok(())
    }

    fn run_mutations(&mut self, ops: &[MutationOp]) -> Result<okf_search_types::SyncReport> {
        let mut projector = Projector::new(&self.parser, &self.clock, self.config);
        projector
            .apply_mutations(&mut self.store, &[], ops)
            .map_err(WasmError::from)
    }

    fn query_context(&self, as_of_override: Option<Timestamp>) -> QueryContext<'_> {
        static NULL_SOURCE: NullSourceProvider = NullSourceProvider;
        QueryContext {
            clock: &self.clock,
            source: &NULL_SOURCE,
            default_freshness: FreshnessMode::Unchecked,
            as_of_override,
            work_limits: WorkLimits::default(),
        }
    }
}

fn parse_optional_json<T: Default + for<'de> Deserialize<'de>>(raw: &str) -> Result<T> {
    if raw.trim().is_empty() {
        return Ok(T::default());
    }
    serde_json::from_str(raw).map_err(WasmError::from)
}

fn to_json_string<T: serde::Serialize>(val: &T) -> std::result::Result<String, JsValue> {
    serde_json::to_string(val)
        .map_err(WasmError::from)
        .map_err(Into::into)
}

fn set_js_prop(obj: &Object, key: &str, value: &JsValue) -> std::result::Result<(), JsValue> {
    let ok = Reflect::set(obj, &JsValue::from_str(key), value)?;
    if !ok {
        return Err(WasmError::coded(
            ErrorCode::IoError,
            format!("failed setting JS property '{key}'"),
        )
        .to_js_value());
    }
    Ok(())
}
