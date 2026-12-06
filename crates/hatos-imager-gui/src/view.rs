//! Iced 0.14 retained-mode view for the HATOS Imager wizard.

use hatos_imager_core::{
    device::{Eligibility, format_bytes},
    plan::KernelVariant,
    targets::MediaKind,
};
use iced_core::{Element, Length, Theme};
use iced_renderer::Renderer;
use iced_widget::{button, checkbox, column, container, progress_bar, row, text, text_input};

use crate::state::{ImagerApp, Message, WizardStep};

/// Build the Iced 0.14 widget tree for the current [`ImagerApp`] state.
#[must_use]
pub fn view(app: &ImagerApp) -> Element<'_, Message, Theme, Renderer> {
    let header = column![
        text("HATOS Imager").size(26),
        text(step_subtitle(app.step)).size(14),
    ]
    .spacing(4);

    let body: Element<'_, Message, Theme, Renderer> = match app.step {
        WizardStep::ChooseTarget => view_targets(app),
        WizardStep::ChooseImage => view_images(app),
        WizardStep::ChooseDevice => view_devices(app),
        WizardStep::Customize => view_customize(app),
        WizardStep::Review => view_review(app),
        WizardStep::Flashing => view_flashing(app),
        WizardStep::Complete => view_complete(app),
        WizardStep::Failed => view_failed(app),
    };

    let footer = view_footer(app);

    container(
        column![header, body, footer]
            .spacing(16)
            .width(Length::Fill),
    )
    .padding(20)
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

const fn step_subtitle(step: WizardStep) -> &'static str {
    match step {
        WizardStep::ChooseTarget => "Step 1 of 5 — Choose Target Board / Media",
        WizardStep::ChooseImage => "Step 2 of 5 — Choose HATOS Image",
        WizardStep::ChooseDevice => "Step 3 of 5 — Choose Destination Storage",
        WizardStep::Customize => "Step 4 of 5 — Optional First-Boot Customization",
        WizardStep::Review => "Step 5 of 5 — Review and Confirm Write",
        WizardStep::Flashing => "Writing and Verifying Media...",
        WizardStep::Complete => "Media Ready",
        WizardStep::Failed => "Operation Failed",
    }
}

fn view_targets(app: &ImagerApp) -> Element<'_, Message, Theme, Renderer> {
    let mut list = column![].spacing(8);
    for target in app.registry.all() {
        let selected = app.selected_target_id.as_deref() == Some(target.id.as_str());
        let badge = if target.is_implemented() {
            if selected { "[selected]" } else { "[ready]" }
        } else {
            "[planned]"
        };
        let label = format!("{badge} {} — {}", target.display_name, target.summary);
        let btn = button(text(label)).width(Length::Fill);
        if target.is_implemented() {
            list = list.push(btn.on_press(Message::SelectTarget(target.id.clone())));
        } else {
            list = list.push(btn);
        }
    }
    list.into()
}

fn view_images(app: &ImagerApp) -> Element<'_, Message, Theme, Renderer> {
    let mut list = column![text("Catalog images:")].spacing(8);
    for entry in app.available_images() {
        let selected = app.selected_image_id.as_deref() == Some(entry.id.as_str());
        let size = entry
            .size_bytes
            .map_or_else(|| "not built".into(), format_bytes);
        let prefix = if selected { "* " } else { "" };
        let label = format!("{prefix}{} ({size}) — {}", entry.name, entry.description);
        list = list.push(
            button(text(label))
                .width(Length::Fill)
                .on_press(Message::SelectCatalogImage(entry.id.clone())),
        );
    }

    list = list.push(text("Or choose a custom local .img / .img.gz path:"));
    list = list.push(
        text_input("e.g. build/hatos-sd.img", &app.custom_image_path)
            .on_input(Message::SetCustomImagePath),
    );
    list.into()
}

fn view_devices(app: &ImagerApp) -> Element<'_, Message, Theme, Renderer> {
    let is_local = app
        .selected_target()
        .is_some_and(|t| t.media_kind == MediaKind::LocalImageFile);
    if is_local {
        return column![
            text("Enter destination raw image file path:"),
            text_input("e.g. /tmp/hatos-test.img", &app.local_device_input)
                .on_input(Message::SetLocalDevicePath),
        ]
        .spacing(8)
        .into();
    }

    let mut list = column![
        row![
            text("Detected removable devices:"),
            button(text("Refresh")).on_press(Message::RefreshDevices),
        ]
        .spacing(12)
    ]
    .spacing(8);

    if app.devices.is_empty() {
        list = list.push(text(
            "No removable devices detected. Insert an SD card and click Refresh.",
        ));
    } else {
        for device in &app.devices {
            let eligibility = app.device_eligibility(device);
            let selected = app.selected_device_path.as_ref() == Some(&device.path);
            match eligibility {
                Eligibility::Ready => {
                    let prefix = if selected { "[selected] " } else { "[ready] " };
                    let label = format!(
                        "{prefix}{} — {}",
                        device.display_name,
                        device.path.display()
                    );
                    list = list.push(
                        button(text(label))
                            .width(Length::Fill)
                            .on_press(Message::SelectDevice(device.path.clone())),
                    );
                }
                Eligibility::Blocked { reasons } => {
                    let label =
                        format!("[blocked] {} ({})", device.display_name, reasons.join("; "));
                    list = list.push(button(text(label)).width(Length::Fill));
                }
            }
        }
    }
    list.into()
}

fn view_customize(app: &ImagerApp) -> Element<'_, Message, Theme, Renderer> {
    let hostname = app.customization.hostname.as_deref().unwrap_or("");
    let ssh_path = app
        .customization
        .ssh_authorized_key_path
        .as_ref()
        .map_or_else(String::new, |p| p.display().to_string());
    let wifi_ssid = app.customization.wifi_ssid.as_deref().unwrap_or("");

    column![
        text("Optional settings (all fields are opt-in; secrets are never stored in config):"),
        text_input("Hostname (optional, e.g. hatos-pi)", hostname).on_input(Message::SetHostname),
        text_input("SSH public key file path (optional)", &ssh_path)
            .on_input(Message::SetSshKeyPath),
        text_input("Wi-Fi SSID (optional)", wifi_ssid).on_input(Message::SetWifiSsid),
        row![
            button(text(
                if app.customization.kernel_variant == KernelVariant::Hatos {
                    "[x] Direct Rust Kernel (hatos)"
                } else {
                    "[ ] Direct Rust Kernel (hatos)"
                }
            ))
            .on_press(Message::SetKernelVariant(KernelVariant::Hatos)),
            button(text(
                if app.customization.kernel_variant == KernelVariant::Uartboot {
                    "[x] UART Chainloader (uartboot)"
                } else {
                    "[ ] UART Chainloader (uartboot)"
                }
            ))
            .on_press(Message::SetKernelVariant(KernelVariant::Uartboot)),
        ]
        .spacing(8),
        checkbox(app.verify)
            .label("Verify written bytes with SHA-256 readback")
            .on_toggle(Message::ToggleVerify),
    ]
    .spacing(10)
    .into()
}

fn view_review(app: &ImagerApp) -> Element<'_, Message, Theme, Renderer> {
    let target = app
        .selected_target()
        .map_or("none", |t| t.display_name.as_str());
    let image = app
        .resolved_image_path()
        .map_or_else(|| "none".into(), |p| p.display().to_string());
    let device = app
        .resolved_device_path()
        .map_or_else(|| "none".into(), |p| p.display().to_string());

    column![
        text("All existing data on the destination will be erased."),
        text(format!("Target:      {target}")),
        text(format!("Image:       {image}")),
        text(format!("Destination: {device}")),
        text(format!("Verify:      {}", app.verify)),
        button(text("Write Image")).on_press(Message::BeginFlash),
    ]
    .spacing(8)
    .into()
}

fn view_flashing(app: &ImagerApp) -> Element<'_, Message, Theme, Renderer> {
    let status = app.progress.map_or_else(
        || "Starting privileged write helper...".to_owned(),
        |update| {
            format!(
                "{:?}: {} / {}",
                update.stage,
                format_bytes(update.bytes_done),
                format_bytes(update.total_bytes)
            )
        },
    );
    column![
        text(status),
        progress_bar(0.0..=1.0, app.progress_fraction()),
    ]
    .spacing(12)
    .into()
}

fn view_complete(app: &ImagerApp) -> Element<'_, Message, Theme, Renderer> {
    let summary = app.report.as_ref().map_or_else(
        || "Write completed.".to_owned(),
        |report| {
            format!(
                "Wrote {} (SHA-256: {}, verified: {})",
                format_bytes(report.bytes_written),
                report.source_sha256,
                report.verified
            )
        },
    );
    column![
        text("Media creation succeeded. You may safely remove the SD card."),
        text(summary),
        button(text("Write Another")).on_press(Message::Reset),
    ]
    .spacing(10)
    .into()
}

fn view_failed(app: &ImagerApp) -> Element<'_, Message, Theme, Renderer> {
    let msg = app.error_message.as_deref().unwrap_or("Unknown error");
    column![
        text("Media creation failed:"),
        text(msg),
        button(text("Start Over")).on_press(Message::Reset),
    ]
    .spacing(10)
    .into()
}

fn view_footer(app: &ImagerApp) -> Element<'_, Message, Theme, Renderer> {
    let mut controls = row![].spacing(10);
    if matches!(
        app.step,
        WizardStep::ChooseImage
            | WizardStep::ChooseDevice
            | WizardStep::Customize
            | WizardStep::Review
    ) {
        controls = controls.push(button(text("Back")).on_press(Message::PreviousStep));
    }
    if matches!(
        app.step,
        WizardStep::ChooseTarget
            | WizardStep::ChooseImage
            | WizardStep::ChooseDevice
            | WizardStep::Customize
    ) {
        let next = button(text("Next"));
        if app.can_advance() {
            controls = controls.push(next.on_press(Message::NextStep));
        } else {
            controls = controls.push(next);
        }
    }
    controls.into()
}
