//! CLI integration tests for `hatos-imager-cli`.

use std::fs;

use clap::Parser;
use hatos_imager_cli::{Cli, run};
use tempfile::TempDir;

#[test]
fn cli_end_to_end_targets_catalog_plan_write_and_verify() {
    let tmp = TempDir::new().expect("tempdir");
    let source = tmp.path().join("hatos.img");
    fs::write(&source, b"hatos-cli-test-payload").expect("write sample image");
    let dest = tmp.path().join("out.img");

    // `targets --all --json`
    let mut buf = Vec::new();
    let cli = Cli::parse_from(["hatos-imager", "targets", "--all", "--json"]);
    run(cli, &mut buf).expect("run targets --all --json");
    let text = String::from_utf8(buf).expect("utf8");
    assert!(text.contains("rpi3b-sd"));
    assert!(text.contains("rpi4-sd"));

    // `targets` (human-readable)
    let mut buf = Vec::new();
    let cli = Cli::parse_from(["hatos-imager", "targets"]);
    run(cli, &mut buf).expect("run targets");
    let text = String::from_utf8(buf).expect("utf8");
    assert!(text.contains("rpi3b-sd"));
    assert!(!text.contains("rpi4-sd"));

    // `catalog --target rpi3b-sd`
    let mut buf = Vec::new();
    let cli = Cli::parse_from(["hatos-imager", "catalog", "--target", "rpi3b-sd"]);
    run(cli, &mut buf).expect("run catalog");
    assert!(
        String::from_utf8(buf)
            .expect("utf8")
            .contains("hatos-rpi3b-local")
    );

    // `devices --target local-image`
    let mut buf = Vec::new();
    let cli = Cli::parse_from(["hatos-imager", "devices", "--target", "local-image"]);
    run(cli, &mut buf).expect("run devices local-image");
    assert!(String::from_utf8(buf).expect("utf8").contains("--device"));

    // `plan --target local-image`
    let mut buf = Vec::new();
    let cli = Cli::parse_from([
        "hatos-imager",
        "plan",
        "--target",
        "local-image",
        "--image",
        source.to_str().unwrap(),
        "--device",
        dest.to_str().unwrap(),
        "--json",
    ]);
    run(cli, &mut buf).expect("run plan");
    assert!(
        String::from_utf8(buf)
            .expect("utf8")
            .contains("local-image")
    );

    // `write` without `--yes` must be refused.
    let mut buf = Vec::new();
    let cli = Cli::parse_from([
        "hatos-imager",
        "write",
        "--target",
        "local-image",
        "--image",
        source.to_str().unwrap(),
        "--device",
        dest.to_str().unwrap(),
    ]);
    assert!(run(cli, &mut buf).is_err());

    // `write --yes --json` succeeds and verifies.
    let mut buf = Vec::new();
    let cli = Cli::parse_from([
        "hatos-imager",
        "write",
        "--target",
        "local-image",
        "--image",
        source.to_str().unwrap(),
        "--device",
        dest.to_str().unwrap(),
        "--yes",
        "--json",
    ]);
    run(cli, &mut buf).expect("run write --yes");
    assert!(
        String::from_utf8(buf)
            .expect("utf8")
            .contains("\"verified\": true")
    );

    // `verify` succeeds.
    let mut buf = Vec::new();
    let cli = Cli::parse_from([
        "hatos-imager",
        "verify",
        "--image",
        source.to_str().unwrap(),
        "--device",
        dest.to_str().unwrap(),
    ]);
    run(cli, &mut buf).expect("run verify");
    assert!(String::from_utf8(buf).expect("utf8").contains("Verified"));
}

#[test]
fn cli_supports_ndjson_and_internal_write_helper() {
    use std::io::Cursor;

    use hatos_imager_cli::run_with_io;
    use hatos_imager_core::{
        helper::{HelperEvent, HelperRequest, decode_event_line},
        plan::Customization,
    };

    let tmp = TempDir::new().expect("tempdir");
    let source = tmp.path().join("src.img");
    fs::write(&source, b"ndjson-helper-payload").expect("write source");
    let dest_ndjson = tmp.path().join("ndjson.img");
    let dest_helper = tmp.path().join("helper.img");

    // `write --yes --ndjson`
    let mut buf = Vec::new();
    let cli = Cli::parse_from([
        "hatos-imager",
        "write",
        "--target",
        "local-image",
        "--image",
        source.to_str().unwrap(),
        "--device",
        dest_ndjson.to_str().unwrap(),
        "--yes",
        "--ndjson",
    ]);
    run(cli, &mut buf).expect("run write --ndjson");
    let text = String::from_utf8(buf).expect("utf8");
    let events: Vec<HelperEvent> = text
        .lines()
        .map(|line| decode_event_line(line).expect("decode ndjson"))
        .collect();
    assert!(matches!(events.last(), Some(HelperEvent::Completed(_))));

    // `internal-write-helper` reading JSON request from stdin
    let req = HelperRequest {
        target_id: "local-image".into(),
        image_path: source,
        compression: None,
        device_path: dest_helper,
        expected_sha256: None,
        approval_token: None,
        verify: true,
        customization: Customization::default(),
    };
    let req_json = serde_json::to_string(&req).expect("serialize request");
    let mut stdin = Cursor::new(req_json.into_bytes());
    let mut out = Vec::new();
    let cli = Cli::parse_from(["hatos-imager", "internal-write-helper"]);
    run_with_io(cli, &mut stdin, &mut out).expect("run internal-write-helper");
    let out_text = String::from_utf8(out).expect("utf8");
    let helper_events: Vec<HelperEvent> = out_text
        .lines()
        .map(|line| decode_event_line(line).expect("decode helper event"))
        .collect();
    assert!(matches!(
        helper_events.last(),
        Some(HelperEvent::Completed(_))
    ));
}

#[test]
fn cli_covers_text_outputs_repo_catalog_and_inspect_card_error() {
    let tmp = TempDir::new().expect("tempdir");
    let source = tmp.path().join("hatos.img");
    fs::write(&source, b"hatos-text-mode-payload").expect("write source");
    let dest = tmp.path().join("dest.img");

    // Human-readable `plan`
    let mut buf = Vec::new();
    let cli = Cli::parse_from([
        "hatos-imager",
        "plan",
        "--target",
        "local-image",
        "--image",
        source.to_str().unwrap(),
        "--device",
        dest.to_str().unwrap(),
        "--hostname",
        "pi-bench",
        "--kernel-variant",
        "uartboot",
    ]);
    run(cli, &mut buf).expect("run plan text");
    let text = String::from_utf8(buf).expect("utf8");
    assert!(text.contains("Target:      local-image"));
    assert!(text.contains("SHA-256:"));

    // Human-readable `write --yes`
    let mut buf = Vec::new();
    let cli = Cli::parse_from([
        "hatos-imager",
        "write",
        "--target",
        "local-image",
        "--image",
        source.to_str().unwrap(),
        "--device",
        dest.to_str().unwrap(),
        "--yes",
    ]);
    run(cli, &mut buf).expect("run write text");
    let text = String::from_utf8(buf).expect("utf8");
    assert!(text.contains("Verified SHA-256:"));

    // `verify --json`
    let mut buf = Vec::new();
    let cli = Cli::parse_from([
        "hatos-imager",
        "verify",
        "--image",
        source.to_str().unwrap(),
        "--device",
        dest.to_str().unwrap(),
        "--json",
    ]);
    run(cli, &mut buf).expect("run verify --json");
    assert!(
        String::from_utf8(buf)
            .expect("utf8")
            .contains("\"matched\": true")
    );

    // `catalog --repo <file> --json` and empty target filter
}

#[test]
fn cli_covers_repo_catalog_devices_and_inspect_card() {
    let tmp = TempDir::new().expect("tempdir");
    let catalog_path = tmp.path().join("repo.toml");
    fs::write(
        &catalog_path,
        r#"
schema_version = 1
[[images]]
id = "custom-img"
name = "Custom HATOS"
description = "Test"
target_id = "rpi3b-sd"
version = "0.1.0"
[images.source]
kind = "local-file"
path = "build/hatos-sd.img"
"#,
    )
    .expect("write catalog");

    let mut buf = Vec::new();
    let cli = Cli::parse_from([
        "hatos-imager",
        "catalog",
        "--repo",
        catalog_path.to_str().unwrap(),
        "--json",
    ]);
    run(cli, &mut buf).expect("run catalog --repo --json");
    assert!(String::from_utf8(buf).expect("utf8").contains("custom-img"));

    let mut buf = Vec::new();
    let cli = Cli::parse_from([
        "hatos-imager",
        "catalog",
        "--repo",
        catalog_path.to_str().unwrap(),
        "--target",
        "local-image",
    ]);
    run(cli, &mut buf).expect("run catalog empty filter");
    assert!(
        String::from_utf8(buf)
            .expect("utf8")
            .contains("No matching images")
    );

    // `devices --target rpi3b-sd --all --json`
    let mut buf = Vec::new();
    let cli = Cli::parse_from([
        "hatos-imager",
        "devices",
        "--target",
        "rpi3b-sd",
        "--all",
        "--json",
    ]);
    run(cli, &mut buf).expect("run devices json");

    // `inspect-card` on a nonexistent path returns an error cleanly.
    let mut buf = Vec::new();
    let cli = Cli::parse_from([
        "hatos-imager",
        "inspect-card",
        "--device",
        "/dev/disk/by-id/nonexistent-hatos-card",
    ]);
    assert!(run(cli, &mut buf).is_err());
}
