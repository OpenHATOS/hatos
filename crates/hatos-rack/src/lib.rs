//! Offline catalog verification for Hat Rack.

mod catalog;
#[cfg(test)]
mod counting;
mod date;
mod desktop;
mod package;
mod store;
mod ustar;

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;

pub use catalog::{BaseApi, Catalog, PublicKey, Release, import};

pub use package::{CliEntry, EntryPoints, WaylandEntry, extract};

pub use store::{
    Change, CliApp, GenerationStatus, History, Installed, Plan, RetainedGeneration, Source, apply,
    apply_checked, gc, history, installed, installed_with_status, plan, prepare_app_data,
    resolve_command, verify,
};

pub use date::civil_date;
pub use store::{WaylandApp, package_built, system_wayland_apps, wayland_apps};
