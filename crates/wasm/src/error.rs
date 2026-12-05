//! Typed WASM boundary error converting `CoreError` and JSON/type failures into canonical
//! `ErrorEnvelope` JSON strings for JavaScript/TypeScript callers.

use okf_search_core::CoreError;
use okf_search_types::{ErrorCode, ErrorEnvelope, TypeError};
use thiserror::Error;
use wasm_bindgen::JsValue;

/// Crate-level error type for `okf-search-wasm`.
#[derive(Debug, Error)]
pub enum WasmError {
    /// Core domain, parser, snapshot, or query error.
    #[error(transparent)]
    Core(#[from] CoreError),
    /// Identifier, path, or timestamp validation error.
    #[error(transparent)]
    Type(#[from] TypeError),
    /// Invalid JSON request payload crossed the JS/WASM boundary.
    #[error("invalid JSON request: {0}")]
    Json(#[from] serde_json::Error),
    /// Handle was already disposed or violated an explicit API precondition.
    #[error("{message}")]
    Custom {
        /// Canonical error code.
        code: ErrorCode,
        /// Concise diagnostic message.
        message: String,
    },
}

impl WasmError {
    /// Creates a custom error with a canonical `ErrorCode`.
    #[must_use]
    pub fn coded(code: ErrorCode, message: impl Into<String>) -> Self {
        let msg = message.into();
        assert_ne!(msg.trim(), "");
        Self::Custom { code, message: msg }
    }

    /// Returns the canonical wire `ErrorCode`.
    #[must_use]
    pub const fn code(&self) -> ErrorCode {
        match self {
            Self::Core(err) => err.code(),
            Self::Type(_) | Self::Json(_) => ErrorCode::InvalidRequest,
            Self::Custom { code, .. } => *code,
        }
    }

    /// Serializes this error into a canonical `ErrorEnvelope` JSON `JsValue`.
    #[must_use]
    pub fn to_js_value(&self) -> JsValue {
        let env = ErrorEnvelope::new(self.code(), self.to_string());
        let json = serde_json::to_string(&env).unwrap_or_else(|_| {
            r#"{"code":"io_error","message":"failed serializing error envelope"}"#.to_owned()
        });
        JsValue::from_str(&json)
    }
}

impl From<WasmError> for JsValue {
    fn from(value: WasmError) -> Self {
        value.to_js_value()
    }
}
