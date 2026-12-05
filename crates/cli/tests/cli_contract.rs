#![cfg(test)]
//! End-to-end CLI contract tests verifying JSON `CliEnvelope` / `ErrorEnvelope` schema conformance,
//! all 13 subcommands, exit codes 0..=5, `--snapshot`, single/sharded export/import, and `--fail-if-stale`.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use jsonschema::{Registry, Resource, Validator};
use serde_json::Value;
use tempfile::tempdir;

fn cli_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_okf-search"))
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn acme_fixture_dir() -> PathBuf {
    workspace_root().join("fixtures/tree-sitter-okf/bundles/acme_retail")
}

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

fn build_validator(def_ref: &str) -> Validator {
    let root_schema_text =
        fs::read_to_string(workspace_root().join(".specs/canonical-types.schema.json"))
            .expect("read root schema");
    let okf_schema_text = fs::read_to_string(
        workspace_root().join(".specs/okf-search/specs/canonical-types.schema.json"),
    )
    .expect("read okf schema");
    let root_val: Value = serde_json::from_str(&root_schema_text).expect("parse root schema");
    let okf_val: Value = serde_json::from_str(&okf_schema_text).expect("parse okf schema");

    let registry = Registry::new()
        .add(
            "https://okf-search.dev/schemas/canonical-types.schema.json",
            Resource::from_contents(root_val),
        )
        .expect("add root schema")
        .add(
            "https://okf-search.dev/schemas/okf-search-canonical-types.schema.json",
            Resource::from_contents(okf_val),
        )
        .expect("add okf schema")
        .prepare()
        .expect("prepare registry");

    let wrapper = serde_json::json!({ "$ref": def_ref });
    jsonschema::draft202012::options()
        .with_registry(&registry)
        .should_validate_formats(true)
        .build(&wrapper)
        .expect("compile validator")
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(cli_bin())
        .args(args)
        .output()
        .expect("execute okf-search binary")
}

fn assert_valid_cli_envelope(output: &Output, validator: &Validator) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "expected exit 0, got {:?}\nstdout: {stdout}\nstderr: {stderr}",
        output.status.code()
    );
    let trimmed = stdout.trim();
    assert!(
        !trimmed.contains('\n'),
        "JSON output must be single compact line"
    );
    assert!(
        trimmed.len() <= 65_536,
        "JSON output exceeded RESPONSE_BYTES_MAX"
    );
    let val: Value = serde_json::from_str(trimmed).expect("valid JSON stdout");
    if let Err(err) = validator.validate(&val) {
        panic!("CliEnvelope schema validation failed: {err}\npayload: {trimmed}");
    }
    val
}

fn assert_valid_error_envelope(
    output: &Output,
    expected_exit: i32,
    validator: &Validator,
) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(expected_exit),
        "expected exit {expected_exit}, got {:?}\nstdout: {stdout}\nstderr: {stderr}",
        output.status.code()
    );
    assert_eq!(
        stdout.trim(),
        "",
        "error under --json must emit empty stdout"
    );
    let val: Value =
        serde_json::from_str(stderr.trim()).expect("valid ErrorEnvelope JSON on stderr");
    if let Err(err) = validator.validate(&val) {
        panic!("ErrorEnvelope schema validation failed: {err}\nstderr: {stderr}");
    }
    val
}

#[test]
fn cli_full_lifecycle_validates_against_cli_envelope_schema() {
    let cli_val = build_validator(
        "https://okf-search.dev/schemas/okf-search-canonical-types.schema.json#/$defs/CliEnvelope",
    );
    let bundle_dir = tempdir().expect("bundle dir");
    copy_dir_recursive(&acme_fixture_dir(), bundle_dir.path());
    let store_dir = tempdir().expect("store dir");
    let cfg_path = store_dir.path().join("config.toml");
    let idx_dir = store_dir.path().join("index");

    let bundle_arg = format!("acme={}", bundle_dir.path().display());
    let store_str = idx_dir.display().to_string();
    let cfg_str = cfg_path.display().to_string();

    // 1. init (bootstraps config.toml without touching bundle files)
    let out = run_cli(&[
        "--bundle",
        &bundle_arg,
        "--store",
        &store_str,
        "--config",
        &cfg_str,
        "--json",
        "init",
    ]);
    let init_json = assert_valid_cli_envelope(&out, &cli_val);
    assert_eq!(init_json["command"], "init");
    assert!(cfg_path.is_file());

    // 2. index
    let out = run_cli(&[
        "--bundle",
        &bundle_arg,
        "--store",
        &store_str,
        "--json",
        "index",
    ]);
    let index_json = assert_valid_cli_envelope(&out, &cli_val);
    assert_eq!(index_json["command"], "index");
    assert!(
        index_json["result"]["counts"]["concepts"]
            .as_u64()
            .unwrap_or(0)
            >= 5
    );

    // 3. status
    let out = run_cli(&[
        "--bundle",
        &bundle_arg,
        "--store",
        &store_str,
        "--as-of",
        "2026-09-22T00:00:00Z",
        "--json",
        "status",
    ]);
    let status_json = assert_valid_cli_envelope(&out, &cli_val);
    assert_eq!(status_json["result"]["indexed"], true);

    // 4. lookup
    let out = run_cli(&[
        "--bundle",
        &bundle_arg,
        "--store",
        &store_str,
        "--json",
        "lookup",
        "Gross Margin",
        "--by",
        "title",
    ]);
    let lookup_json = assert_valid_cli_envelope(&out, &cli_val);
    let entity_id = lookup_json["result"]["items"][0]["entity_id"]
        .as_str()
        .expect("entity_id")
        .to_owned();

    // 5. search (compact default + explain)
    let out = run_cli(&[
        "--bundle",
        &bundle_arg,
        "--store",
        &store_str,
        "--json",
        "search",
        "gross margin",
        "--explain",
    ]);
    let search_json = assert_valid_cli_envelope(&out, &cli_val);
    assert_eq!(search_json["request"]["detail"], "compact");
    assert!(search_json["result"]["plan"].is_object());

    verify_relations_read_and_sync(
        &bundle_arg,
        &store_str,
        &entity_id,
        bundle_dir.path(),
        &cli_val,
    );
}

fn verify_relations_read_and_sync(
    bundle_arg: &str,
    store_str: &str,
    entity_id: &str,
    bundle_root: &Path,
    cli_val: &Validator,
) {
    // 6. relations
    let out = run_cli(&[
        "--bundle",
        bundle_arg,
        "--store",
        store_str,
        "--json",
        "relations",
        entity_id,
        "--direction",
        "both",
        "--depth",
        "1",
    ]);
    let rel_json = assert_valid_cli_envelope(&out, cli_val);
    assert_eq!(rel_json["result"]["seed_id"], entity_id);
    // 7. read by EntityId, positional <bundle>:<path>, and explicit --bundle/--path --lines
    let out = run_cli(&[
        "--bundle", bundle_arg, "--store", store_str, "--json", "read", entity_id,
    ]);
    assert_valid_cli_envelope(&out, cli_val);

    let out = run_cli(&[
        "--bundle",
        bundle_arg,
        "--store",
        store_str,
        "--json",
        "read",
        "acme:metrics/gross-margin.md",
        "--lines",
        "1..5",
    ]);
    assert_valid_cli_envelope(&out, cli_val);

    let out = run_cli(&[
        "--bundle",
        bundle_arg,
        "--store",
        store_str,
        "--json",
        "read",
        "--bundle",
        "acme",
        "--path",
        "metrics/gross-margin.md",
        "--lines",
        "1..3",
    ]);
    assert_valid_cli_envelope(&out, cli_val);

    // 8. diagnostics
    let out = run_cli(&[
        "--bundle",
        bundle_arg,
        "--store",
        store_str,
        "--json",
        "diagnostics",
        "--limit",
        "20",
    ]);
    assert_valid_cli_envelope(&out, cli_val);

    // 9. sync after edit
    let gm_path = bundle_root.join("metrics/gross-margin.md");
    let mut text = fs::read_to_string(&gm_path).expect("read gm");
    text.push_str("\nUpdated via CLI test.\n");
    fs::write(&gm_path, text).expect("write gm");

    let out = run_cli(&[
        "--bundle", bundle_arg, "--store", store_str, "--json", "sync",
    ]);
    let sync_json = assert_valid_cli_envelope(&out, cli_val);
    assert_eq!(sync_json["result"]["parsed_documents"], 1);
}

#[test]
fn cli_export_import_and_direct_snapshot_mutations() {
    let cli_val = build_validator(
        "https://okf-search.dev/schemas/okf-search-canonical-types.schema.json#/$defs/CliEnvelope",
    );
    let tmp = tempdir().expect("tmp");
    let bundle_dir = tmp.path().join("acme");
    copy_dir_recursive(&acme_fixture_dir(), &bundle_dir);
    let store_dir = tmp.path().join("store");
    let snap_file = tmp.path().join("acme.osnp");
    let sharded_dir = tmp.path().join("acme-sharded");
    let imported_single = tmp.path().join("imported-single");
    let imported_sharded = tmp.path().join("imported-sharded");

    let bundle_arg = format!("acme={}", bundle_dir.display());
    let store_str = store_dir.display().to_string();
    let snap_str = snap_file.display().to_string();
    let sharded_str = sharded_dir.display().to_string();

    let out = run_cli(&[
        "--bundle",
        &bundle_arg,
        "--store",
        &store_str,
        "--json",
        "index",
    ]);
    assert_valid_cli_envelope(&out, &cli_val);

    // Export single OSNP (deflate)
    let out = run_cli(&[
        "--bundle",
        &bundle_arg,
        "--store",
        &store_str,
        "--json",
        "export",
        "--output",
        &snap_str,
        "--format",
        "single",
        "--compression",
        "deflate",
    ]);
    assert_valid_cli_envelope(&out, &cli_val);
    assert!(snap_file.is_file());

    // Export sharded OSNM/OSNS (lz4)
    let out = run_cli(&[
        "--bundle",
        &bundle_arg,
        "--store",
        &store_str,
        "--json",
        "export",
        "--output",
        &sharded_str,
        "--format",
        "sharded",
        "--compression",
        "lz4",
    ]);
    assert_valid_cli_envelope(&out, &cli_val);
    assert!(sharded_dir.join("manifest.osnm").is_file());

    verify_snapshot_mutations_and_import(
        tmp.path(),
        &snap_str,
        &sharded_str,
        &imported_single,
        &imported_sharded,
        &cli_val,
    );
}

fn verify_snapshot_mutations_and_import(
    tmp_root: &Path,
    snap_str: &str,
    sharded_str: &str,
    imported_single: &Path,
    imported_sharded: &Path,
    cli_val: &Validator,
) {
    let out = run_cli(&["--snapshot", snap_str, "--json", "search", "gross margin"]);
    assert_valid_cli_envelope(&out, cli_val);

    let new_doc = tmp_root.join("new-metric.md");
    fs::write(
        &new_doc,
        "---\ntype: Metric\ntitle: Snapshot Upserted Metric\n---\nUpserted directly.\n",
    )
    .expect("write doc");
    let new_doc_str = new_doc.display().to_string();

    let out = run_cli(&[
        "--snapshot",
        snap_str,
        "--json",
        "upsert",
        "--bundle",
        "acme",
        "--path",
        "metrics/upserted.md",
        "--file",
        &new_doc_str,
    ]);
    assert_valid_cli_envelope(&out, cli_val);

    let out = run_cli(&[
        "--snapshot",
        snap_str,
        "--json",
        "lookup",
        "Snapshot Upserted Metric",
        "--by",
        "title",
    ]);
    let found = assert_valid_cli_envelope(&out, cli_val);
    assert_eq!(found["result"]["items"].as_array().map(Vec::len), Some(1));

    let out = run_cli(&[
        "--snapshot",
        snap_str,
        "--json",
        "remove",
        "--bundle",
        "acme",
        "--path",
        "metrics/upserted.md",
    ]);
    assert_valid_cli_envelope(&out, cli_val);

    let imp_single_str = imported_single.display().to_string();
    let out = run_cli(&[
        "--store",
        &imp_single_str,
        "--json",
        "import",
        "--input",
        snap_str,
    ]);
    assert_valid_cli_envelope(&out, cli_val);

    let imp_sharded_str = imported_sharded.display().to_string();
    let out = run_cli(&[
        "--store",
        &imp_sharded_str,
        "--json",
        "import",
        "--input",
        sharded_str,
    ]);
    assert_valid_cli_envelope(&out, cli_val);

    let out = run_cli(&[
        "--store",
        &imp_sharded_str,
        "--json",
        "search",
        "gross margin",
    ]);
    let res = assert_valid_cli_envelope(&out, cli_val);
    assert_ne!(res["result"]["items"].as_array().map(Vec::len), Some(0));
}

#[test]
fn cli_exit_codes_and_error_envelope_contract() {
    let err_val = build_validator(
        "https://okf-search.dev/schemas/canonical-types.schema.json#/$defs/ErrorEnvelope",
    );
    let tmp = tempdir().expect("tmp");
    let bundle_dir = tmp.path().join("acme");
    copy_dir_recursive(&acme_fixture_dir(), &bundle_dir);
    let empty_store = tmp.path().join("empty-store");
    let active_store = tmp.path().join("active-store");

    let bundle_arg = format!("acme={}", bundle_dir.display());
    let empty_str = empty_store.display().to_string();
    let active_str = active_store.display().to_string();

    // Exit 4: not_indexed
    let out = run_cli(&[
        "--bundle",
        &bundle_arg,
        "--store",
        &empty_str,
        "--read-only",
        "--json",
        "search",
        "margin",
    ]);
    let env = assert_valid_error_envelope(&out, 4, &err_val);
    assert_eq!(env["code"], "not_indexed");
    assert!(
        !empty_store.exists(),
        "--read-only must create zero store dirs"
    );

    // Exit 2: read_only violation
    let out = run_cli(&[
        "--bundle",
        &bundle_arg,
        "--store",
        &empty_str,
        "--read-only",
        "--json",
        "index",
    ]);
    let env = assert_valid_error_envelope(&out, 2, &err_val);
    assert_eq!(env["code"], "read_only");

    // Exit 2: CLI usage error under --json emits ErrorEnvelope on stderr
    let out = run_cli(&["--json", "search"]);
    let env = assert_valid_error_envelope(&out, 2, &err_val);
    assert_eq!(env["code"], "invalid_request");

    // Index cleanly, edit a file, verify Exit 3 with --fail-if-stale
    let ok = run_cli(&["--bundle", &bundle_arg, "--store", &active_str, "index"]);
    assert_eq!(ok.status.code(), Some(0));

    let gm_path = bundle_dir.join("metrics/gross-margin.md");
    let mut text = fs::read_to_string(&gm_path).expect("read");
    text.push_str("\nLive drift!\n");
    fs::write(&gm_path, text).expect("write");

    let out = run_cli(&[
        "--bundle",
        &bundle_arg,
        "--store",
        &active_str,
        "--fail-if-stale",
        "--json",
        "status",
    ]);
    assert_valid_error_envelope(&out, 3, &err_val);

    // Exit 5: incompatible_index
    let current_path = active_store.join("CURRENT");
    let cur = fs::read_to_string(&current_path).expect("read CURRENT");
    fs::write(
        &current_path,
        cur.replace("\"store_format\": 1", "\"store_format\": 999"),
    )
    .expect("bump format");
    let out = run_cli(&[
        "--bundle",
        &bundle_arg,
        "--store",
        &active_str,
        "--json",
        "status",
    ]);
    let env = assert_valid_error_envelope(&out, 5, &err_val);
    assert_eq!(env["code"], "incompatible_index");

    // Exit 1: corrupt_snapshot
    let bad_snap = tmp.path().join("bad.osnp");
    fs::write(&bad_snap, b"NOT_A_VALID_SNAPSHOT").expect("write bad snap");
    let bad_str = bad_snap.display().to_string();
    let out = run_cli(&["--snapshot", &bad_str, "--json", "status"]);
    let env = assert_valid_error_envelope(&out, 1, &err_val);
    assert_eq!(env["code"], "corrupt_snapshot");
}

#[test]
fn cli_supports_extended_search_filter_and_field_role_flags_and_json_budget() {
    let cli_val = build_validator(
        "https://okf-search.dev/schemas/okf-search-canonical-types.schema.json#/$defs/CliEnvelope",
    );
    let tmp = tempdir().expect("tmp");
    let bundle_dir = tmp.path().join("acme");
    copy_dir_recursive(&acme_fixture_dir(), &bundle_dir);
    // Add a large >70 KiB document so `--json read` exercises CliEnvelope budget reservation.
    let mut big = String::from("---\ntype: Metric\ntitle: Large Doc\n---\n");
    for i in 0..2000u32 {
        let _ = writeln!(
            big,
            "Line {i:04}: repeated financial accounting payload text for byte cap check."
        );
    }
    fs::write(bundle_dir.join("metrics/large.md"), big).expect("write large");

    let store_dir = tmp.path().join("store");
    let bundle_arg = format!("acme={}", bundle_dir.display());
    let store_str = store_dir.display().to_string();

    let out = run_cli(&[
        "--bundle",
        &bundle_arg,
        "--store",
        &store_str,
        "--json",
        "index",
    ]);
    assert_valid_cli_envelope(&out, &cli_val);

    // Search with `--ranking`, `--normalization`, `--no-navigation-credit`, `--verification-valid`
    let out = run_cli(&[
        "--bundle",
        &bundle_arg,
        "--store",
        &store_str,
        "--json",
        "search",
        "gross margin",
        "--ranking",
        "metadata",
        "--normalization",
        "bm25f",
        "--no-navigation-credit",
        "--verification-valid",
        "true",
    ]);
    let search_json = assert_valid_cli_envelope(&out, &cli_val);
    assert_ne!(
        search_json["result"]["items"].as_array().map(Vec::len),
        Some(0)
    );

    // Relations with `--field-role source_resource`
    let gm_id = search_json["result"]["items"][0]["entity_id"]
        .as_str()
        .expect("gm id");
    let out = run_cli(&[
        "--bundle",
        &bundle_arg,
        "--store",
        &store_str,
        "--json",
        "relations",
        gm_id,
        "--kind",
        "field_ref",
        "--field-role",
        "source_resource",
    ]);
    assert_valid_cli_envelope(&out, &cli_val);

    // Reading >70 KiB doc under `--json` MUST succeed and fit `CliEnvelope` within 65,536 bytes!
    let out = run_cli(&[
        "--bundle",
        &bundle_arg,
        "--store",
        &store_str,
        "--json",
        "read",
        "acme:metrics/large.md",
    ]);
    assert_valid_cli_envelope(&out, &cli_val);
}
