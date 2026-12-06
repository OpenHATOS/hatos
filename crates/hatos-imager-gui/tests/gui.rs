//! State machine, elevation, and view tests for `hatos-imager-gui`.

use std::path::{Path, PathBuf};

use hatos_imager_core::{
    catalog::Catalog,
    device::{DeviceCandidate, DeviceTransport},
    helper::HelperEvent,
    plan::KernelVariant,
    targets::TargetRegistry,
    writer::{ProgressStage, ProgressUpdate, WriteReport},
};
use hatos_imager_gui::{
    elevation::ElevationMethod,
    state::{ImagerApp, Message, WizardStep},
    view::view,
};

fn ready_sd_card() -> DeviceCandidate {
    DeviceCandidate {
        path: PathBuf::from("/dev/disk/by-id/usb-SanDisk_Reader_01-0:0"),
        display_name: "SanDisk Reader (32 GiB)".into(),
        transport: DeviceTransport::Usb,
        size_bytes: 32 * 1024 * 1024 * 1024,
        logical_block_size: 512,
        removable: true,
        is_system_disk: false,
        active_mounts: Vec::new(),
        read_only: false,
        vendor: Some("SanDisk".into()),
        model: Some("Reader".into()),
        serial: Some("01".into()),
    }
}

fn blocked_system_disk() -> DeviceCandidate {
    DeviceCandidate {
        path: PathBuf::from("/dev/disk/by-id/nvme-HostOS-0:0"),
        display_name: "Host OS NVMe (512 GiB)".into(),
        transport: DeviceTransport::Nvme,
        size_bytes: 512 * 1024 * 1024 * 1024,
        logical_block_size: 512,
        removable: false,
        is_system_disk: true,
        active_mounts: vec![PathBuf::from("/")],
        read_only: false,
        vendor: None,
        model: Some("Host OS NVMe".into()),
        serial: None,
    }
}

#[test]
fn wizard_walks_full_rpi3b_sd_flow_and_blocks_unsafe_disks() {
    let mut app = ImagerApp::new(
        TargetRegistry::builtin(),
        Catalog::default_for_workspace(Path::new(".")),
    );
    assert_eq!(app.step, WizardStep::ChooseTarget);
    assert_eq!(app.selected_target_id.as_deref(), Some("rpi3b-sd"));
    assert!(app.can_advance());

    // Selecting a planned target must not switch away from rpi3b-sd.
    app.update(Message::SelectTarget("rpi4-sd".into()));
    assert_eq!(app.selected_target_id.as_deref(), Some("rpi3b-sd"));

    // Step 1 -> Step 2 (ChooseImage)
    app.update(Message::NextStep);
    assert_eq!(app.step, WizardStep::ChooseImage);
    assert!(!app.can_advance());

    app.update(Message::SelectCatalogImage("hatos-rpi3b-local".into()));
    assert!(app.can_advance());

    // Step 2 -> Step 3 (ChooseDevice)
    app.update(Message::NextStep);
    assert_eq!(app.step, WizardStep::ChooseDevice);
    let good = ready_sd_card();
    let bad = blocked_system_disk();
    app.update(Message::DevicesLoaded(vec![bad.clone(), good.clone()]));

    // Selecting a blocked disk must keep Next disabled.
    app.update(Message::SelectDevice(bad.path));
    assert!(!app.can_advance());

    // Selecting a ready SD card enables Next.
    app.update(Message::SelectDevice(good.path));
    assert!(app.can_advance());

    // Step 3 -> Step 4 (Customize)
    app.update(Message::NextStep);
    assert_eq!(app.step, WizardStep::Customize);
    app.update(Message::SetHostname("hatos-bench".into()));
    app.update(Message::SetWifiSsid("LabWiFi".into()));
    app.update(Message::SetKernelVariant(KernelVariant::Uartboot));
    app.update(Message::ToggleVerify(true));

    // Step 4 -> Step 5 (Review)
    app.update(Message::NextStep);
    assert_eq!(app.step, WizardStep::Review);
    let req = app.build_helper_request().expect("build helper request");
    assert_eq!(req.target_id, "rpi3b-sd");
    assert_eq!(req.customization.hostname.as_deref(), Some("hatos-bench"));
    assert_eq!(req.customization.kernel_variant, KernelVariant::Uartboot);
    assert!(req.verify);

    // Begin flash -> Progress -> Complete
    app.update(Message::BeginFlash);
    assert_eq!(app.step, WizardStep::Flashing);
    assert!((app.progress_fraction() - 0.0).abs() < f32::EPSILON);

    app.update(Message::HelperEventReceived(HelperEvent::Progress(
        ProgressUpdate {
            stage: ProgressStage::Writing,
            bytes_done: 512,
            total_bytes: 1024,
        },
    )));
    assert!((app.progress_fraction() - 0.5).abs() < f32::EPSILON);

    app.update(Message::HelperEventReceived(HelperEvent::Completed(
        WriteReport {
            bytes_written: 1024,
            source_sha256: "a".repeat(64),
            verified_sha256: Some("a".repeat(64)),
            verified: true,
        },
    )));
    assert_eq!(app.step, WizardStep::Complete);

    // Reset returns to Step 1 cleanly.
    app.update(Message::Reset);
    assert_eq!(app.step, WizardStep::ChooseTarget);
    assert!(app.report.is_none());
}

#[test]
fn helper_error_transitions_to_failed_and_views_build_for_every_step() {
    let mut app = ImagerApp::new(
        TargetRegistry::builtin(),
        Catalog::default_for_workspace(Path::new(".")),
    );
    for step in [
        WizardStep::ChooseTarget,
        WizardStep::ChooseImage,
        WizardStep::ChooseDevice,
        WizardStep::Customize,
        WizardStep::Review,
        WizardStep::Flashing,
        WizardStep::Complete,
        WizardStep::Failed,
    ] {
        app.step = step;
        let _element = view(&app);
    }

    app.step = WizardStep::Flashing;
    app.update(Message::HelperEventReceived(HelperEvent::Error {
        message: "permission denied".into(),
    }));
    assert_eq!(app.step, WizardStep::Failed);
    assert_eq!(app.error_message.as_deref(), Some("permission denied"));
}

#[test]
fn elevation_methods_build_expected_commands() {
    let bin = Path::new("/usr/local/bin/hatos-imager");
    assert_eq!(
        ElevationMethod::Direct.build_command(bin),
        (
            "/usr/local/bin/hatos-imager".into(),
            vec!["internal-write-helper".into()]
        )
    );
    assert_eq!(
        ElevationMethod::Pkexec.build_command(bin),
        (
            "pkexec".into(),
            vec![
                "/usr/local/bin/hatos-imager".into(),
                "internal-write-helper".into()
            ]
        )
    );
    assert_eq!(ElevationMethod::Sudo.build_command(bin).0, "sudo");
    assert_eq!(ElevationMethod::Run0.build_command(bin).0, "run0");
    assert_eq!(ElevationMethod::Doas.build_command(bin).0, "doas");
}

#[test]
fn worker_executes_real_cli_helper_and_drives_gui_to_complete() {
    use std::{fs, process::Command};

    use hatos_imager_gui::worker::FlashWorker;
    use tempfile::TempDir;

    // Ensure the real `hatos-imager` CLI binary is built and locate it.
    let status = Command::new(env!("CARGO"))
        .args(["build", "--locked", "-p", "hatos-imager-cli"])
        .status()
        .expect("build hatos-imager-cli");
    assert!(status.success(), "cargo build -p hatos-imager-cli failed");

    let target_dir = std::env::var_os("CARGO_TARGET_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"),
        PathBuf::from,
    );
    let bin_path = target_dir.join(format!(
        "debug/hatos-imager{}",
        std::env::consts::EXE_SUFFIX
    ));
    assert!(
        bin_path.is_file(),
        "expected helper binary at {}",
        bin_path.display()
    );

    let tmp = TempDir::new().expect("tempdir");
    let source = tmp.path().join("gui-e2e.img");
    fs::write(&source, b"hatos-gui-worker-end-to-end-payload").expect("write source");
    let dest = tmp.path().join("gui-e2e-out.img");

    let mut app = ImagerApp::new(
        TargetRegistry::builtin(),
        Catalog::default_for_workspace(tmp.path()),
    );
    app.update(Message::SelectTarget("local-image".into()));
    app.update(Message::NextStep);
    app.update(Message::SetCustomImagePath(source.display().to_string()));
    app.update(Message::NextStep);
    app.update(Message::SetLocalDevicePath(dest.display().to_string()));
    app.update(Message::NextStep); // Customize
    app.update(Message::NextStep); // Review
    assert_eq!(app.step, WizardStep::Review);

    let req = app.build_helper_request().expect("build helper request");
    app.update(Message::BeginFlash);
    assert_eq!(app.step, WizardStep::Flashing);

    let mut worker = FlashWorker::spawn(ElevationMethod::Direct, bin_path, req);
    let processed = worker.wait_and_drain(&mut app);
    assert!(processed >= 2, "expected progress + completed events");
    assert_eq!(app.step, WizardStep::Complete);
    let report = app.report.as_ref().expect("write report");
    assert!(report.verified);
    assert_eq!(
        fs::read(&dest).expect("read dest"),
        b"hatos-gui-worker-end-to-end-payload"
    );
}

#[test]
fn wizard_back_navigation_worker_error_and_populated_views() {
    use hatos_imager_gui::worker::FlashWorker;

    let mut app = ImagerApp::new(
        TargetRegistry::builtin(),
        Catalog::default_for_workspace(Path::new(".")),
    );
    app.update(Message::NextStep); // ChooseImage
    app.update(Message::SetCustomImagePath("custom.img".into()));
    app.update(Message::NextStep); // ChooseDevice
    app.update(Message::DevicesLoaded(vec![
        blocked_system_disk(),
        ready_sd_card(),
    ]));
    app.update(Message::SelectDevice(ready_sd_card().path));
    drop(view(&app));

    app.update(Message::NextStep); // Customize
    app.update(Message::SetSshKeyPath("/tmp/id_ed25519.pub".into()));
    drop(view(&app));

    app.update(Message::NextStep); // Review
    app.update(Message::PreviousStep); // Customize
    assert_eq!(app.step, WizardStep::Customize);
    app.update(Message::PreviousStep); // ChooseDevice
    assert_eq!(app.step, WizardStep::ChooseDevice);
    app.update(Message::PreviousStep); // ChooseImage
    assert_eq!(app.step, WizardStep::ChooseImage);
    app.update(Message::PreviousStep); // ChooseTarget
    assert_eq!(app.step, WizardStep::ChooseTarget);

    // Worker spawning a missing binary sends an Error event and transitions to Failed.
    app.update(Message::SelectTarget("local-image".into()));
    app.update(Message::NextStep);
    app.update(Message::SetCustomImagePath("a.img".into()));
    app.update(Message::NextStep);
    app.update(Message::SetLocalDevicePath("b.img".into()));
    app.update(Message::NextStep);
    app.update(Message::NextStep);
    let req = app.build_helper_request().expect("req");
    app.update(Message::BeginFlash);

    let mut worker = FlashWorker::spawn(
        ElevationMethod::Direct,
        PathBuf::from("/nonexistent/hatos-imager-bin"),
        req,
    );
    let _polled = worker.poll_into(&mut app);
    worker.wait_and_drain(&mut app);
    assert_eq!(app.step, WizardStep::Failed);
    drop(view(&app));
}
