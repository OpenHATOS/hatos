//! Command-line interface for `hatos-imager`.
//!
//! All target metadata, catalog parsing, device safety checks, and verified
//! image writes live in `hatos-imager-core`; this crate owns only argument
//! parsing and terminal/JSON presentation.

use std::{
    env,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use clap::{Parser, Subcommand, ValueEnum};
use hatos_imager_core::{
    ImagerError, Result,
    cache::fetch_catalog_https,
    catalog::{Catalog, Compression},
    customize::{apply_customization, has_customizations},
    device::{DeviceCandidate, Eligibility, discover_devices, evaluate_device, format_bytes},
    helper::{HelperEvent, HelperRequest, encode_event_line, execute_helper_request},
    plan::{Customization, KernelVariant, PlanRequest, build_plan, resolve_implemented_target},
    rpi_sd::inspect_physical_sd,
    targets::{MediaKind, TargetRegistry},
    writer::{verify_image, write_image},
};
use serde::Serialize;

/// Host-side CLI for creating and verifying bootable HATOS media.
#[derive(Debug, Parser)]
#[command(
    name = "hatos-imager",
    version,
    about = "Create and verify bootable HATOS media (Raspberry Pi SD cards and future targets)"
)]
pub struct Cli {
    /// Subcommand to execute.
    #[command(subcommand)]
    pub command: Command,
}

/// Supported CLI subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// List supported media targets.
    Targets {
        /// Include planned targets that are not yet implemented.
        #[arg(long)]
        all: bool,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show available images from a catalog file, HTTPS URL, or local workspace.
    Catalog {
        /// Optional path or `https://` URL to a `.toml` or `.json` catalog manifest.
        #[arg(long, alias = "file")]
        repo: Option<String>,
        /// Filter images to a specific target identifier (e.g. `rpi3b-sd`).
        #[arg(long)]
        target: Option<String>,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Discover candidate destination devices for a target.
    Devices {
        /// Target identifier to evaluate devices against.
        #[arg(long, default_value = "rpi3b-sd")]
        target: String,
        /// Include blocked devices with their rejection reasons.
        #[arg(long)]
        all: bool,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Inspect a physical Raspberry Pi SD card via `hatos-image` and print its approval token.
    InspectCard {
        /// Whole-disk `/dev/disk/by-id/...` path.
        #[arg(long)]
        device: PathBuf,
        /// Permit a disposable loop fixture under `build/fixtures/`.
        #[arg(long)]
        allow_loop: bool,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Validate inputs and print an inspectable flash plan without writing.
    Plan {
        /// Target identifier (e.g. `rpi3b-sd`, `local-image`).
        #[arg(long, default_value = "rpi3b-sd")]
        target: String,
        /// Path to the source image file (`.img` or `.img.gz`).
        #[arg(long)]
        image: PathBuf,
        /// Destination block device or local file path.
        #[arg(long)]
        device: PathBuf,
        /// Optional expected SHA-256 checksum of the source image.
        #[arg(long)]
        sha256: Option<String>,
        /// Skip post-write readback verification.
        #[arg(long)]
        no_verify: bool,
        /// Optional guest hostname for first-boot customization.
        #[arg(long)]
        hostname: Option<String>,
        /// Optional path to an SSH public key file.
        #[arg(long)]
        ssh_key: Option<PathBuf>,
        /// Raspberry Pi kernel packaging mode.
        #[arg(long, value_enum, default_value_t = CliKernelVariant::Hatos)]
        kernel_variant: CliKernelVariant,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Write and verify an image (`.img` or `.img.gz`) against a validated destination.
    Write {
        /// Target identifier (e.g. `local-image`, `rpi3b-sd`).
        #[arg(long, default_value = "rpi3b-sd")]
        target: String,
        /// Path to the source image file (`.img` or `.img.gz`).
        #[arg(long)]
        image: PathBuf,
        /// Destination block device or local file path.
        #[arg(long)]
        device: PathBuf,
        /// Optional expected SHA-256 checksum of the uncompressed image.
        #[arg(long)]
        sha256: Option<String>,
        /// Skip post-write readback verification.
        #[arg(long)]
        no_verify: bool,
        /// Optional guest hostname for first-boot customization.
        #[arg(long)]
        hostname: Option<String>,
        /// Optional path to an SSH public key file.
        #[arg(long)]
        ssh_key: Option<PathBuf>,
        /// Optional HATOS boot target (e.g. `graphical.target`).
        #[arg(long)]
        boot_target: Option<String>,
        /// Optional Wi-Fi SSID.
        #[arg(long)]
        wifi_ssid: Option<String>,
        /// Raspberry Pi kernel packaging mode.
        #[arg(long, value_enum, default_value_t = CliKernelVariant::Hatos)]
        kernel_variant: CliKernelVariant,
        /// Confirm destructive write to the destination path.
        #[arg(long)]
        yes: bool,
        /// Stream newline-delimited JSON progress events on stdout.
        #[arg(long)]
        ndjson: bool,
        /// Emit final report as machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Verify that a destination contains the exact bytes of a source image.
    Verify {
        /// Path to the source image file (`.img` or `.img.gz`).
        #[arg(long)]
        image: PathBuf,
        /// Destination block device or local file path.
        #[arg(long)]
        device: PathBuf,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Internal privilege-separated write helper (reads JSON request from stdin,
    /// writes NDJSON progress events to stdout).
    #[command(hide = true)]
    InternalWriteHelper,
}

/// CLI mirror of [`KernelVariant`].
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliKernelVariant {
    /// Direct firmware boot of the Rust kernel (`kernel8.img`).
    Hatos,
    /// UART chainloader (`uartboot`).
    Uartboot,
}

impl From<CliKernelVariant> for KernelVariant {
    fn from(value: CliKernelVariant) -> Self {
        match value {
            CliKernelVariant::Hatos => Self::Hatos,
            CliKernelVariant::Uartboot => Self::Uartboot,
        }
    }
}

#[derive(Debug, Serialize)]
struct EvaluatedDevice {
    device: DeviceCandidate,
    eligibility: Eligibility,
}

/// Execute a parsed [`Cli`] command, reading optional helper input from stdin
/// and writing output to `out`.
///
/// # Errors
/// Returns an [`ImagerError`] if validation, discovery, writing, or output
/// formatting fails.
pub fn run(cli: Cli, out: &mut dyn Write) -> Result<()> {
    let mut stdin = io::stdin().lock();
    run_with_io(cli, &mut stdin, out)
}

/// Execute a parsed [`Cli`] command with explicit `input` and `out` streams.
///
/// # Errors
/// Returns an [`ImagerError`] if validation, discovery, writing, or output
/// formatting fails.
pub fn run_with_io(cli: Cli, input: &mut dyn Read, out: &mut dyn Write) -> Result<()> {
    let registry = TargetRegistry::builtin();
    match cli.command {
        Command::Targets { all, json } => run_targets(&registry, all, json, out),
        Command::Catalog { repo, target, json } => {
            run_catalog(repo.as_deref(), target.as_deref(), json, out)
        }
        Command::Devices { target, all, json } => run_devices(&registry, &target, all, json, out),
        Command::InspectCard {
            device,
            allow_loop,
            json,
        } => run_inspect_card(&device, allow_loop, json, out),
        Command::Plan {
            target,
            image,
            device,
            sha256,
            no_verify,
            hostname,
            ssh_key,
            kernel_variant,
            json,
        } => {
            let customization = Customization {
                hostname,
                ssh_authorized_key_path: ssh_key,
                wifi_ssid: None,
                boot_target: None,
                kernel_variant: kernel_variant.into(),
            };
            run_plan(
                &registry,
                &target,
                &image,
                &device,
                sha256.as_deref(),
                !no_verify,
                customization,
                json,
                out,
            )
        }
        Command::Write {
            target,
            image,
            device,
            sha256,
            no_verify,
            hostname,
            ssh_key,
            boot_target,
            wifi_ssid,
            kernel_variant,
            yes,
            ndjson,
            json,
        } => {
            let output = if ndjson {
                WriteOutput::Ndjson
            } else if json {
                WriteOutput::Json
            } else {
                WriteOutput::Text
            };
            let customization = Customization {
                hostname,
                ssh_authorized_key_path: ssh_key,
                wifi_ssid,
                boot_target,
                kernel_variant: kernel_variant.into(),
            };
            run_write(
                &registry,
                &target,
                &image,
                &device,
                sha256.as_deref(),
                !no_verify,
                yes,
                &customization,
                output,
                out,
            )
        }
        Command::Verify {
            image,
            device,
            json,
        } => run_verify(&image, &device, json, out),
        Command::InternalWriteHelper => run_internal_write_helper(input, out),
    }
}

fn run_internal_write_helper(input: &mut dyn Read, out: &mut dyn Write) -> Result<()> {
    let mut text = String::new();
    input.read_to_string(&mut text)?;
    let request: HelperRequest = serde_json::from_str(&text)
        .map_err(|err| ImagerError::InvalidInput(format!("invalid helper request JSON: {err}")))?;
    execute_helper_request(&request, out)?;
    Ok(())
}

fn run_targets(
    registry: &TargetRegistry,
    all: bool,
    json: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let targets: Vec<_> = if all {
        registry.all().iter().collect()
    } else {
        registry.implemented()
    };
    if json {
        write_json(out, &targets)?;
        return Ok(());
    }
    for target in targets {
        let status = if target.is_implemented() {
            "ready"
        } else {
            "planned"
        };
        writeln!(
            out,
            "{:<18} [{:<7}] {} — {}",
            target.id, status, target.display_name, target.summary
        )?;
    }
    Ok(())
}

fn run_catalog(
    repo: Option<&str>,
    target_filter: Option<&str>,
    json: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let catalog = match repo {
        Some(source) if source.starts_with("https://") || source.starts_with("http://") => {
            fetch_catalog_https(source)?
        }
        Some(path) => Catalog::load_file(Path::new(path))?,
        None => {
            let cwd = env::current_dir()?;
            Catalog::default_for_workspace(&cwd)
        }
    };
    let entries: Vec<_> = match target_filter {
        Some(target_id) => catalog.images_for_target(target_id),
        None => catalog.images.iter().collect(),
    };
    if json {
        write_json(out, &entries)?;
        return Ok(());
    }
    if entries.is_empty() {
        writeln!(out, "No matching images in catalog.")?;
        return Ok(());
    }
    for entry in entries {
        let size = entry
            .size_bytes
            .map_or_else(|| "not built".into(), format_bytes);
        writeln!(
            out,
            "{:<22} target={:<12} version={} size={} — {}",
            entry.id, entry.target_id, entry.version, size, entry.name
        )?;
    }
    Ok(())
}

fn run_devices(
    registry: &TargetRegistry,
    target_id: &str,
    all: bool,
    json: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let target = resolve_implemented_target(registry, target_id)?;
    let discovered = discover_devices(target);
    let evaluated: Vec<EvaluatedDevice> = discovered
        .into_iter()
        .map(|device| {
            let eligibility = evaluate_device(&device, target);
            EvaluatedDevice {
                device,
                eligibility,
            }
        })
        .filter(|item| all || item.eligibility.is_ready())
        .collect();

    if json {
        write_json(out, &evaluated)?;
        return Ok(());
    }
    if evaluated.is_empty() {
        if target.media_kind == MediaKind::LocalImageFile {
            writeln!(
                out,
                "Target '{}' writes to any regular host file path via --device <path>.",
                target.id
            )?;
        } else {
            writeln!(
                out,
                "No eligible devices found for target '{}' (pass --all to inspect blocked disks).",
                target.id
            )?;
        }
        return Ok(());
    }
    for item in &evaluated {
        match &item.eligibility {
            Eligibility::Ready => {
                writeln!(
                    out,
                    "[ready]   {}  {}",
                    item.device.path.display(),
                    item.device.display_name
                )?;
            }
            Eligibility::Blocked { reasons } => {
                writeln!(
                    out,
                    "[blocked] {}  {} ({})",
                    item.device.path.display(),
                    item.device.display_name,
                    reasons.join("; ")
                )?;
            }
        }
    }
    Ok(())
}

fn run_inspect_card(
    device: &Path,
    allow_loop: bool,
    json: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let summary = inspect_physical_sd(device, allow_loop)?;
    if json {
        write_json(out, &summary)?;
        return Ok(());
    }
    writeln!(out, "By-ID Name:  {}", summary.by_id_name)?;
    writeln!(out, "Token:       {}", summary.approval_token)?;
    writeln!(
        out,
        "Size:        {} ({} B sectors)",
        format_bytes(summary.size_bytes),
        summary.logical_block_size
    )?;
    writeln!(out, "Partitions:  {}", summary.partition_count)?;
    if summary.busy_uses.is_empty() {
        writeln!(out, "Status:      unmounted (ready)")?;
    } else {
        writeln!(out, "Status:      busy ({})", summary.busy_uses.join("; "))?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_plan(
    registry: &TargetRegistry,
    target_id: &str,
    image: &Path,
    device: &Path,
    expected_sha256: Option<&str>,
    verify: bool,
    customization: Customization,
    json: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let target = resolve_implemented_target(registry, target_id)?;
    let discovered = discover_devices(target);
    let candidate = discovered.iter().find(|item| item.path == device);

    let plan = build_plan(
        registry,
        &PlanRequest {
            target_id,
            image_path: image,
            device_path: device,
            expected_sha256,
            device_candidate: candidate,
            verify,
            customization,
        },
    )?;

    if json {
        write_json(out, &plan)?;
        return Ok(());
    }
    writeln!(out, "Target:      {}", plan.target_id)?;
    writeln!(
        out,
        "Image:       {} ({})",
        plan.image_path.display(),
        format_bytes(plan.image_size_bytes)
    )?;
    writeln!(out, "SHA-256:     {}", plan.image_sha256)?;
    writeln!(out, "Destination: {}", plan.device_path.display())?;
    writeln!(out, "Verify:      {}", plan.verify)?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteOutput {
    Text,
    Json,
    Ndjson,
}

#[allow(clippy::too_many_arguments)]
fn run_write(
    registry: &TargetRegistry,
    target_id: &str,
    image: &Path,
    device: &Path,
    expected_sha256: Option<&str>,
    verify: bool,
    confirmed: bool,
    customization: &Customization,
    output: WriteOutput,
    out: &mut dyn Write,
) -> Result<()> {
    if !confirmed {
        return Err(ImagerError::InvalidInput(
            "refusing to write without --yes confirmation (run `hatos-imager plan` first to inspect)"
                .into(),
        ));
    }
    let target = resolve_implemented_target(registry, target_id)?;
    let discovered = discover_devices(target);
    let candidate = discovered.iter().find(|item| item.path == device);
    if target.media_kind != MediaKind::LocalImageFile && candidate.is_none() {
        return Err(ImagerError::UnsafeDevice(vec![format!(
            "destination {} was not found among removable /dev/disk/by-id/ candidates for '{}'",
            device.display(),
            target.id
        )]));
    }

    let compression = Compression::detect_from_path(image);
    let expected_for_plan = if compression == Compression::Raw {
        expected_sha256
    } else {
        None
    };

    let plan = build_plan(
        registry,
        &PlanRequest {
            target_id,
            image_path: image,
            device_path: device,
            expected_sha256: expected_for_plan,
            device_candidate: candidate,
            verify,
            customization: customization.clone(),
        },
    )?;

    let report = write_image(
        &plan.image_path,
        &plan.device_path,
        compression,
        plan.verify,
        |update| {
            if output == WriteOutput::Ndjson
                && let Ok(line) = encode_event_line(&HelperEvent::Progress(update))
            {
                let _ = writeln!(out, "{line}");
                let _ = out.flush();
            }
        },
    )?;

    if let Some(expected) = expected_sha256
        && !expected.eq_ignore_ascii_case(&report.source_sha256)
    {
        return Err(ImagerError::ChecksumMismatch {
            expected: expected.to_ascii_lowercase(),
            actual: report.source_sha256,
        });
    }

    if has_customizations(customization) {
        apply_customization(&plan.device_path, customization)?;
    }

    match output {
        WriteOutput::Ndjson => {
            let line = encode_event_line(&HelperEvent::Completed(report))?;
            writeln!(out, "{line}")?;
            return Ok(());
        }
        WriteOutput::Json => {
            write_json(out, &report)?;
            return Ok(());
        }
        WriteOutput::Text => {}
    }
    writeln!(
        out,
        "Wrote {} ({} bytes) to {}",
        plan.image_path.display(),
        report.bytes_written,
        plan.device_path.display()
    )?;
    writeln!(out, "Source SHA-256:   {}", report.source_sha256)?;
    if let Some(verified) = &report.verified_sha256 {
        writeln!(out, "Verified SHA-256: {verified} (OK)")?;
    }
    Ok(())
}

fn run_verify(image: &Path, device: &Path, json: bool, out: &mut dyn Write) -> Result<()> {
    let compression = Compression::detect_from_path(image);
    let report = verify_image(image, device, compression, |_| {})?;
    if json {
        write_json(out, &report)?;
        return Ok(());
    }
    writeln!(
        out,
        "Verified {} bytes of {} against {} (SHA-256: {})",
        report.bytes_verified,
        device.display(),
        image.display(),
        report.destination_sha256
    )?;
    Ok(())
}

fn write_json(out: &mut dyn Write, value: &impl Serialize) -> Result<()> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|err| ImagerError::InvalidInput(format!("JSON serialization failed: {err}")))?;
    writeln!(out, "{text}")?;
    Ok(())
}
