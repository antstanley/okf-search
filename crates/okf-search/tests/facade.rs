#![cfg(test)]
//! Integration tests for `okf-search` facade (`KnowledgeIndex`, `MemoryIndex`, `ConfigFile`,
//! snapshots, sharded snapshots, and `SearchService`).

use std::fs;
use std::path::{Path, PathBuf};

use okf_search::{
    AccessMode, BundleConfig, BundleKey, BundleRegistration, ConfigFile, KnowledgeIndex, LookupBy,
    LookupRequest, MemoryIndex, OpenOptions, ReadRequest, ReadTarget, RelativePath, SearchRequest,
    ShardedSnapshotOptions, SnapshotCompression, SnapshotOptions, StatusRequest, Timestamp,
};
use tempfile::tempdir;

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("mkdir dst");
    for entry in fs::read_dir(src).expect("read_dir src") {
        let entry = entry.expect("entry");
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target);
        } else {
            fs::copy(&path, &target).expect("copy file");
        }
    }
}

fn acme_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("fixtures/tree-sitter-okf/bundles/acme_retail")
}

#[test]
fn knowledge_index_snapshot_and_sharded_roundtrip_matches_memory_index() {
    let bundle_dir = tempdir().expect("bundle");
    copy_dir_recursive(&acme_fixture_dir(), bundle_dir.path());

    let store_dir = tempdir().expect("store");
    let bk = BundleKey::parse("acme").expect("bk");
    let opts = OpenOptions {
        bundles: vec![BundleConfig::from_root(bk.clone(), bundle_dir.path())],
        store_dir: Some(store_dir.path().to_path_buf()),
        ..OpenOptions::default()
    };

    let mut idx = KnowledgeIndex::open(opts).expect("open");
    let report = idx.reindex().expect("reindex");
    assert!(report.counts.concepts >= 5);

    let as_of = Timestamp::parse("2026-09-22T00:00:00Z").expect("ts");
    let native_res = idx
        .search()
        .with_as_of(as_of.clone())
        .search(&SearchRequest::new("gross margin"))
        .expect("native search");
    assert_ne!(native_res.items.len(), 0);

    // Export OSNP single-file snapshot (deflate) -> import into MemoryIndex & new KnowledgeIndex
    let osnp = idx
        .export_snapshot(SnapshotOptions {
            include_source_text: true,
            compression: SnapshotCompression::Deflate,
        })
        .expect("export osnp");
    let mem = MemoryIndex::from_snapshot(&osnp).expect("mem from osnp");
    let mem_res = mem
        .search()
        .with_as_of(as_of.clone())
        .search(&SearchRequest::new("gross margin"))
        .expect("mem search");
    assert_eq!(native_res.items.len(), mem_res.items.len());
    assert_eq!(native_res.items[0].entity_id, mem_res.items[0].entity_id);

    // Export OSNM/OSNS sharded bundle -> hydrate into MemoryIndex and second KnowledgeIndex
    let sharded = idx
        .export_sharded_snapshot(ShardedSnapshotOptions::default())
        .expect("export sharded");
    let shard_frames: Vec<Vec<u8>> = sharded.shards.iter().map(|s| s.bytes.clone()).collect();
    let hydrated_store_dir = tempdir().expect("hydrated store");
    let hydrated = KnowledgeIndex::from_sharded_snapshot(
        hydrated_store_dir.path(),
        &sharded.manifest_bytes,
        &shard_frames,
        OpenOptions::default(),
    )
    .expect("from_sharded_snapshot");
    let hyd_res = hydrated
        .search()
        .with_as_of(as_of)
        .search(&SearchRequest::new("gross margin"))
        .expect("hydrated search");
    assert_eq!(hyd_res.items[0].entity_id, native_res.items[0].entity_id);

    // Read verified source slice from hydrated native index
    let read_res = hydrated
        .search()
        .read(&ReadRequest {
            target: ReadTarget::Coordinates {
                bundle_key: bk,
                relative_path: RelativePath::parse("metrics/gross-margin.md").expect("rp"),
                lines: None,
            },
            context_lines: None,
            max_bytes: None,
            as_of: None,
        })
        .expect("read");
    assert_ne!(read_res.excerpts.len(), 0);
}

#[test]
fn config_toml_roundtrip_and_reader_refresh() {
    let dir = tempdir().expect("dir");
    let bk = BundleKey::parse("docs").expect("bk");
    let cfg = ConfigFile {
        store_dir: Some(dir.path().join("idx")),
        bundles: vec![BundleConfig::virtual_bundle(bk.clone())],
        ..ConfigFile::default()
    };
    let cfg_path = dir.path().join(".okf-search/config.toml");
    cfg.save_to_path(&cfg_path).expect("save config");
    let loaded = ConfigFile::load_from_path(&cfg_path).expect("load config");
    assert_eq!(loaded.bundles.len(), 1);
    assert_eq!(loaded.bundles[0].bundle_key, bk);

    let mut writer = KnowledgeIndex::open(loaded.clone().into_open_options()).expect("writer");
    let mut ro_opts = loaded.into_open_options();
    ro_opts.access = AccessMode::ReadOnly;
    let mut reader = KnowledgeIndex::open(ro_opts).expect("reader");
    assert!(!reader.refresh().expect("refresh empty"));

    writer
        .upsert_document(
            &bk,
            &RelativePath::parse("m.md").expect("rp"),
            "---\ntype: Metric\ntitle: Live Metric\n---\nHello world.\n",
        )
        .expect("upsert");

    assert!(reader.refresh().expect("refresh observes commit"));
    let lookup = reader
        .search()
        .lookup(&LookupRequest {
            by: LookupBy::Title,
            value: "Live Metric".to_owned(),
            filters: None,
            limit: None,
            as_of: None,
        })
        .expect("lookup");
    assert_eq!(lookup.items.len(), 1);

    let status = reader
        .search()
        .status(&StatusRequest {
            freshness: None,
            as_of: None,
        })
        .expect("status");
    assert_eq!(status.generation.expect("generation").counts.concepts, 1);

    let mut mem = MemoryIndex::new();
    mem.register_bundle(BundleRegistration::with_defaults(bk))
        .expect("reg");
}

#[test]
fn incomplete_sharded_import_returns_corrupt_snapshot_and_apply_batch_syncs_bundles() {
    let mut mem = MemoryIndex::new();
    let bk = BundleKey::parse("kb").expect("bk");
    mem.register_bundle(BundleRegistration::with_defaults(bk.clone()))
        .expect("reg");
    mem.upsert_document(
        &bk,
        &RelativePath::parse("a.md").expect("rp"),
        "---\ntype: Metric\ntitle: A\n---\nBody.\n",
    )
    .expect("upsert");
    let bundle = mem
        .export_sharded_snapshot(ShardedSnapshotOptions::default())
        .expect("export");

    // Passing zero shard frames must return CorruptSnapshot instead of panicking.
    let dir = tempdir().expect("dir");
    let err = KnowledgeIndex::from_sharded_snapshot(
        dir.path().join("incomplete"),
        &bundle.manifest_bytes,
        &[],
        OpenOptions::default(),
    )
    .err()
    .expect("incomplete sharded import must fail");
    assert_eq!(err.code(), okf_search::ErrorCode::CorruptSnapshot);

    // `apply_batch` registering a new virtual bundle must sync `KnowledgeIndex::bundles`.
    let mut idx = KnowledgeIndex::open(OpenOptions {
        store_dir: Some(dir.path().join("batch-store")),
        ..OpenOptions::default()
    })
    .expect("open");
    let bk2 = BundleKey::parse("virt").expect("bk2");
    idx.apply_batch(vec![
        okf_search::MutationOp::RegisterBundle {
            bundle: BundleRegistration::with_defaults(bk2.clone()),
        },
        okf_search::MutationOp::UpsertDocument {
            bundle_key: bk2.clone(),
            relative_path: RelativePath::parse("v.md").expect("rp"),
            content: "---\ntype: Metric\ntitle: Virtual\n---\nHello.\n".to_owned(),
        },
    ])
    .expect("apply_batch");
    // Subsequent upsert on `bk2` succeeds without complaining about missing bundle registration.
    idx.upsert_document(
        &bk2,
        &RelativePath::parse("v2.md").expect("rp"),
        "---\ntype: Metric\ntitle: Virtual 2\n---\nHello 2.\n",
    )
    .expect("second upsert");
}
