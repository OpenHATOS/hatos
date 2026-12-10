//! Installation state and publication of complete application generations.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    EntryPoints, Release,
    catalog::{accepted_catalog, is_digest, is_id},
    extract,
    ustar::invalid,
};

const STATE_LIMIT: u64 = 16 << 20;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Installed {
    pub release: Release,
    pub pin: Option<String>,
    pub entry_points: EntryPoints,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Active {
    current: Option<String>,
    previous: Option<String>,
}

#[derive(Default, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Generation {
    apps: BTreeMap<String, Installed>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct Selection {
    release: Release,
    pin: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub enum Change<'a> {
    Install(&'a str),
    Upgrade(Option<&'a str>),
    Remove(&'a str),
    Rollback(Option<&'a str>),
}

pub struct Source<'a> {
    pub repository: &'a str,
    pub key: &'a [u8; 32],
    pub now: Option<u64>,
}

impl Source<'_> {
    /// Read the catalog accepted for this trust anchor.
    ///
    /// # Errors
    /// Returns an error if no catalog is available for this key and time.
    pub fn catalog(&self, store: &Path) -> io::Result<(crate::Catalog, String)> {
        accepted_catalog(store, self.repository, self.key, self.now)
    }
}

#[derive(Debug, Serialize)]
pub struct Plan {
    schema_version: u32,
    active: Option<String>,
    catalog: Option<String>,
    changes: BTreeMap<String, Delta>,
    retained_generation: Option<String>,
    estimated_additional_bytes: u64,
    #[serde(skip)]
    selected: BTreeMap<String, Selection>,
    #[serde(skip)]
    rollback: Option<String>,
}

#[derive(Debug, Serialize)]
struct Delta {
    previous: Option<Release>,
    selected: Option<Release>,
    pinned_version: Option<String>,
}

fn read_optional<T: for<'a> Deserialize<'a>>(path: &Path) -> io::Result<Option<T>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(STATE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > STATE_LIMIT {
        return Err(invalid("generation state exceeds its size limit"));
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(io::Error::other)
}

fn active(store: &Path) -> io::Result<Active> {
    Ok(read_optional(&store.join("active.json"))?.unwrap_or_default())
}

fn generation(store: &Path, id: Option<&str>) -> io::Result<Generation> {
    let Some(id) = id else {
        return Ok(Generation::default());
    };
    if !is_digest(id) {
        return Err(invalid("invalid generation identifier"));
    }
    read_optional(&store.join("generations").join(id))?.ok_or_else(|| invalid("missing generation"))
}

fn compatible(release: &Release, base_api: u32) -> bool {
    (release.base_api.min..=release.base_api.max).contains(&base_api)
}

fn eligible(generation: &Generation, base_api: u32) -> bool {
    generation
        .apps
        .values()
        .all(|app| compatible(&app.release, base_api))
}

/// Return the effective app set for the current base API.
///
/// # Errors
/// Returns errors reading the active or retained generation records.
pub fn installed(store: &Path, base_api: u32) -> io::Result<Vec<Installed>> {
    let active = active(store)?;
    let current = generation(store, active.current.as_deref())?;
    if eligible(&current, base_api) {
        return Ok(current.apps.into_values().collect());
    }
    let previous = generation(store, active.previous.as_deref())?;
    if eligible(&previous, base_api) {
        return Ok(previous.apps.into_values().collect());
    }
    Ok(Vec::new())
}

/// Verify the effective generation against its retained package archives.
///
/// # Errors
/// Returns an error if the requested app is absent or a selected package fails verification.
pub fn verify(store: &Path, base_api: u32, id: Option<&str>) -> io::Result<Vec<String>> {
    let mut verified = Vec::new();
    for app in installed(store, base_api)?
        .into_iter()
        .filter(|app| id.is_none_or(|id| app.release.id == id))
    {
        let digest = &app.release.sha256;
        if !is_digest(digest) {
            return Err(invalid("invalid installed package digest"));
        }
        let object = store.join("objects").join(digest);
        crate::package::verify_installed(
            &store.join("archives").join(digest),
            &app.release,
            &object,
            &app.entry_points,
        )?;
        let metadata = object.join("entries.json");
        if !metadata.symlink_metadata()?.is_file()
            || read_optional::<EntryPoints>(&metadata)?.as_ref() != Some(&app.entry_points)
        {
            return Err(invalid(
                "cached entry points differ from the installed package",
            ));
        }
        verified.push(app.release.id);
    }
    if id.is_some() && verified.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "app is not installed",
        ));
    }
    Ok(verified)
}

#[derive(Debug, Serialize)]
pub struct RetainedGeneration {
    id: String,
    active: bool,
    previous: bool,
    compatible: bool,
}

/// List the generation IDs available for explicit rollback.
///
/// # Errors
/// Returns errors reading the generation directory or a generation record.
pub fn history(store: &Path, base_api: u32) -> io::Result<Vec<RetainedGeneration>> {
    let active = active(store)?;
    let entries = match fs::read_dir(store.join("generations")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut retained = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().filter(|id| is_digest(id)) else {
            continue;
        };
        let generation = generation(store, Some(id))?;
        retained.push(RetainedGeneration {
            id: id.to_owned(),
            active: active.current.as_deref() == Some(id),
            previous: active.previous.as_deref() == Some(id),
            compatible: eligible(&generation, base_api),
        });
    }
    retained.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    Ok(retained)
}

fn resolve(releases: &[Release], id: &str, pin: Option<&str>, base: u32) -> io::Result<Release> {
    let mut best = None::<(Version, &Release)>;
    for r in releases
        .iter()
        .filter(|r| r.id == id && compatible(r, base) && pin.is_none_or(|pin| pin == r.version))
    {
        let version = Version::parse(&r.version).map_err(io::Error::other)?;
        if best.as_ref().is_none_or(|(previous, selected)| {
            version
                .cmp_precedence(previous)
                .then_with(|| r.revision.cmp(&selected.revision))
                .is_gt()
        }) {
            best = Some((version, r));
        }
    }
    best.map(|(_, release)| release.clone()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("no compatible release for {id}"),
        )
    })
}

fn selections(generation: &Generation) -> BTreeMap<String, Selection> {
    generation
        .apps
        .iter()
        .map(|(id, app)| {
            (
                id.clone(),
                Selection {
                    release: app.release.clone(),
                    pin: app.pin.clone(),
                },
            )
        })
        .collect()
}

fn check_names(id: &str, entries: &EntryPoints, commands: &mut BTreeSet<String>) -> io::Result<()> {
    if entries.wayland.is_some() && (id == "launcher" || hatos_apps::find(id).is_some()) {
        return Err(invalid("package claims a built-in Wayland app ID"));
    }
    for command in &entries.cli {
        if !is_id(&command.name) || command.name == "rack" {
            return Err(invalid("invalid or reserved CLI name"));
        }
        if !commands.insert(command.name.clone())
            || ["/bin", "/usr/bin"]
                .iter()
                .any(|root| fs::symlink_metadata(Path::new(root).join(&command.name)).is_ok())
        {
            return Err(invalid("package claims an occupied CLI name"));
        }
    }
    Ok(())
}

fn preflight(store: &Path, selected: &BTreeMap<String, Selection>) -> io::Result<u64> {
    let mut needed = 64 * 1024_u64;
    let mut commands = BTreeSet::new();
    let mut unmaterialized = BTreeSet::new();
    for (id, selection) in selected {
        let digest = &selection.release.sha256;
        if !is_digest(digest) {
            return Err(invalid("invalid digest in application generation"));
        }
        let object = store.join("objects").join(digest);
        let entries = if object.is_dir() {
            read_optional(&object.join("entries.json"))?
                .ok_or_else(|| invalid("object lacks entry point metadata"))?
        } else {
            let (entries, size) =
                crate::package::preview(&store.join("archives").join(digest), &selection.release)?;
            if unmaterialized.insert(digest) {
                needed = needed
                    .checked_add(size)
                    .ok_or_else(|| invalid("package allocation estimate overflow"))?;
            }
            entries
        };
        check_names(id, &entries, &mut commands)?;
    }
    Ok(needed)
}

fn changes(
    current: &Generation,
    selected: &BTreeMap<String, Selection>,
) -> BTreeMap<String, Delta> {
    let mut changes = BTreeMap::new();
    for id in current
        .apps
        .keys()
        .chain(selected.keys())
        .collect::<BTreeSet<_>>()
    {
        let old = current.apps.get(id);
        let new = selected.get(id);
        if old.map(|app| (&app.release, &app.pin))
            != new.map(|selection| (&selection.release, &selection.pin))
        {
            changes.insert(
                id.clone(),
                Delta {
                    previous: old.map(|app| app.release.clone()),
                    selected: new.map(|selection| selection.release.clone()),
                    pinned_version: new.and_then(|selection| selection.pin.clone()),
                },
            );
        }
    }
    changes
}

fn make_plan(
    store: &Path,
    source: Option<&Source<'_>>,
    base: u32,
    change: Change<'_>,
) -> io::Result<Plan> {
    let active = active(store)?;
    let current = generation(store, active.current.as_deref())?;
    let mut selected = selections(&current);
    let mut catalog = None;
    let mut rollback = None;
    match change {
        Change::Install(_) | Change::Upgrade(_) => {
            let source =
                source.ok_or_else(|| invalid("install or upgrade requires an imported catalog"))?;
            let (available, digest) = source.catalog(store)?;
            catalog = Some(digest);
            match change {
                Change::Install(spec) => {
                    let (id, pin) = spec
                        .split_once('@')
                        .map_or((spec, None), |(id, version)| (id, Some(version)));
                    if !is_id(id) {
                        return Err(invalid("invalid package ID"));
                    }
                    selected.insert(
                        id.to_owned(),
                        Selection {
                            release: resolve(&available.releases, id, pin, base)?,
                            pin: pin.map(str::to_owned),
                        },
                    );
                }
                Change::Upgrade(id) => {
                    if id.is_some_and(|id| !selected.contains_key(id)) {
                        return Err(invalid("app is not installed"));
                    }
                    for (name, selection) in selected
                        .iter_mut()
                        .filter(|(name, _)| id.is_none_or(|id| id == *name))
                    {
                        let new =
                            resolve(&available.releases, name, selection.pin.as_deref(), base)?;
                        let new_version = Version::parse(&new.version).map_err(io::Error::other)?;
                        let old =
                            Version::parse(&selection.release.version).map_err(io::Error::other)?;
                        if new_version
                            .cmp_precedence(&old)
                            .then_with(|| new.revision.cmp(&selection.release.revision))
                            .is_gt()
                        {
                            selection.release = new;
                        }
                    }
                }
                _ => unreachable!("catalog changes match install or upgrade"),
            }
        }
        Change::Remove(id) => {
            if !is_id(id) || selected.remove(id).is_none() {
                return Err(invalid("app is not installed"));
            }
        }
        Change::Rollback(id) => {
            let id = id
                .or(active.previous.as_deref())
                .ok_or_else(|| invalid("no retained generation"))?;
            let target = generation(store, Some(id))?;
            selected = selections(&target);
            rollback = Some(id.to_owned());
        }
    }
    if selected
        .values()
        .any(|selection| !compatible(&selection.release, base))
    {
        return Err(invalid("generation is incompatible with the running base"));
    }

    let changes = changes(&current, &selected);
    let needed = preflight(store, &selected)?;
    Ok(Plan {
        schema_version: 1,
        active: active.current.clone(),
        catalog,
        changes,
        retained_generation: active.current,
        estimated_additional_bytes: needed,
        selected,
        rollback,
    })
}

/// Compute a read-only application transaction plan.
///
/// # Errors
/// Returns errors for missing, expired or incompatible releases and unreadable state.
pub fn plan(
    store: &Path,
    source: Option<&Source<'_>>,
    base: u32,
    change: Change<'_>,
) -> io::Result<Plan> {
    make_plan(store, source, base, change)
}

fn store_file(directory: &Path, destination: &Path, bytes: &[u8]) -> io::Result<()> {
    if bytes.len() as u64 > STATE_LIMIT {
        return Err(invalid("output generation exceeds its size limit"));
    }
    let mut staged = tempfile::NamedTempFile::new_in(directory)?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    staged.persist(destination).map_err(io::Error::other)?;
    File::open(directory)?.sync_all()
}

fn ensure_object(store: &Path, release: &Release) -> io::Result<EntryPoints> {
    let objects = store.join("objects");
    let target = objects.join(&release.sha256);
    if target.is_dir() {
        let metadata = target.join("entries.json");
        return read_optional(&metadata)?
            .ok_or_else(|| invalid("object lacks entry point metadata"));
    }
    let stage = tempfile::tempdir_in(&objects)?;
    let entries = extract(
        &store.join("archives").join(&release.sha256),
        release,
        stage.path(),
    )?;
    let metadata = serde_json::to_vec(&entries).map_err(io::Error::other)?;
    store_file(stage.path(), &stage.path().join("entries.json"), &metadata)?;
    fs::rename(stage.path(), target)?;
    File::open(objects)?.sync_all()?;
    Ok(entries)
}

fn build_generation(store: &Path, selected: BTreeMap<String, Selection>) -> io::Result<Generation> {
    let mut apps = BTreeMap::new();
    let mut commands = BTreeSet::new();
    for (id, Selection { release, pin }) in selected {
        let entry_points = ensure_object(store, &release)?;
        check_names(&id, &entry_points, &mut commands)?;
        apps.insert(
            id,
            Installed {
                release,
                pin,
                entry_points,
            },
        );
    }
    Ok(Generation { apps })
}

/// Apply a transaction under the single-writer lock and publish its generation.
///
/// # Errors
/// Returns errors on an invalid plan, conflicting app entries, storage errors or insufficient space.
pub fn apply(
    store: &Path,
    source: Option<&Source<'_>>,
    base: u32,
    change: Change<'_>,
) -> io::Result<Plan> {
    fs::create_dir_all(store)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(store.join("writer.lock"))?;
    lock.lock()?;
    let mut plan = make_plan(store, source, base, change)?;
    if plan.changes.is_empty()
        && plan
            .rollback
            .as_ref()
            .is_none_or(|id| Some(id) == plan.active.as_ref())
    {
        return Ok(plan);
    }
    let next = if let Some(id) = &plan.rollback {
        id.clone()
    } else {
        fs::create_dir_all(store.join("objects"))?;
        let directory = store.join("generations");
        fs::create_dir_all(&directory)?;
        let stats = rustix::fs::statvfs(store)?;
        if stats.f_bavail.saturating_mul(stats.f_frsize) < plan.estimated_additional_bytes {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                format!(
                    "need at least {} additional bytes for this generation",
                    plan.estimated_additional_bytes
                ),
            ));
        }
        let generation = build_generation(store, std::mem::take(&mut plan.selected))?;
        let mut bytes = serde_json::to_vec(&generation).map_err(io::Error::other)?;
        bytes.push(b'\n');
        let digest = hex::encode(Sha256::digest(&bytes));
        store_file(&directory, &directory.join(&digest), &bytes)?;
        digest
    };
    let active = Active {
        current: Some(next),
        previous: plan.active.clone(),
    };
    let bytes = serde_json::to_vec(&active).map_err(io::Error::other)?;
    store_file(store, &store.join("active.json"), &bytes)?;
    Ok(plan)
}

/// Resolve a package executable and working directory from a single effective generation.
///
/// # Errors
/// Returns an error if the command is absent or the generation cannot be read.
pub fn resolve_command(store: &Path, base: u32, name: &str) -> io::Result<(PathBuf, PathBuf)> {
    for app in installed(store, base)? {
        if let Some(command) = app
            .entry_points
            .cli
            .iter()
            .find(|command| command.name == name)
        {
            if !is_digest(&app.release.sha256) {
                return Err(invalid("invalid digest in CLI registration"));
            }
            let root = store
                .join("objects")
                .join(app.release.sha256)
                .join("payload");
            return Ok((root.join(&command.executable), root));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("unknown installed command {name}"),
    ))
}

/// An installed Wayland entry resolved from the effective generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaylandApp {
    pub id: String,
    pub name: String,
    pub digest: String,
    pub executable: PathBuf,
    pub directory: PathBuf,
}

/// Read the system's active Hat Rack Wayland catalog.
///
/// # Errors
/// Returns errors reading the base API or generation state. A base with no
/// app API file has no Hat Rack integration.
pub fn system_wayland_apps() -> io::Result<Vec<WaylandApp>> {
    let base = match fs::read_to_string("/etc/hatos/app-api") {
        Ok(value) => value.trim().parse::<u32>().map_err(io::Error::other)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    wayland_apps(Path::new("/var/lib/hatos/rack"), base)
}

/// Resolve Wayland registrations from one effective app generation.
///
/// # Errors
/// Returns errors reading or validating generation metadata.
pub fn wayland_apps(store: &Path, base: u32) -> io::Result<Vec<WaylandApp>> {
    let mut apps = Vec::new();
    for installed in installed(store, base)? {
        let release = installed.release;
        if let Some(entry) = installed.entry_points.wayland {
            if !is_id(&release.id)
                || !is_digest(&release.sha256)
                || !crate::package::valid_path(&entry.executable)
                || release.id == "launcher"
                || hatos_apps::find(&release.id).is_some()
            {
                return Err(invalid("invalid installed Wayland registration"));
            }
            let directory = store.join("objects").join(&release.sha256).join("payload");
            apps.push(WaylandApp {
                id: release.id,
                name: entry.name,
                digest: release.sha256,
                executable: directory.join(entry.executable),
                directory,
            });
        }
    }
    Ok(apps)
}
