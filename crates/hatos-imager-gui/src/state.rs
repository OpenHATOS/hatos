//! Elm-architecture state machine for the HATOS Imager desktop wizard.

use std::path::PathBuf;

use hatos_imager_core::{
    ImagerError, Result,
    catalog::{Catalog, Compression, ImageEntry, ImageSource},
    device::{DeviceCandidate, Eligibility, discover_devices, evaluate_device},
    helper::{HelperEvent, HelperRequest},
    plan::{Customization, KernelVariant},
    targets::{MediaKind, TargetProfile, TargetRegistry},
    writer::{ProgressStage, ProgressUpdate, WriteReport},
};

/// Active page of the multi-step media creation wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardStep {
    /// Step 1: Choose the target board or media type (e.g. Raspberry Pi 3 B SD).
    ChooseTarget,
    /// Step 2: Choose an image from the catalog or a local `.img`/`.img.gz` file.
    ChooseImage,
    /// Step 3: Choose a safe removable destination device or local output file.
    ChooseDevice,
    /// Step 4: Configure optional first-boot customization (opt-in only).
    Customize,
    /// Step 5: Inspect the full summary and explicitly confirm destructive write.
    Review,
    /// Step 6: Live progress view while the helper writes and verifies.
    Flashing,
    /// Step 7: Verified completion summary.
    Complete,
    /// Terminal error state with actionable recovery message.
    Failed,
}

/// Typed UI messages processed by [`ImagerApp::update`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// Select a target profile by identifier.
    SelectTarget(String),
    /// Select a catalog image entry by identifier.
    SelectCatalogImage(String),
    /// Provide a custom local `.img` or `.img.gz` file path.
    SetCustomImagePath(String),
    /// Refresh candidate destination devices for the active target.
    RefreshDevices,
    /// Replace the discovered device list (e.g. from a background refresh or test).
    DevicesLoaded(Vec<DeviceCandidate>),
    /// Select a destination device path.
    SelectDevice(PathBuf),
    /// Enter a local output file path for `local-image` targets.
    SetLocalDevicePath(String),
    /// Toggle post-write SHA-256 readback verification.
    ToggleVerify(bool),
    /// Update optional guest hostname.
    SetHostname(String),
    /// Update optional SSH public key file path (explicit opt-in only).
    SetSshKeyPath(String),
    /// Update optional Wi-Fi SSID.
    SetWifiSsid(String),
    /// Select Raspberry Pi kernel packaging mode.
    SetKernelVariant(KernelVariant),
    /// Advance to the next wizard step when valid.
    NextStep,
    /// Return to the previous wizard step.
    PreviousStep,
    /// Transition into flashing mode (caller spawns the helper with [`ImagerApp::build_helper_request`]).
    BeginFlash,
    /// Process one NDJSON [`HelperEvent`] streamed from the write helper.
    HelperEventReceived(HelperEvent),
    /// Reset the wizard to start another card.
    Reset,
}

/// Complete UI state for the HATOS Imager wizard.
#[derive(Debug, Clone)]
pub struct ImagerApp {
    /// Active wizard page.
    pub step: WizardStep,
    /// Registered hardware/media targets.
    pub registry: TargetRegistry,
    /// Loaded image catalog.
    pub catalog: Catalog,
    /// Selected target identifier.
    pub selected_target_id: Option<String>,
    /// Selected catalog image identifier, if chosen from the catalog.
    pub selected_image_id: Option<String>,
    /// Custom local image path text input.
    pub custom_image_path: String,
    /// Discovered devices for the active target.
    pub devices: Vec<DeviceCandidate>,
    /// Selected destination device path.
    pub selected_device_path: Option<PathBuf>,
    /// Text input for `local-image` destination path.
    pub local_device_input: String,
    /// Whether readback SHA-256 verification is enabled.
    pub verify: bool,
    /// Optional first-boot customization fields.
    pub customization: Customization,
    /// Latest progress event during flashing.
    pub progress: Option<ProgressUpdate>,
    /// Final write report after successful completion.
    pub report: Option<WriteReport>,
    /// Error message shown on [`WizardStep::Failed`].
    pub error_message: Option<String>,
}

impl ImagerApp {
    /// Create a new wizard state backed by `registry` and `catalog`, defaulting
    /// to the first implemented target (`rpi3b-sd`).
    #[must_use]
    pub fn new(registry: TargetRegistry, catalog: Catalog) -> Self {
        let default_target = registry
            .implemented()
            .first()
            .map(|target| target.id.clone());
        Self {
            step: WizardStep::ChooseTarget,
            registry,
            catalog,
            selected_target_id: default_target,
            selected_image_id: None,
            custom_image_path: String::new(),
            devices: Vec::new(),
            selected_device_path: None,
            local_device_input: String::new(),
            verify: true,
            customization: Customization::default(),
            progress: None,
            report: None,
            error_message: None,
        }
    }

    /// Return the currently selected [`TargetProfile`], if any.
    #[must_use]
    pub fn selected_target(&self) -> Option<&TargetProfile> {
        self.selected_target_id
            .as_deref()
            .and_then(|id| self.registry.get(id))
    }

    /// Return catalog images compatible with the active target.
    #[must_use]
    pub fn available_images(&self) -> Vec<&ImageEntry> {
        self.selected_target_id
            .as_deref()
            .map_or_default(|id| self.catalog.images_for_target(id))
    }

    /// Resolve the active local image path from either a selected catalog entry
    /// or the custom path input.
    #[must_use]
    pub fn resolved_image_path(&self) -> Option<PathBuf> {
        if let Some(image_id) = &self.selected_image_id
            && let Some(entry) = self.catalog.images.iter().find(|item| item.id == *image_id)
            && let ImageSource::LocalFile { path } = &entry.source
        {
            return Some(path.clone());
        }
        let trimmed = self.custom_image_path.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(PathBuf::from(trimmed))
        }
    }

    /// Resolve the selected destination path (either a safe block device or a
    /// local file path for `local-image`).
    #[must_use]
    pub fn resolved_device_path(&self) -> Option<PathBuf> {
        if let Some(path) = &self.selected_device_path {
            return Some(path.clone());
        }
        if self
            .selected_target()
            .is_some_and(|target| target.media_kind == MediaKind::LocalImageFile)
        {
            let trimmed = self.local_device_input.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
        None
    }

    /// Evaluate the eligibility of a discovered device against the active target.
    #[must_use]
    pub fn device_eligibility(&self, device: &DeviceCandidate) -> Eligibility {
        self.selected_target().map_or_else(
            || Eligibility::Blocked {
                reasons: vec!["no target selected".into()],
            },
            |target| evaluate_device(device, target),
        )
    }

    /// Return `true` when the active step has valid selections to advance.
    #[must_use]
    pub fn can_advance(&self) -> bool {
        match self.step {
            WizardStep::ChooseTarget => self
                .selected_target()
                .is_some_and(TargetProfile::is_implemented),
            WizardStep::ChooseImage => self.resolved_image_path().is_some(),
            WizardStep::ChooseDevice => {
                let Some(target) = self.selected_target() else {
                    return false;
                };
                if target.media_kind == MediaKind::LocalImageFile {
                    self.resolved_device_path().is_some()
                } else {
                    self.selected_device_path.as_ref().is_some_and(|path| {
                        self.devices
                            .iter()
                            .find(|dev| dev.path == *path)
                            .is_some_and(|dev| evaluate_device(dev, target).is_ready())
                    })
                }
            }
            WizardStep::Customize | WizardStep::Review => true,
            WizardStep::Flashing | WizardStep::Complete | WizardStep::Failed => false,
        }
    }

    /// Compute normalized progress in `0.0..=1.0` for UI progress bars.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn progress_fraction(&self) -> f32 {
        match self.progress {
            Some(update) if update.stage == ProgressStage::Complete => 1.0,
            Some(update) if update.total_bytes > 0 => {
                (update.bytes_done as f32 / update.total_bytes as f32).clamp(0.0, 1.0)
            }
            _ => 0.0,
        }
    }

    /// Build a [`HelperRequest`] from the current wizard selections.
    ///
    /// # Errors
    /// Returns [`ImagerError::InvalidInput`] if any required selection is missing.
    pub fn build_helper_request(&self) -> Result<HelperRequest> {
        let target = self
            .selected_target()
            .filter(|t| t.is_implemented())
            .ok_or_else(|| {
                ImagerError::UnsupportedTarget("no implemented target selected".into())
            })?;
        let image_path = self
            .resolved_image_path()
            .ok_or_else(|| ImagerError::InvalidInput("no image selected".into()))?;
        let device_path = self
            .resolved_device_path()
            .ok_or_else(|| ImagerError::InvalidInput("no destination device selected".into()))?;

        let selected_entry = self
            .selected_image_id
            .as_deref()
            .and_then(|id| self.catalog.images.iter().find(|entry| entry.id == id));
        let expected_sha256 = selected_entry.and_then(|entry| entry.sha256.clone());
        let compression = selected_entry
            .map(|entry| entry.compression)
            .or_else(|| Some(Compression::detect_from_path(&image_path)));

        Ok(HelperRequest {
            target_id: target.id.clone(),
            image_path,
            compression,
            device_path,
            expected_sha256,
            approval_token: None,
            verify: self.verify,
            customization: self.customization.clone(),
        })
    }

    /// Process a [`Message`] and advance the Elm state machine.
    pub fn update(&mut self, message: Message) {
        match message {
            Message::SelectTarget(id) => {
                if self
                    .registry
                    .get(&id)
                    .is_some_and(TargetProfile::is_implemented)
                {
                    self.selected_target_id = Some(id);
                    self.selected_image_id = None;
                    self.selected_device_path = None;
                    self.devices.clear();
                }
            }
            Message::SelectCatalogImage(id) => {
                self.selected_image_id = Some(id);
                self.custom_image_path.clear();
            }
            Message::SetCustomImagePath(path) => {
                self.custom_image_path = path;
                if !self.custom_image_path.trim().is_empty() {
                    self.selected_image_id = None;
                }
            }
            Message::RefreshDevices => {
                if let Some(target) = self.selected_target().cloned() {
                    self.devices = discover_devices(&target);
                }
            }
            Message::DevicesLoaded(devices) => {
                self.devices = devices;
            }
            Message::SelectDevice(path) => {
                self.selected_device_path = Some(path);
            }
            Message::SetLocalDevicePath(path) => {
                self.local_device_input = path;
                self.selected_device_path = None;
            }
            Message::ToggleVerify(verify) => {
                self.verify = verify;
            }
            Message::SetHostname(hostname) => {
                self.customization.hostname = non_empty(&hostname);
            }
            Message::SetSshKeyPath(path) => {
                self.customization.ssh_authorized_key_path = non_empty(&path).map(PathBuf::from);
            }
            Message::SetWifiSsid(ssid) => {
                self.customization.wifi_ssid = non_empty(&ssid);
            }
            Message::SetKernelVariant(variant) => {
                self.customization.kernel_variant = variant;
            }
            Message::NextStep => self.advance_step(),
            Message::PreviousStep => self.retreat_step(),
            Message::BeginFlash => {
                if self.step == WizardStep::Review {
                    self.progress = None;
                    self.report = None;
                    self.error_message = None;
                    self.step = WizardStep::Flashing;
                }
            }
            Message::HelperEventReceived(event) => match event {
                HelperEvent::Progress(update) => {
                    self.progress = Some(update);
                }
                HelperEvent::Completed(report) => {
                    self.report = Some(report);
                    self.step = WizardStep::Complete;
                }
                HelperEvent::Error { message } => {
                    self.error_message = Some(message);
                    self.step = WizardStep::Failed;
                }
            },
            Message::Reset => {
                self.step = WizardStep::ChooseTarget;
                self.progress = None;
                self.report = None;
                self.error_message = None;
            }
        }
    }
    fn advance_step(&mut self) {
        if !self.can_advance() {
            return;
        }
        self.step = match self.step {
            WizardStep::ChooseTarget => WizardStep::ChooseImage,
            WizardStep::ChooseImage => WizardStep::ChooseDevice,
            WizardStep::ChooseDevice => {
                if self
                    .selected_target()
                    .is_some_and(|t| t.supports_customization)
                {
                    WizardStep::Customize
                } else {
                    WizardStep::Review
                }
            }
            WizardStep::Customize => WizardStep::Review,
            other => other,
        };
    }

    fn retreat_step(&mut self) {
        self.step = match self.step {
            WizardStep::ChooseImage => WizardStep::ChooseTarget,
            WizardStep::ChooseDevice => WizardStep::ChooseImage,
            WizardStep::Customize => WizardStep::ChooseDevice,
            WizardStep::Review => {
                if self
                    .selected_target()
                    .is_some_and(|t| t.supports_customization)
                {
                    WizardStep::Customize
                } else {
                    WizardStep::ChooseDevice
                }
            }
            other => other,
        };
    }
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}
