#![cfg(test)]
//! Conformance oracle parity, durability, reader-lease, compaction, read-only, and no-symlink
//! filesystem tests for `okf-search-store`.

use std::fs;
use std::path::{Path, PathBuf};

use okf_search_core::{
    FixedClock, IndexStore, MemoryStore, NullSourceProvider, Projector, ProjectorConfig,
    QueryContext, QueryEngine, SourceProvider, WorkBudget, WorkLimits,
};
use okf_search_parser::OkfParser;
use okf_search_store::{FsSourceProvider, NativeStore, NativeStoreOptions, SystemClock};
use okf_search_types::{
    BundleKey, BundleRegistration, ErrorCode, FreshnessMode, LookupBy, LookupRequest, MutationOp,
    RelativePath, SearchRequest, Timestamp,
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

fn assert_stores_agree(
    native: &NativeStore,
    memory: &MemoryStore,
    source: &dyn SourceProvider,
    as_of: &Timestamp,
) {
    let nat_snap = native.snapshot().expect("native snapshot");
    let mem_snap = memory.snapshot().expect("memory snapshot");

    assert_eq!(nat_snap.generation().counts, mem_snap.generation().counts);
    assert_eq!(
        nat_snap.generation().coverage,
        mem_snap.generation().coverage
    );
    assert_eq!(
        nat_snap.state().documents.keys().collect::<Vec<_>>(),
        mem_snap.state().documents.keys().collect::<Vec<_>>()
    );
    drop(nat_snap);
    drop(mem_snap);

    let clock = FixedClock::new(as_of.clone());
    let qctx = QueryContext {
        clock: &clock,
        source,
        default_freshness: FreshnessMode::Metadata,
        as_of_override: Some(as_of.clone()),
        work_limits: WorkLimits::default(),
    };

    let search_req = SearchRequest::new("gross margin");
    let nat_search = QueryEngine::search(native, &search_req, &qctx).expect("native search");
    let mem_search = QueryEngine::search(memory, &search_req, &qctx).expect("memory search");
    assert_eq!(nat_search.items.len(), mem_search.items.len());
    assert_ne!(nat_search.items.len(), 0);
    for (n, m) in nat_search.items.iter().zip(mem_search.items.iter()) {
        assert_eq!(n.entity_id, m.entity_id);
        assert_eq!(n.title, m.title);
    }

    let lookup_req = LookupRequest {
        by: LookupBy::Title,
        value: "Gross Margin".to_owned(),
        filters: None,
        limit: None,
        as_of: None,
    };
    let nat_lookup = QueryEngine::lookup(native, &lookup_req, &qctx).expect("native lookup");
    let mem_lookup = QueryEngine::lookup(memory, &lookup_req, &qctx).expect("memory lookup");
    assert_eq!(nat_lookup.items.len(), mem_lookup.items.len());
    assert_ne!(nat_lookup.items.len(), 0);
    assert_eq!(nat_lookup.items[0].entity_id, mem_lookup.items[0].entity_id);
}

#[test]
fn native_store_matches_memory_oracle_across_reindex_and_incremental_syncs() {
    let bundle_tmp = tempdir().expect("bundle tempdir");
    copy_dir_recursive(&acme_fixture_dir(), bundle_tmp.path());
    fs::write(
        bundle_tmp.path().join("attesters/sql_equality.py"),
        "def verify(a, b): return a == b\n",
    )
    .expect("write artifact");

    // Place native store inside bundle dir to also verify unconditional store-dir exclusion!
    let store_dir = bundle_tmp.path().join(".okf-search");
    let bk = BundleKey::parse("acme").expect("bk");
    let reg = BundleRegistration::with_defaults(bk.clone());
    let bundles = vec![reg];

    let provider = FsSourceProvider::new(
        [(bk.clone(), bundle_tmp.path().to_path_buf())],
        Some(store_dir.clone()),
    )
    .expect("provider");

    let mut native = NativeStore::open(&store_dir, NativeStoreOptions::default()).expect("native");
    let mut memory = MemoryStore::new();

    let parser = OkfParser::new();
    let as_of = Timestamp::parse("2026-09-22T00:00:00Z").expect("ts");
    let clock = FixedClock::new(as_of.clone());
    let mut nat_proj = Projector::new(&parser, &clock, ProjectorConfig::default());
    let mut mem_proj = Projector::new(&parser, &clock, ProjectorConfig::default());

    // 1. Clean reindex
    nat_proj
        .reindex(&mut native, &provider, &bundles, WorkLimits::default())
        .expect("native reindex");
    mem_proj
        .reindex(&mut memory, &provider, &bundles, WorkLimits::default())
        .expect("memory reindex");
    assert_stores_agree(&native, &memory, &provider, &as_of);

    // Verify artifact (`attesters/sql_equality.py`) was cataloged as Artifact.
    let snap = native.snapshot().expect("snap");
    assert!(snap.generation().counts.artifacts >= 1);
    drop(snap);

    // 2. Body-only edit -> proportional sync
    let gm_path = bundle_tmp.path().join("metrics/gross-margin.md");
    let mut gm_text = fs::read_to_string(&gm_path).expect("read gm");
    gm_text.push_str("\nAdditional quarterly reconciliation note.\n");
    fs::write(&gm_path, &gm_text).expect("write gm");

    let nat_report = nat_proj
        .sync(&mut native, &provider, &bundles, WorkLimits::default())
        .expect("native sync body edit");
    mem_proj
        .sync(&mut memory, &provider, &bundles, WorkLimits::default())
        .expect("memory sync body edit");
    assert_eq!(nat_report.parsed_documents, 1);
    assert_stores_agree(&native, &memory, &provider, &as_of);

    // 3. Create new concept linking to missing target, then create target -> heals edge
    let caller_path = bundle_tmp.path().join("metrics/caller.md");
    fs::write(
        &caller_path,
        "---\ntype: Metric\ntitle: Caller Metric\n---\nSee [future](future-target.md).\n",
    )
    .expect("write caller");
    nat_proj
        .sync(&mut native, &provider, &bundles, WorkLimits::default())
        .expect("sync caller");
    mem_proj
        .sync(&mut memory, &provider, &bundles, WorkLimits::default())
        .expect("mem sync caller");
    assert_stores_agree(&native, &memory, &provider, &as_of);

    let target_path = bundle_tmp.path().join("metrics/future-target.md");
    fs::write(
        &target_path,
        "---\ntype: Metric\ntitle: Future Target\n---\nNow present.\n",
    )
    .expect("write target");
    nat_proj
        .sync(&mut native, &provider, &bundles, WorkLimits::default())
        .expect("sync target created");
    mem_proj
        .sync(&mut memory, &provider, &bundles, WorkLimits::default())
        .expect("mem sync target created");
    assert_stores_agree(&native, &memory, &provider, &as_of);

    // 4. Retitle target -> direct incoming edge display name updates
    fs::write(
        &target_path,
        "---\ntype: Metric\ntitle: Renamed Target\n---\nNow present.\n",
    )
    .expect("retitle target");
    nat_proj
        .sync(&mut native, &provider, &bundles, WorkLimits::default())
        .expect("sync retitle");
    mem_proj
        .sync(&mut memory, &provider, &bundles, WorkLimits::default())
        .expect("mem sync retitle");
    assert_stores_agree(&native, &memory, &provider, &as_of);

    // Verify reopened NativeStore matches clean reindex!
    let reopened = NativeStore::open(&store_dir, NativeStoreOptions::default()).expect("reopen");
    assert_stores_agree(&reopened, &memory, &provider, &as_of);
}

#[test]
fn reader_lease_protects_pinned_generation_from_reclamation() {
    let dir = tempdir().expect("store dir");
    let mut store = NativeStore::open(dir.path(), NativeStoreOptions::default()).expect("open");
    let parser = OkfParser::new();
    let clock = FixedClock::new(Timestamp::parse("2026-07-01T00:00:00Z").expect("ts"));
    let mut proj = Projector::new(&parser, &clock, ProjectorConfig::default());

    let bk = BundleKey::parse("b").expect("bk");
    let reg = BundleRegistration::with_defaults(bk.clone());

    // Gen 1
    proj.apply_mutations(
        &mut store,
        &[],
        &[
            MutationOp::RegisterBundle { bundle: reg },
            MutationOp::UpsertDocument {
                bundle_key: bk.clone(),
                relative_path: RelativePath::parse("a.md").expect("rp"),
                content: "---\ntype: Metric\ntitle: Version One\n---\nBody one.\n".to_owned(),
            },
        ],
    )
    .expect("gen 1");

    let gen1_id = store.generation().expect("g1").expect("some g1");
    let gen1_dir = dir.path().join("generations").join(gen1_id.as_str());
    assert!(gen1_dir.is_dir());

    // Pin Gen 1 with an active reader snapshot from a second handle (distinct OS file descriptor).
    let reader = NativeStore::open(
        dir.path(),
        NativeStoreOptions {
            read_only: true,
            retain_source_text: true,
        },
    )
    .expect("ro reader");
    let pinned_snap = reader.snapshot().expect("pinned snap");
    assert_eq!(pinned_snap.generation().generation_id, gen1_id);

    // Publish Gen 2, Gen 3, Gen 4 so Gen 1 is older than both current and previous.
    for v in 2..=4u32 {
        proj.apply_mutations(
            &mut store,
            &[],
            &[MutationOp::UpsertDocument {
                bundle_key: bk.clone(),
                relative_path: RelativePath::parse("a.md").expect("rp"),
                content: format!("---\ntype: Metric\ntitle: Version {v}\n---\nBody {v}.\n"),
            }],
        )
        .expect("next gen");
    }

    // Gen 1 MUST still exist on disk while `pinned_snap` holds its shared lease!
    assert!(
        gen1_dir.is_dir(),
        "leased generation must not be reclaimed while reader snapshot is alive"
    );
    assert_eq!(
        pinned_snap
            .state()
            .documents
            .values()
            .next()
            .and_then(|d| d.concept.as_ref())
            .map(|c| c.title.as_str()),
        Some("Version One")
    );

    // Release reader lease and publish Gen 5 -> Gen 1 is now reclaimed!
    drop(pinned_snap);
    proj.apply_mutations(
        &mut store,
        &[],
        &[MutationOp::UpsertDocument {
            bundle_key: bk,
            relative_path: RelativePath::parse("a.md").expect("rp"),
            content: "---\ntype: Metric\ntitle: Version 5\n---\nBody 5.\n".to_owned(),
        }],
    )
    .expect("gen 5");

    assert!(
        !gen1_dir.exists(),
        "unleased retired generation should be reclaimed on next publish"
    );
}

#[test]
fn table_compaction_triggers_after_max_delta_segments_and_preserves_all_docs() {
    let dir = tempdir().expect("store dir");
    let mut store = NativeStore::open(dir.path(), NativeStoreOptions::default()).expect("open");
    let parser = OkfParser::new();
    let clock = FixedClock::new(Timestamp::parse("2026-07-01T00:00:00Z").expect("ts"));
    let mut proj = Projector::new(&parser, &clock, ProjectorConfig::default());

    let bk = BundleKey::parse("comp").expect("bk");
    let reg = BundleRegistration::with_defaults(bk.clone());
    proj.apply_mutations(
        &mut store,
        &[],
        &[MutationOp::RegisterBundle { bundle: reg }],
    )
    .expect("reg");

    // 18 incremental commits exceed TABLE_DELTA_SEGMENTS_MAX (16) and trigger compaction.
    for i in 0..18u32 {
        proj.apply_mutations(
            &mut store,
            &[],
            &[MutationOp::UpsertDocument {
                bundle_key: bk.clone(),
                relative_path: RelativePath::parse(format!("doc-{i}.md")).expect("rp"),
                content: format!("---\ntype: Metric\ntitle: Doc {i}\n---\nContent {i}.\n"),
            }],
        )
        .expect("commit");
    }

    let reopened = NativeStore::open(dir.path(), NativeStoreOptions::default()).expect("reopen");
    let snap = reopened.snapshot().expect("snap");
    assert_eq!(snap.generation().counts.documents, 18);
    assert_eq!(snap.generation().counts.concepts, 18);
}

#[test]
fn corruption_and_incompatible_version_are_rejected_before_decompression() {
    let dir = tempdir().expect("store dir");
    let mut store = NativeStore::open(dir.path(), NativeStoreOptions::default()).expect("open");
    let parser = OkfParser::new();
    let clock = FixedClock::new(Timestamp::parse("2026-07-01T00:00:00Z").expect("ts"));
    let mut proj = Projector::new(&parser, &clock, ProjectorConfig::default());
    let bk = BundleKey::parse("c").expect("bk");
    proj.apply_mutations(
        &mut store,
        &[],
        &[
            MutationOp::RegisterBundle {
                bundle: BundleRegistration::with_defaults(bk.clone()),
            },
            MutationOp::UpsertDocument {
                bundle_key: bk,
                relative_path: RelativePath::parse("x.md").expect("rp"),
                content: "---\ntype: Metric\ntitle: X\n---\nBody.\n".to_owned(),
            },
        ],
    )
    .expect("commit");

    // 1. Corrupt a shard pack byte -> snapshot() fails with CorruptStore
    let shards_dir = dir.path().join("objects/shards");
    let shard_file = fs::read_dir(&shards_dir)
        .expect("read shards")
        .next()
        .expect("one shard")
        .expect("entry")
        .path();
    let original_shard = fs::read(&shard_file).expect("read shard");
    let mut tampered = original_shard.clone();
    tampered[0] ^= 0xFF;
    fs::write(&shard_file, &tampered).expect("write tampered");
    let Err(err) = store.snapshot() else {
        panic!("corrupted shard pack must fail verification");
    };
    assert_eq!(err.code(), ErrorCode::CorruptStore);
    fs::write(&shard_file, &original_shard).expect("restore shard");

    // 2. Bump store_format in CURRENT -> open fails with IncompatibleIndex
    let current_path = dir.path().join("CURRENT");
    let original_cur = fs::read_to_string(&current_path).expect("read CURRENT");
    let bumped = original_cur.replace("\"store_format\": 1", "\"store_format\": 999");
    fs::write(&current_path, &bumped).expect("write bumped CURRENT");
    let err = NativeStore::open(dir.path(), NativeStoreOptions::default())
        .expect_err("incompatible format must be rejected");
    assert_eq!(err.code(), ErrorCode::IncompatibleIndex);

    // 3. Truncate CURRENT -> open fails with CorruptStore
    fs::write(&current_path, "{truncated").expect("truncate CURRENT");
    let err = NativeStore::open(dir.path(), NativeStoreOptions::default())
        .expect_err("truncated CURRENT must fail with CorruptStore");
    assert_eq!(err.code(), ErrorCode::CorruptStore);
}

#[test]
fn read_only_store_creates_zero_files_and_rejects_writes() {
    let dir = tempdir().expect("parent");
    let missing_store = dir.path().join("never-created");
    let mut ro = NativeStore::open(
        &missing_store,
        NativeStoreOptions {
            read_only: true,
            retain_source_text: true,
        },
    )
    .expect("open empty ro");
    assert!(
        !missing_store.exists(),
        "read_only open must create zero dirs"
    );
    assert!(ro.generation().expect("gen").is_none());

    let parser = OkfParser::new();
    let clock = SystemClock::new();
    let mut proj = Projector::new(&parser, &clock, ProjectorConfig::default());
    let err = proj
        .apply_mutations(
            &mut ro,
            &[],
            &[MutationOp::RegisterBundle {
                bundle: BundleRegistration::with_defaults(BundleKey::parse("b").expect("bk")),
            }],
        )
        .expect_err("read-only store must reject publish");
    assert_eq!(err.code(), ErrorCode::ReadOnly);
    assert!(!missing_store.exists());
    let _ = NullSourceProvider;
}

#[test]
fn fs_source_provider_rejects_overlaps_and_skips_symlinks() {
    let outer = tempdir().expect("outer");
    let inner = outer.path().join("nested");
    fs::create_dir_all(&inner).expect("mkdir inner");

    // Overlapping roots rejected
    let overlap_err = FsSourceProvider::new(
        [
            (
                BundleKey::parse("outer").expect("bk"),
                outer.path().to_path_buf(),
            ),
            (BundleKey::parse("inner").expect("bk"), inner.clone()),
        ],
        None,
    )
    .expect_err("overlapping roots must fail");
    assert_eq!(overlap_err.code(), ErrorCode::InvalidConfig);

    // Regular file + symlink inside bundle
    fs::write(
        inner.join("real.md"),
        "---\ntype: Metric\ntitle: Real\n---\nHello.\n",
    )
    .expect("write real");
    let secret = outer.path().join("outside-secret.md");
    fs::write(&secret, "SECRET DATA").expect("write secret");

    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, inner.join("escape.md")).expect("create symlink");

    let bk = BundleKey::parse("safe").expect("bk");
    let provider = FsSourceProvider::new([(bk.clone(), inner)], None).expect("provider");
    let mut budget = WorkBudget::new(WorkLimits::default());
    let enumerated = provider
        .enumerate_bundle(
            &bk,
            &okf_search_types::AdmissionPolicy::default(),
            &mut budget,
        )
        .expect("enumerate");

    assert_eq!(enumerated.files.len(), 1);
    assert_eq!(enumerated.files[0].relative_path.as_str(), "real.md");

    #[cfg(unix)]
    {
        assert_eq!(enumerated.coverage.skipped_symlink_entries, 1);
        assert!(!enumerated.coverage.complete);
        let escape_rp = RelativePath::parse("escape.md").expect("rp");
        assert!(provider.stat_file(&bk, &escape_rp).expect("stat").is_none());
        let read = provider
            .read_bytes_bounded(&bk, &escape_rp, 4096, &mut budget)
            .expect("read");
        assert_eq!(read, okf_search_core::SourceRead::NotFound);
    }
}
