//! Core engine tests for `hatos-imager-core`.

use std::{
    fs,
    path::{Path, PathBuf},
};

use hatos_imager_core::{
    ImagerError,
    catalog::{Catalog, Compression, ImageSource, validate_sha256_hex},
    device::{
        DeviceCandidate, DeviceTransport, Eligibility, evaluate_device, format_bytes,
        format_display_name,
    },
    plan::{Customization, KernelVariant, PlanRequest, build_plan, resolve_implemented_target},
    targets::{MediaKind, RPI_MIN_SD_BYTES, TargetRegistry, TargetSupport},
    writer::{ProgressStage, hash_file, verify_raw_image, write_raw_image},
};
use tempfile::TempDir;

fn sample_sd_device() -> DeviceCandidate {
    DeviceCandidate {
        path: PathBuf::from("/dev/disk/by-id/usb-Generic_SD_Reader_1234-0:0"),
        display_name: "Generic SD Reader (32 GiB)".into(),
        transport: DeviceTransport::Usb,
        size_bytes: 32 * 1024 * 1024 * 1024,
        logical_block_size: 512,
        removable: true,
        is_system_disk: false,
        active_mounts: Vec::new(),
        read_only: false,
        vendor: Some("Generic".into()),
        model: Some("SD Reader".into()),
        serial: Some("1234".into()),
    }
}

fn write_sample_image(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).expect("write sample image");
    path
}

#[test]
fn builtin_registry_lists_rpi3b_sd_first_and_separates_planned_targets() {
    let registry = TargetRegistry::builtin();
    let all = registry.all();
    assert_ne!(all, []);
    assert_eq!(all[0].id, "rpi3b-sd");
    assert_eq!(all[0].media_kind, MediaKind::SdCard);
    assert!(all[0].is_implemented());

    let implemented = registry.implemented();
    assert!(implemented.iter().any(|t| t.id == "rpi3b-sd"));
    assert!(implemented.iter().any(|t| t.id == "local-image"));
    assert!(
        implemented
            .iter()
            .all(|t| t.support == TargetSupport::Implemented)
    );

    let planned = registry.get("rpi4-sd").expect("rpi4-sd planned target");
    assert!(!planned.is_implemented());
    assert!(registry.get("nonexistent").is_none());
}

#[test]
fn resolve_implemented_target_rejects_unknown_and_planned() {
    let registry = TargetRegistry::builtin();
    assert!(resolve_implemented_target(&registry, "rpi3b-sd").is_ok());

    let err = resolve_implemented_target(&registry, "rpi4-sd").unwrap_err();
    assert!(matches!(err, ImagerError::UnsupportedTarget(_)));
    assert!(err.to_string().contains("planned"));

    let err = resolve_implemented_target(&registry, "does-not-exist").unwrap_err();
    assert!(matches!(err, ImagerError::UnsupportedTarget(_)));
}

#[test]
fn catalog_parses_toml_and_json_and_filters_by_target() {
    let valid_sha = "a".repeat(64);
    let toml_text = format!(
        r#"
schema_version = 1

[[images]]
id = "hatos-rpi3b-0.1"
name = "HATOS 0.1 for Pi 3 B"
description = "Test release"
target_id = "rpi3b-sd"
version = "0.1.0"
compression = "raw"
size_bytes = 4096
sha256 = "{valid_sha}"

[images.source]
kind = "remote-url"
url = "https://example.invalid/hatos-rpi3b.img"
"#
    );

    let catalog = Catalog::from_toml(&toml_text).expect("parse TOML catalog");
    assert_eq!(catalog.images.len(), 1);
    assert_eq!(catalog.images[0].compression, Compression::Raw);
    assert_eq!(catalog.images_for_target("rpi3b-sd").len(), 1);
    assert_eq!(catalog.images_for_target("local-image").len(), 0);

    let json_text = serde_json::to_string(&catalog).expect("serialize JSON");
    let roundtrip = Catalog::from_json(&json_text).expect("parse JSON catalog");
    assert_eq!(roundtrip, catalog);

    let tmp = TempDir::new().expect("tempdir");
    let toml_path = tmp.path().join("catalog.toml");
    let json_path = tmp.path().join("catalog.json");
    let custom_path = tmp.path().join("catalog.manifest");
    fs::write(&toml_path, &toml_text).expect("write toml");
    fs::write(&json_path, &json_text).expect("write json");
    fs::write(&custom_path, &json_text).expect("write custom");

    assert_eq!(Catalog::load_file(&toml_path).unwrap(), catalog);
    assert_eq!(Catalog::load_file(&json_path).unwrap(), catalog);
    assert_eq!(Catalog::load_file(&custom_path).unwrap(), catalog);
}

#[test]
fn catalog_rejects_invalid_schema_http_urls_and_bad_sha256() {
    let bad_schema = r"schema_version = 99
images = []";
    assert!(Catalog::from_toml(bad_schema).is_err());

    let insecure_url = r#"
schema_version = 1
[[images]]
id = "bad"
name = "Insecure"
description = "HTTP not allowed"
target_id = "rpi3b-sd"
version = "0.1.0"
[images.source]
kind = "remote-url"
url = "http://example.invalid/hatos.img"
"#;
    let err = Catalog::from_toml(insecure_url).unwrap_err();
    assert!(err.to_string().contains("https://"));

    assert!(validate_sha256_hex(&"0123456789abcdef".repeat(4)).is_ok());
    assert!(validate_sha256_hex("short").is_err());
    assert!(validate_sha256_hex(&"z".repeat(64)).is_err());
}

#[test]
fn workspace_default_catalog_detects_local_sd_image() {
    let tmp = TempDir::new().expect("tempdir");
    let absent = Catalog::default_for_workspace(tmp.path());
    assert_eq!(absent.images.len(), 2);
    assert!(absent.images[0].size_bytes.is_none());

    fs::create_dir_all(tmp.path().join("build")).expect("mkdir build");
    fs::write(tmp.path().join("build/hatos-sd.img"), vec![0x5a_u8; 2048]).expect("write img");

    let present = Catalog::default_for_workspace(tmp.path());
    assert_eq!(present.images[0].size_bytes, Some(2048));
    assert!(matches!(
        &present.images[0].source,
        ImageSource::LocalFile { path } if path.ends_with("build/hatos-sd.img")
    ));
}

#[test]
fn device_safety_evaluator_accepts_good_sd_and_blocks_unsafe_disks() {
    let registry = TargetRegistry::builtin();
    let rpi = registry.get("rpi3b-sd").expect("rpi3b-sd");
    let usb_target = registry.get("usb-disk").expect("usb-disk");
    let local_target = registry.get("local-image").expect("local-image");
    let uf2_target = registry.get("xiao-rp2040-uf2").expect("xiao-rp2040-uf2");

    let good = sample_sd_device();
    assert_eq!(evaluate_device(&good, rpi), Eligibility::Ready);
    assert_eq!(evaluate_device(&good, usb_target), Eligibility::Ready);

    let mut bad = sample_sd_device();
    bad.is_system_disk = true;
    bad.read_only = true;
    bad.removable = false;
    bad.transport = DeviceTransport::Nvme;
    bad.size_bytes = RPI_MIN_SD_BYTES - 1;
    bad.logical_block_size = 4096;
    bad.active_mounts = vec![PathBuf::from("/mnt/card")];

    let Eligibility::Blocked { reasons } = evaluate_device(&bad, rpi) else {
        panic!("expected unsafe device to be blocked");
    };
    assert!(reasons.len() >= 6);
    assert!(reasons.iter().any(|r| r.contains("system filesystem")));
    assert!(reasons.iter().any(|r| r.contains("read-only")));
    assert!(reasons.iter().any(|r| r.contains("active mounts")));
    assert!(reasons.iter().any(|r| r.contains("removable")));
    assert!(
        reasons
            .iter()
            .any(|r| r.contains("smaller than target minimum"))
    );
    assert!(reasons.iter().any(|r| r.contains("logical sectors")));

    let mut huge = sample_sd_device();
    huge.size_bytes = u64::MAX;
    assert!(!evaluate_device(&huge, rpi).is_ready());

    assert!(!evaluate_device(&good, local_target).is_ready());
    let mut file_dev = sample_sd_device();
    file_dev.transport = DeviceTransport::File;
    assert!(evaluate_device(&file_dev, local_target).is_ready());

    let mut uf2_dev = sample_sd_device();
    uf2_dev.size_bytes = 16 * 1024 * 1024;
    assert!(evaluate_device(&uf2_dev, uf2_target).is_ready());
}

#[test]
fn format_helpers_produce_human_readable_labels() {
    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(2048), "2 KiB");
    assert_eq!(format_bytes(32 * 1024 * 1024 * 1024), "32 GiB");
    assert_eq!(
        format_display_name(Some("SanDisk"), Some("Extreme"), "fallback", 1024 * 1024),
        "SanDisk Extreme (1 MiB)"
    );
    assert_eq!(
        format_display_name(None, Some("Card"), "fallback", 1024),
        "Card (1 KiB)"
    );
    assert_eq!(
        format_display_name(Some("Acme"), None, "fallback", 512),
        "Acme (512 B)"
    );
    assert_eq!(
        format_display_name(None, None, "usb-reader", 512),
        "usb-reader (512 B)"
    );
}

#[test]
fn plan_write_and_verify_roundtrip_with_progress_callbacks() {
    let tmp = TempDir::new().expect("tempdir");
    let payload: Vec<u8> = (0..4096_u32).map(|i| (i % 251) as u8).collect();
    let source = write_sample_image(tmp.path(), "source.img", &payload);
    let dest = tmp.path().join("dest.img");
    let ssh_key = write_sample_image(tmp.path(), "id_ed25519.pub", b"ssh-ed25519 AAAA test\n");

    let expected_sha = hash_file(&source, |_| {}).expect("hash source");
    let registry = TargetRegistry::builtin();

    let plan = build_plan(
        &registry,
        &PlanRequest {
            target_id: "local-image",
            image_path: &source,
            compression: None,
            device_path: &dest,
            expected_sha256: Some(&expected_sha),
            device_candidate: None,
            verify: true,
            customization: Customization {
                hostname: Some("hatos-pi".into()),
                ssh_authorized_key_path: Some(ssh_key),
                wifi_ssid: Some("LabNet".into()),
                boot_target: Some("graphical.target".into()),
                kernel_variant: KernelVariant::Hatos,
            },
        },
    )
    .expect("build plan");
    assert_eq!(plan.image_size_bytes, payload.len() as u64);
    assert_eq!(plan.image_sha256, expected_sha);

    let mut stages = Vec::new();
    let report = write_raw_image(&plan.image_path, &plan.device_path, true, |update| {
        stages.push(update.stage);
    })
    .expect("write raw image");
    assert_eq!(report.bytes_written, payload.len() as u64);
    assert!(report.verified);
    assert_eq!(
        report.verified_sha256.as_deref(),
        Some(expected_sha.as_str())
    );
    assert!(stages.contains(&ProgressStage::Writing));
    assert!(stages.contains(&ProgressStage::Syncing));
    assert!(stages.contains(&ProgressStage::Verifying));
    assert_eq!(stages.last(), Some(&ProgressStage::Complete));

    let verify_report = verify_raw_image(&source, &dest, |_| {}).expect("verify raw image");
    assert!(verify_report.matched);
    assert_eq!(verify_report.bytes_verified, payload.len() as u64);

    let mut corrupted = fs::read(&dest).expect("read dest");
    corrupted[100] ^= 0xff;
    fs::write(&dest, corrupted).expect("write corrupted");
    let err = verify_raw_image(&source, &dest, |_| {}).unwrap_err();
    assert!(matches!(err, ImagerError::ChecksumMismatch { .. }));

    fs::write(&dest, &payload[..16]).expect("write truncated");
    assert!(verify_raw_image(&source, &dest, |_| {}).is_err());
}

#[test]
fn build_plan_rejects_bad_checksum_empty_image_and_same_path() {
    let tmp = TempDir::new().expect("tempdir");
    let empty = write_sample_image(tmp.path(), "empty.img", &[]);
    let source = write_sample_image(tmp.path(), "source.img", b"hatos-image-data");
    let dest = tmp.path().join("dest.img");
    let registry = TargetRegistry::builtin();

    let err = build_plan(
        &registry,
        &PlanRequest {
            target_id: "local-image",
            image_path: &empty,
            compression: None,
            device_path: &dest,
            expected_sha256: None,
            device_candidate: None,
            verify: true,
            customization: Customization::default(),
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("empty"));

    let err = build_plan(
        &registry,
        &PlanRequest {
            target_id: "local-image",
            image_path: &source,
            compression: None,
            device_path: &source,
            expected_sha256: None,
            device_candidate: None,
            verify: true,
            customization: Customization::default(),
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("must be different"));

    let wrong_sha = "0".repeat(64);
    let err = build_plan(
        &registry,
        &PlanRequest {
            target_id: "local-image",
            image_path: &source,
            compression: None,
            device_path: &dest,
            expected_sha256: Some(&wrong_sha),
            device_candidate: None,
            verify: true,
            customization: Customization::default(),
        },
    )
    .unwrap_err();
    assert!(matches!(err, ImagerError::ChecksumMismatch { .. }));
}

#[test]
fn gzip_streaming_write_and_verify_roundtrip() {
    use std::io::Write as _;

    use flate2::{Compression as FlateLevel, write::GzEncoder};
    use hatos_imager_core::writer::{verify_image, write_image};

    let tmp = TempDir::new().expect("tempdir");
    let raw_payload: Vec<u8> = (0..16_384_u32)
        .map(|i| u8::try_from((i * 31) % 256).expect("byte"))
        .collect();
    let raw_path = write_sample_image(tmp.path(), "expected.img", &raw_payload);
    let expected_sha = hash_file(&raw_path, |_| {}).expect("hash raw");

    let gz_path = tmp.path().join("hatos.img.gz");
    let gz_file = fs::File::create(&gz_path).expect("create gz");
    let mut encoder = GzEncoder::new(gz_file, FlateLevel::fast());
    encoder.write_all(&raw_payload).expect("compress");
    encoder.finish().expect("finish gz");

    assert_eq!(Compression::detect_from_path(&gz_path), Compression::Gzip);
    assert_eq!(Compression::detect_from_path(&raw_path), Compression::Raw);

    let dest = tmp.path().join("flashed.img");
    let report =
        write_image(&gz_path, &dest, Compression::Gzip, true, |_| {}).expect("write gzipped image");
    assert_eq!(report.bytes_written, raw_payload.len() as u64);
    assert_eq!(report.source_sha256, expected_sha);
    assert!(report.verified);
    assert_eq!(fs::read(&dest).expect("read flashed"), raw_payload);

    let verified =
        verify_image(&gz_path, &dest, Compression::Gzip, |_| {}).expect("verify gzipped image");
    assert!(verified.matched);
    assert_eq!(verified.bytes_verified, raw_payload.len() as u64);
}

#[test]
fn image_cache_verifies_and_reuses_cached_artifacts() {
    use std::io::Cursor;

    use hatos_imager_core::cache::{ImageCache, default_cache_dir, ensure_https};

    let tmp = TempDir::new().expect("tempdir");
    let cache = ImageCache::new(tmp.path().join("cache"));
    let payload = b"cached-hatos-image-bytes";
    let sample = write_sample_image(tmp.path(), "src.img", payload);
    let digest = hash_file(&sample, |_| {}).expect("hash");

    let mut progress_count = 0_usize;
    let stored = cache
        .store_verified_stream(
            &digest,
            "img",
            Some(payload.len() as u64),
            &mut Cursor::new(payload),
            |_| progress_count += 1,
        )
        .expect("store in cache");
    assert!(stored.is_file());
    assert!(progress_count > 0);

    // Second call with empty reader reuses the already-verified cached file.
    let reused = cache
        .store_verified_stream(&digest, "img", None, &mut Cursor::new(&[][..]), |_| {})
        .expect("reuse cache");
    assert_eq!(reused, stored);

    // Mismatched digest is rejected and not persisted.
    let bad_digest = "f".repeat(64);
    let err = cache
        .store_verified_stream(&bad_digest, "img", None, &mut Cursor::new(payload), |_| {})
        .unwrap_err();
    assert!(matches!(err, ImagerError::ChecksumMismatch { .. }));
    assert!(!cache.path_for_sha256(&bad_digest, "img").unwrap().exists());

    assert!(ensure_https("https://example.invalid/catalog.toml").is_ok());
    assert!(ensure_https("http://example.invalid/catalog.toml").is_err());
    assert!(!default_cache_dir().as_os_str().is_empty());
}

#[test]
fn helper_protocol_streams_ndjson_progress_and_completion() {
    use hatos_imager_core::helper::{
        HelperEvent, HelperRequest, decode_event_line, execute_helper_request,
    };

    let tmp = TempDir::new().expect("tempdir");
    let source = write_sample_image(tmp.path(), "helper.img", b"helper-protocol-data");
    let dest = tmp.path().join("helper-out.img");
    let expected_sha = hash_file(&source, |_| {}).expect("hash");

    let request = HelperRequest {
        target_id: "local-image".into(),
        image_path: source,
        compression: Some(Compression::Raw),
        device_path: dest,
        expected_sha256: Some(expected_sha),
        approval_token: None,
        verify: true,
        customization: Customization::default(),
    };

    let mut out = Vec::new();
    let report = execute_helper_request(&request, &mut out).expect("execute helper");
    assert!(report.verified);

    let text = String::from_utf8(out).expect("utf8");
    let events: Vec<HelperEvent> = text
        .lines()
        .map(|line| decode_event_line(line).expect("decode NDJSON event"))
        .collect();
    assert!(events.iter().any(|e| matches!(e, HelperEvent::Progress(_))));
    assert!(matches!(events.last(), Some(HelperEvent::Completed(_))));

    // Failed helper request emits an Error event line.
    let bad_request = HelperRequest {
        target_id: "rpi4-sd".into(),
        ..request
    };
    let mut err_out = Vec::new();
    assert!(execute_helper_request(&bad_request, &mut err_out).is_err());
    let err_text = String::from_utf8(err_out).expect("utf8");
    let last_event = decode_event_line(err_text.lines().last().unwrap()).expect("decode error");
    assert!(matches!(last_event, HelperEvent::Error { .. }));
}

#[test]
fn customize_injects_cmdline_and_provisioning_manifest_into_fat32_boot_volume() {
    use std::io::Read as _;

    use hatos_imager_core::customize::{
        CMDLINE_FILENAME, PROVISIONING_FILENAME, apply_customization, has_customizations,
        load_ssh_public_key, merge_cmdline,
    };

    assert!(!has_customizations(&Customization::default()));

    let merged = merge_cmdline(
        "console=serial0,115200 hatos.target=console.target rootwait",
        &Customization {
            hostname: Some("pi3-lab".into()),
            boot_target: Some("graphical.target".into()),
            ..Customization::default()
        },
    );
    assert!(merged.contains("hatos.target=graphical.target"));
    assert!(merged.contains("hatos.hostname=pi3-lab"));
    assert!(!merged.contains("hatos.target=console.target"));

    let tmp = TempDir::new().expect("tempdir");
    let pub_key = write_sample_image(
        tmp.path(),
        "id_ed25519.pub",
        b"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey user@host\n",
    );
    let priv_key = write_sample_image(
        tmp.path(),
        "id_ed25519",
        b"-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----\n",
    );
    assert!(load_ssh_public_key(&pub_key).is_ok());
    assert!(
        load_ssh_public_key(&priv_key)
            .unwrap_err()
            .to_string()
            .contains("private key")
    );

    // Build a real 40 MiB standalone FAT32 boot image using fatfs.
    let fat_img = tmp.path().join("boot.fat32.img");
    {
        use std::io::{Seek as _, SeekFrom, Write as _};
        let mut f = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&fat_img)
            .expect("create fat32");
        f.set_len(40 * 1024 * 1024).expect("size fat32");
        fatfs::format_volume(
            &mut f,
            fatfs::FormatVolumeOptions::new().fat_type(fatfs::FatType::Fat32),
        )
        .expect("format fat32");
        f.seek(SeekFrom::Start(0)).expect("seek 0");
        let fs_init = fatfs::FileSystem::new(f, fatfs::FsOptions::new()).expect("mount init");
        let mut cmd = fs_init
            .root_dir()
            .create_file(CMDLINE_FILENAME)
            .expect("create cmdline.txt");
        cmd.write_all(b"console=serial0,115200\n")
            .expect("write cmdline.txt");
        cmd.flush().expect("flush cmdline.txt");
        drop(cmd);
        fs_init.unmount().expect("unmount init");
    }

    let custom = Customization {
        hostname: Some("hatos-pi3".into()),
        ssh_authorized_key_path: Some(pub_key),
        wifi_ssid: Some("BenchNet".into()),
        boot_target: Some("graphical.target".into()),
        kernel_variant: KernelVariant::Uartboot,
    };
    assert!(has_customizations(&custom));

    let report = apply_customization(&fat_img, &custom).expect("apply customization");
    assert_eq!(report.partition_offset, 0);
    assert!(report.wrote_provisioning_file);
    assert!(report.embedded_ssh_public_key);

    // Read back from FAT32 and verify both files were updated cleanly.
    let file = fs::File::open(&fat_img).expect("open fat32");
    let fat_fs = fatfs::FileSystem::new(file, fatfs::FsOptions::new()).expect("mount fat32");
    let root = fat_fs.root_dir();

    let mut cmdline_text = String::new();
    root.open_file(CMDLINE_FILENAME)
        .expect("open cmdline.txt")
        .read_to_string(&mut cmdline_text)
        .expect("read cmdline.txt");
    assert!(cmdline_text.contains("hatos.target=graphical.target"));
    assert!(cmdline_text.contains("hatos.hostname=hatos-pi3"));

    let mut prov_text = String::new();
    root.open_file(PROVISIONING_FILENAME)
        .expect("open hatos-imager.toml")
        .read_to_string(&mut prov_text)
        .expect("read hatos-imager.toml");
    assert!(prov_text.contains("hostname = \"hatos-pi3\""));
    assert!(prov_text.contains("wifi_ssid = \"BenchNet\""));
    assert!(prov_text.contains("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey"));
}

#[test]
fn error_display_and_source_cover_all_variants() {
    use std::error::Error as _;

    let io_err = ImagerError::from(std::io::Error::other("disk offline"));
    assert!(io_err.to_string().contains("disk offline"));
    assert!(io_err.source().is_some());

    let invalid = ImagerError::InvalidInput("bad arg".into());
    assert!(invalid.to_string().contains("bad arg"));
    assert!(invalid.source().is_none());

    let unsupported = ImagerError::UnsupportedTarget("mips".into());
    assert!(unsupported.to_string().contains("mips"));

    let unsafe_dev = ImagerError::UnsafeDevice(vec!["mounted".into(), "read-only".into()]);
    assert!(unsafe_dev.to_string().contains("mounted; read-only"));

    let mismatch = ImagerError::ChecksumMismatch {
        expected: "aaa".into(),
        actual: "bbb".into(),
    };
    assert!(mismatch.to_string().contains("aaa"));
    assert!(mismatch.to_string().contains("bbb"));
}

#[test]
fn plan_and_customize_validate_edge_cases() {
    let tmp = TempDir::new().expect("tempdir");
    let registry = TargetRegistry::builtin();
    let dest = tmp.path().join("dest.img");

    // Missing image file
    assert!(
        build_plan(
            &registry,
            &PlanRequest {
                target_id: "local-image",
                image_path: &tmp.path().join("missing.img"),
                compression: None,
                device_path: &dest,
                expected_sha256: None,
                device_candidate: None,
                verify: true,
                customization: Customization::default(),
            },
        )
        .is_err()
    );

    // Directory as image file
    assert!(
        build_plan(
            &registry,
            &PlanRequest {
                target_id: "local-image",
                image_path: tmp.path(),
                compression: None,
                device_path: &dest,
                expected_sha256: None,
                device_candidate: None,
                verify: true,
                customization: Customization::default(),
            },
        )
        .is_err()
    );

    // Non-existent SSH key path
    let src = write_sample_image(tmp.path(), "ok.img", b"payload");
    assert!(
        build_plan(
            &registry,
            &PlanRequest {
                target_id: "local-image",
                image_path: &src,
                compression: None,
                device_path: &dest,
                expected_sha256: None,
                device_candidate: None,
                verify: true,
                customization: Customization {
                    ssh_authorized_key_path: Some(tmp.path().join("no-such.pub")),
                    ..Customization::default()
                },
            },
        )
        .is_err()
    );

    // Blocked device candidate and oversized image vs candidate
    let mut blocked = sample_sd_device();
    blocked.is_system_disk = true;
    assert!(matches!(
        build_plan(
            &registry,
            &PlanRequest {
                target_id: "rpi3b-sd",
                image_path: &src,
                compression: None,
                device_path: &blocked.path,
                expected_sha256: None,
                device_candidate: Some(&blocked),
                verify: true,
                customization: Customization::default(),
            },
        ),
        Err(ImagerError::UnsafeDevice(_))
    ));

    let mut tiny_file = sample_sd_device();
    tiny_file.transport = DeviceTransport::File;
    tiny_file.size_bytes = 2;
    assert!(matches!(
        build_plan(
            &registry,
            &PlanRequest {
                target_id: "local-image",
                image_path: &src,
                compression: None,
                device_path: &dest,
                expected_sha256: None,
                device_candidate: Some(&tiny_file),
                verify: true,
                customization: Customization::default(),
            },
        ),
        Err(ImagerError::UnsafeDevice(_))
    ));

    // Customize error paths: bad hostname, bad SSH key format, non-FAT32 image
}

#[test]
fn customize_and_compression_reject_invalid_inputs() {
    use hatos_imager_core::customize::{apply_customization, load_ssh_public_key};
    use hatos_imager_core::writer::{verify_image, write_image};

    let tmp = TempDir::new().expect("tempdir");
    let src = write_sample_image(tmp.path(), "ok.img", b"payload");
    let dest = tmp.path().join("dest.img");
    let bad_key = write_sample_image(tmp.path(), "bad.pub", b"not-an-ssh-key\n");
    assert!(load_ssh_public_key(&bad_key).is_err());
    let empty_key = write_sample_image(tmp.path(), "empty.pub", b"# comment only\n");
    assert!(load_ssh_public_key(&empty_key).is_err());
    assert!(load_ssh_public_key(&tmp.path().join("missing.pub")).is_err());

    let non_fat = write_sample_image(tmp.path(), "raw.bin", &[0_u8; 4096]);
    assert!(
        apply_customization(
            &non_fat,
            &Customization {
                hostname: Some("-invalid".into()),
                ..Customization::default()
            }
        )
        .is_err()
    );
    assert!(apply_customization(&non_fat, &Customization::default()).is_err());

    // Unsupported compression variants return InvalidInput cleanly.
    assert!(write_image(&src, &dest, Compression::Xz, false, |_| {}).is_err());
    assert!(verify_image(&src, &dest, Compression::Zstd, |_| {}).is_err());
}

#[test]
fn cache_helpers_reject_http_and_handle_empty_extension() {
    use hatos_imager_core::cache::{ImageCache, fetch_catalog_https};

    let tmp = TempDir::new().expect("tempdir");
    let cache = ImageCache::new(tmp.path().join("cache"));
    assert!(cache.root().ends_with("cache"));

    let digest = "b".repeat(64);
    let path = cache.path_for_sha256(&digest, "").expect("default ext");
    assert!(path.to_string_lossy().ends_with(".img"));

    assert!(
        cache
            .download_https("http://example.invalid/a.img", &digest, "img", |_| {})
            .is_err()
    );
    assert!(fetch_catalog_https("http://example.invalid/c.toml").is_err());
}

#[test]
fn security_hardening_rejects_traversal_empty_verify_and_oversized_stream() {
    use hatos_imager_core::{
        rpi_sd::inspect_physical_sd,
        writer::{inspect_image_stream, verify_image, write_image_to_file},
    };

    // Parent directory traversal rejected in catalog and physical SD inspection.
    assert!(Catalog::load_file(Path::new("../escape.toml")).is_err());
    assert!(inspect_physical_sd(Path::new("/dev/disk/by-id/../../etc/passwd"), false).is_err());

    let tmp = TempDir::new().expect("tempdir");
    let empty = write_sample_image(tmp.path(), "empty.img", &[]);
    let dst = write_sample_image(tmp.path(), "dst.img", b"existing");
    assert!(verify_image(&empty, &dst, Compression::Raw, |_| {}).is_err());

    // Stream inspection and max_bytes capacity enforcement.
    let src = write_sample_image(tmp.path(), "payload.img", &[0xab_u8; 256]);
    let (len, digest) = inspect_image_stream(&src, Compression::Raw, |_| {}).expect("inspect");
    assert_eq!(len, 256);
    assert_eq!(digest.len(), 64);

    let mut small_dst = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(tmp.path().join("capped.img"))
        .expect("open capped");
    let err = write_image_to_file(
        &src,
        &mut small_dst,
        Compression::Raw,
        Some(128),
        true,
        |_| {},
    )
    .unwrap_err();
    assert!(matches!(err, ImagerError::UnsafeDevice(_)));
}

#[test]
fn helper_preverifies_gzip_and_rejects_bad_sha_before_writing() {
    use std::io::Write as _;

    use flate2::{Compression as FlateLevel, write::GzEncoder};
    use hatos_imager_core::helper::{HelperRequest, execute_helper_request};
    use hatos_imager_core::writer::inspect_image_stream;

    let tmp = TempDir::new().expect("tempdir");
    let raw = b"hatos-preverified-gzip-stream";
    let gz_path = tmp.path().join("preverify.img.gz");
    let mut enc = GzEncoder::new(fs::File::create(&gz_path).unwrap(), FlateLevel::fast());
    enc.write_all(raw).unwrap();
    enc.finish().unwrap();

    let (len, digest) = inspect_image_stream(&gz_path, Compression::Gzip, |_| {}).expect("gzip");
    assert_eq!(len, raw.len() as u64);
    assert!(inspect_image_stream(&gz_path, Compression::Xz, |_| {}).is_err());

    let dest = tmp.path().join("never-created.img");
    let bad_req = HelperRequest {
        target_id: "local-image".into(),
        image_path: gz_path.clone(),
        compression: Some(Compression::Gzip),
        device_path: dest.clone(),
        expected_sha256: Some("0".repeat(64)),
        approval_token: None,
        verify: true,
        customization: Customization::default(),
    };
    let mut out = Vec::new();
    let err = execute_helper_request(&bad_req, &mut out).unwrap_err();
    assert!(matches!(err, ImagerError::ChecksumMismatch { .. }));
    assert!(
        !dest.exists(),
        "destination must not be created on pre-write mismatch"
    );

    let good_req = HelperRequest {
        expected_sha256: Some(digest),
        ..bad_req
    };
    let mut good_out = Vec::new();
    let report = execute_helper_request(&good_req, &mut good_out).expect("good gzip helper");
    assert!(report.verified);
    assert_eq!(fs::read(&dest).unwrap(), raw);
}

#[test]
fn local_image_rejects_symlinks_directories_and_hardlink_aliases() {
    use hatos_imager_core::writer::validate_local_destination;

    let tmp = TempDir::new().expect("tempdir");
    let src = write_sample_image(tmp.path(), "src.img", b"alias-test-bytes");

    // Directory destination rejected.
    assert!(validate_local_destination(&src, tmp.path()).is_err());

    // Hard link alias to source rejected.
    let hardlink = tmp.path().join("hardlink.img");
    fs::hard_link(&src, &hardlink).expect("create hard link");
    assert!(validate_local_destination(&src, &hardlink).is_err());

    // Symlink destination rejected.
    #[cfg(unix)]
    {
        let symlink = tmp.path().join("sym.img");
        std::os::unix::fs::symlink(&src, &symlink).expect("create symlink");
        assert!(validate_local_destination(&src, &symlink).is_err());
    }
}
