//! `hatos-imager-gui` host binary entry point.
//!
//! Renders and validates the Iced 0.14 wizard UI state, and supports
//! `--self-check` for headless CI verification of the full wizard widget tree.

use std::{env, path::Path, process::ExitCode};

use hatos_imager_core::{catalog::Catalog, targets::TargetRegistry};
use hatos_imager_gui::{
    state::{ImagerApp, WizardStep},
    view::view,
};

fn main() -> ExitCode {
    let cwd = env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf());
    let mut app = ImagerApp::new(
        TargetRegistry::builtin(),
        Catalog::default_for_workspace(&cwd),
    );

    if env::args().any(|arg| arg == "--self-check") {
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
            let _tree = view(&app);
        }
        println!("hatos-imager-gui self-check OK (all 8 Iced 0.14 wizard views constructed)");
        return ExitCode::SUCCESS;
    }

    println!(
        "HATOS Imager GUI (Iced 0.14 wizard library ready; {} implemented targets).",
        app.registry.implemented().len()
    );
    println!("Run `hatos-imager --help` for the interactive CLI or pass `--self-check`.");
    ExitCode::SUCCESS
}
