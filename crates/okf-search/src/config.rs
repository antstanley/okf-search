//! Configuration types (`AccessMode`, `BundleConfig`, `OpenOptions`) and `.okf-search/config.toml`
//! serialization for `okf-search`.

use std::collections::BTreeSet;
use std::path::PathBuf;

use okf_search_core::{CoreError, ProjectorConfig};
use okf_search_types::{AdmissionPolicy, BundleKey, BundleRegistration, FreshnessMode};
use serde::{Deserialize, Serialize};

use crate::Result;

/// Store access mode controlling whether disk files may be created or mutated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessMode {
    /// Permit creating store directories, indexing, syncing, mutating, and reclaiming.
    #[default]
    ReadWrite,
    /// Refuse all writes, directory creation, compaction, and reclamation.
    ReadOnly,
}

/// Registration configuration for one disjoint OKF bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleConfig {
    /// Caller-assigned stable bundle namespace key.
    pub bundle_key: BundleKey,
    /// Optional local filesystem root directory (absent for virtual / snapshot-only bundles).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<PathBuf>,
    /// Optional redacted or caller-supplied display label for portable output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_display: Option<String>,
    /// Admission policy applied when walking or admitting files.
    #[serde(default)]
    pub policy: AdmissionPolicy,
}

impl BundleConfig {
    /// Creates a filesystem-backed `BundleConfig` with default admission policy.
    #[must_use]
    pub fn from_root(bundle_key: BundleKey, root: impl Into<PathBuf>) -> Self {
        let root_path = root.into();
        assert_ne!(bundle_key.as_str(), "");
        assert_ne!(root_path.as_os_str().len(), 0);
        Self {
            bundle_key,
            root: Some(root_path),
            root_display: None,
            policy: AdmissionPolicy::default(),
        }
    }

    /// Creates a virtual (non-filesystem) `BundleConfig` with default admission policy.
    #[must_use]
    pub fn virtual_bundle(bundle_key: BundleKey) -> Self {
        assert_ne!(bundle_key.as_str(), "");
        let policy = AdmissionPolicy::default();
        assert!(policy.max_document_bytes >= 1);
        Self {
            bundle_key,
            root: None,
            root_display: None,
            policy,
        }
    }

    /// Converts this config into a wire `BundleRegistration`, redacting host roots by default.
    #[must_use]
    pub fn to_registration(&self, show_host_paths: bool) -> BundleRegistration {
        let root_display = if let Some(explicit) = &self.root_display {
            Some(explicit.clone())
        } else if show_host_paths {
            self.root.as_ref().map(|p| p.display().to_string())
        } else {
            None
        };
        BundleRegistration {
            bundle_key: self.bundle_key.clone(),
            root_display,
            okf_version: None,
            policy: self.policy.clone(),
        }
    }
}

/// Options used to open or configure a `KnowledgeIndex` or `MemoryIndex`.
#[allow(clippy::struct_excessive_bools)] // Mirrors the independent policy switches specified in 05-rust-library-and-cli.md.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOptions {
    /// Registered bundle roots and policies.
    pub bundles: Vec<BundleConfig>,
    /// Native generation store directory (defaults to `<first_root>/.okf-search/index` or `.okf-search/index`).
    pub store_dir: Option<PathBuf>,
    /// Store access mode (`ReadWrite` or `ReadOnly`).
    pub access: AccessMode,
    /// Default freshness verification mode for queries.
    pub freshness: FreshnessMode,
    /// Retain UTF-8 source text inside native `sources/` packs for offline reads/excerpts.
    pub retain_source_text: bool,
    /// Allow bundle-root fallback for relative path-valued frontmatter fields.
    pub compat_root_fallback: bool,
    /// Accept date-only / naive UTC timestamps in `stale_after` with a diagnostic.
    pub lenient_dates: bool,
    /// Include host filesystem paths in `root_display` (redacted by default).
    pub show_host_paths: bool,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            bundles: Vec::new(),
            store_dir: None,
            access: AccessMode::ReadWrite,
            freshness: FreshnessMode::Metadata,
            retain_source_text: true,
            compat_root_fallback: true,
            lenient_dates: false,
            show_host_paths: false,
        }
    }
}

impl OpenOptions {
    /// Builds the corresponding `ProjectorConfig` from these options.
    #[must_use]
    pub const fn projector_config(&self) -> ProjectorConfig {
        ProjectorConfig {
            retain_source_text: self.retain_source_text,
            compat_root_fallback: self.compat_root_fallback,
            lenient_dates: self.lenient_dates,
        }
    }

    /// Resolves the effective native store directory path.
    #[must_use]
    pub fn resolved_store_dir(&self) -> PathBuf {
        if let Some(explicit) = &self.store_dir {
            return explicit.clone();
        }
        if let Some(first_root) = self.bundles.iter().find_map(|b| b.root.as_ref()) {
            return first_root.join(".okf-search").join("index");
        }
        PathBuf::from(".okf-search").join("index")
    }

    /// Validates that all configured `bundle_key` values are unique.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] with `ErrorCode::InvalidConfig` on duplicate keys.
    pub fn validate(&self) -> Result<()> {
        let mut seen = BTreeSet::new();
        for b in &self.bundles {
            if !seen.insert(b.bundle_key.as_str()) {
                return Err(CoreError::invalid_config(format!(
                    "duplicate bundle_key '{}'",
                    b.bundle_key
                ))
                .into());
            }
        }
        assert_eq!(seen.len(), self.bundles.len());
        Ok(())
    }
}

/// Consumer-side `.okf-search/config.toml` document format.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    /// Optional override for native store directory path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_dir: Option<PathBuf>,
    /// Optional default freshness verification mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freshness: Option<FreshnessMode>,
    /// Optional source text retention override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retain_source_text: Option<bool>,
    /// Optional bundle-root frontmatter fallback toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compat_root_fallback: Option<bool>,
    /// Optional lenient date compatibility toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lenient_dates: Option<bool>,
    /// Registered bundles.
    #[serde(default)]
    pub bundles: Vec<BundleConfig>,
}

impl ConfigFile {
    /// Parses a `.okf-search/config.toml` string.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] with `ErrorCode::InvalidConfig` if TOML syntax or fields are invalid.
    pub fn from_toml_str(input: &str) -> Result<Self> {
        let cfg: Self = toml::from_str(input)
            .map_err(|e| CoreError::invalid_config(format!("invalid config.toml: {e}")))?;
        let mut seen = BTreeSet::new();
        for b in &cfg.bundles {
            if !seen.insert(b.bundle_key.as_str()) {
                return Err(CoreError::invalid_config(format!(
                    "duplicate bundle_key '{}' in config.toml",
                    b.bundle_key
                ))
                .into());
            }
        }
        Ok(cfg)
    }

    /// Serializes this configuration into canonical TOML text.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if TOML serialization fails.
    pub fn to_toml_string(&self) -> Result<String> {
        toml::to_string_pretty(self).map_err(|e| {
            CoreError::invalid_config(format!("failed serializing config.toml: {e}")).into()
        })
    }

    /// Converts this config file into `OpenOptions` with defaults for omitted fields.
    #[must_use]
    pub fn into_open_options(self) -> OpenOptions {
        let defaults = OpenOptions::default();
        OpenOptions {
            bundles: self.bundles,
            store_dir: self.store_dir,
            access: defaults.access,
            freshness: self.freshness.unwrap_or(defaults.freshness),
            retain_source_text: self
                .retain_source_text
                .unwrap_or(defaults.retain_source_text),
            compat_root_fallback: self
                .compat_root_fallback
                .unwrap_or(defaults.compat_root_fallback),
            lenient_dates: self.lenient_dates.unwrap_or(defaults.lenient_dates),
            show_host_paths: defaults.show_host_paths,
        }
    }

    /// Loads a `.okf-search/config.toml` file from disk.
    ///
    /// # Errors
    ///
    /// Returns `ErrorCode::IoError` or `ErrorCode::InvalidConfig`.
    #[cfg(feature = "native-store")]
    pub fn load_from_path(path: &std::path::Path) -> Result<Self> {
        let content = std::fs::read_to_string(path).map_err(|e| CoreError::IoError {
            message: format!("failed reading config '{}': {e}", path.display()),
        })?;
        Self::from_toml_str(&content)
    }

    /// Writes a `.okf-search/config.toml` file to disk, creating parent directories if needed.
    ///
    /// # Errors
    ///
    /// Returns `ErrorCode::IoError` or `ErrorCode::InvalidConfig`.
    #[cfg(feature = "native-store")]
    pub fn save_to_path(&self, path: &std::path::Path) -> Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| CoreError::IoError {
                message: format!(
                    "failed creating config directory '{}': {e}",
                    parent.display()
                ),
            })?;
        }
        let body = self.to_toml_string()?;
        std::fs::write(path, body).map_err(|e| CoreError::IoError {
            message: format!("failed writing config '{}': {e}", path.display()),
        })?;
        Ok(())
    }
}
