//! Installation state and publication of complete application generations.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions, Permissions},
    io::{self, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    EntryPoints, Release,
    catalog::{PublicKey, accepted_catalog, is_digest, is_id},
    desktop, extract,
    package::valid_path,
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
    pub key: &'a PublicKey,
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
    base_api: u32,
    active: Option<String>,
    catalog: Option<String>,
    changes: BTreeMap<String, Delta>,
    retained_generation: Option<String>,
    download_bytes: u64,
    estimated_additional_bytes: u64,
    #[serde(skip)]
    selected: BTreeMap<String, Selection>,
    rollback: Option<String>,
}

#[derive(Debug, Serialize)]
struct Delta {
    previous: Option<Release>,
    selected: Option<Release>,
    pinned_version: Option<String>,
}

fn read_state(path: &Path) -> io::Result<Option<Vec<u8>>> {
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
    Ok(Some(bytes))
}

fn read_optional<T: for<'a> Deserialize<'a>>(path: &Path) -> io::Result<Option<T>> {
    read_state(path)?
        .map(|bytes| {
            serde_json::from_slice(&bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        })
        .transpose()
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
    let bytes = read_state(&store.join("generations").join(id))?
        .ok_or_else(|| invalid("missing generation"))?;
    if hex::encode(Sha256::digest(&bytes)) != id {
        return Err(invalid("generation differs from its content digest"));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::other)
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

#[derive(Debug, Serialize)]
pub struct GenerationStatus {
    pub requested: Option<String>,
    pub previous: Option<String>,
    pub effective: Option<String>,
    pub reason: Option<String>,
}

fn usable(store: &Path, id: Option<&str>, base_api: u32) -> io::Result<Generation> {
    let record = generation(store, id)?;
    if !eligible(&record, base_api) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("generation is incompatible with base app API {base_api}"),
        ));
    }
    Ok(record)
}

fn effective(store: &Path, base_api: u32) -> io::Result<(GenerationStatus, Generation)> {
    let active = match active(store) {
        Ok(active) => active,
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            return Ok((
                GenerationStatus {
                    requested: None,
                    previous: None,
                    effective: None,
                    reason: Some(format!("active record is invalid: {error}")),
                },
                Generation::default(),
            ));
        }
        Err(error) => return Err(error),
    };
    let mut status = GenerationStatus {
        requested: active.current,
        previous: active.previous,
        effective: None,
        reason: None,
    };
    match usable(store, status.requested.as_deref(), base_api) {
        Ok(record) => {
            status.effective.clone_from(&status.requested);
            return Ok((status, record));
        }
        Err(error) => status.reason = Some(format!("active generation unavailable: {error}")),
    }
    if let Some(id) = status.previous.as_deref() {
        match usable(store, Some(id), base_api) {
            Ok(record) => {
                status.effective.clone_from(&status.previous);
                return Ok((status, record));
            }
            Err(error) => {
                if let Some(reason) = &mut status.reason {
                    use std::fmt::Write as _;
                    let _ = write!(reason, "; previous generation unavailable: {error}");
                }
            }
        }
    }
    Ok((status, Generation::default()))
}

/// Read the effective selection together with any fallback reason.
///
/// # Errors
/// Returns an error when the active record cannot be opened or read.
pub fn installed_with_status(
    store: &Path,
    base_api: u32,
) -> io::Result<(GenerationStatus, Vec<Installed>)> {
    let (status, generation) = effective(store, base_api)?;
    Ok((status, generation.apps.into_values().collect()))
}

/// Return the effective app set for the current base API.
///
/// # Errors
/// Returns an error when the active record cannot be opened or read.
pub fn installed(store: &Path, base_api: u32) -> io::Result<Vec<Installed>> {
    installed_with_status(store, base_api).map(|(_, apps)| apps)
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
    compatible: Option<bool>,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct History {
    schema_version: u32,
    selection: GenerationStatus,
    generations: Vec<RetainedGeneration>,
}

/// List the generation IDs available for explicit rollback.
///
/// # Errors
/// Returns errors reading the generation directory or a generation record.
pub fn history(store: &Path, base_api: u32) -> io::Result<History> {
    let (selection, _) = effective(store, base_api)?;
    let mut retained = Vec::new();
    for id in retained_generation_ids(store)? {
        let (compatible, error) = match generation(store, Some(&id)) {
            Ok(record) => (Some(eligible(&record, base_api)), None),
            Err(error) => (None, Some(error.to_string())),
        };
        retained.push(RetainedGeneration {
            active: selection.requested.as_deref() == Some(&id),
            previous: selection.previous.as_deref() == Some(&id),
            compatible,
            error,
            id,
        });
    }
    Ok(History {
        schema_version: 1,
        selection,
        generations: retained,
    })
}

pub(crate) fn rack_directory(path: &Path) -> io::Result<Option<fs::ReadDir>> {
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => fs::read_dir(path).map(Some),
        Ok(_) => Err(invalid("expected a Rack store directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn retained_generation_ids(store: &Path) -> io::Result<BTreeSet<String>> {
    let directory = store.join("generations");
    let mut retained = BTreeSet::new();
    let Some(entries) = rack_directory(&directory)? else {
        return Ok(retained);
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().filter(|id| is_digest(id)) else {
            continue;
        };
        if !entry.file_type()?.is_file() {
            return Err(invalid("expected a regular generation record"));
        }
        retained.insert(id.to_owned());
    }
    Ok(retained)
}

/// Collect abandoned staging directories and extracted payloads without a generation reference.
///
/// Every retained generation and archive referenced by a catalog remains available.
///
/// # Errors
/// Returns an error if the store cannot be locked, read, or safely cleaned.
pub fn gc(store: &Path, plan_only: bool) -> io::Result<Vec<PathBuf>> {
    let root = match store.symlink_metadata() {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    if !root.is_dir() {
        return Err(invalid("expected a Rack store directory"));
    }
    let _lock = if plan_only {
        let lock = match File::open(store.join("writer.lock")) {
            Ok(lock) => lock,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        lock.lock_shared()?;
        lock
    } else {
        writer_lock(store)?
    };
    let active = active(store)?;
    let retained = retained_generation_ids(store)?;
    if active
        .current
        .iter()
        .chain(&active.previous)
        .any(|id| !retained.contains(id))
    {
        return Err(invalid("active or previous generation is missing"));
    }
    let mut referenced = BTreeSet::new();
    for id in retained {
        let record = generation(store, Some(&id))?;
        referenced.extend(record.apps.into_values().map(|app| app.release.sha256));
    }
    let catalog = crate::catalog::catalog_references(store)?;
    let mut candidates = Vec::new();
    for area in ["archives", "objects"] {
        let directory = store.join(area);
        let Some(entries) = rack_directory(&directory)? else {
            continue;
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let staging = name.strip_prefix(".tmp").is_some_and(|suffix| {
                suffix.len() == 6 && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
            });
            let kind = entry.file_type()?;
            let orphan = is_digest(name) && !referenced.contains(name);
            let abandoned = (staging || (orphan && area == "objects")) && kind.is_dir();
            let obsolete =
                orphan && area == "archives" && kind.is_file() && !catalog.contains(name);
            if abandoned || obsolete {
                candidates.push((Path::new(area).join(name), kind.is_dir()));
            }
        }
    }
    candidates.sort();
    if !plan_only {
        for (relative, is_dir) in &candidates {
            let path = store.join(relative);
            if *is_dir {
                fs::remove_dir_all(&path)?;
            } else {
                fs::remove_file(&path)?;
            }
            if let Some(parent) = path.parent() {
                File::open(parent)?.sync_all()?;
            }
        }
    }
    Ok(candidates.into_iter().map(|(path, _)| path).collect())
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
    let active = match active(store) {
        Ok(active) => active,
        Err(error)
            if error.kind() == io::ErrorKind::InvalidData
                && matches!(change, Change::Rollback(Some(_))) =>
        {
            Active::default()
        }
        Err(error) => return Err(error),
    };
    let (current, retained_generation) = match generation(store, active.current.as_deref()) {
        Ok(current) => (current, active.current.clone()),
        Err(_) if matches!(change, Change::Rollback(_)) => (Generation::default(), None),
        Err(error) => return Err(error),
    };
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
            let target = usable(store, Some(id), base)?;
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
        base_api: base,
        active: active.current.clone(),
        catalog,
        changes,
        retained_generation,
        download_bytes: 0,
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
    // HATOS (#442, T065): state files hold no secrets, and `rack launch` and `rack run` run as the
    // desktop user, who must read `active.json` and the generation record. A temporary file is 0600.
    staged
        .as_file()
        .set_permissions(Permissions::from_mode(0o644))?;
    staged.as_file().sync_all()?;
    staged.persist(destination).map_err(io::Error::other)?;
    File::open(directory)?.sync_all()
}

/// The desktop entries a package ships in `share/applications`, read before anything is written.
/// A package's desktop entry: its file name and contents.
type DesktopFile = (String, Vec<u8>);

fn package_desktop_files(payload: &Path) -> io::Result<Option<Vec<DesktopFile>>> {
    let share = payload.join("share");
    let applications = share.join("applications");
    let Some(metadata) = symlink_entry(&share)? else {
        return Ok(None);
    };
    if !metadata.is_dir() {
        return Err(invalid("package share directory is not a directory"));
    }
    let Some(metadata) = symlink_entry(&applications)? else {
        return Ok(None);
    };
    if !metadata.is_dir() {
        return Err(invalid("package share/applications is not a directory"));
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(&applications)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| invalid("desktop entry name is not UTF-8"))?;
        if !name.ends_with(".desktop") {
            continue;
        }
        if !valid_path(&name) || name.contains('/') {
            return Err(invalid("invalid desktop entry name"));
        }
        if !entry.file_type()?.is_file() {
            return Err(invalid("desktop entry is not a regular file"));
        }
        let mut bytes = Vec::new();
        File::open(entry.path())?
            .take(desktop::ENTRY_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > desktop::ENTRY_LIMIT {
            return Err(invalid("desktop entry exceeds 64 KiB"));
        }
        files.push((name, bytes));
    }
    files.sort();
    Ok((!files.is_empty()).then_some(files))
}

/// Metadata of a path without following a symbolic link. `None` when the path is absent.
fn symlink_entry(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Create `path` inside `parent` as a real directory, or accept one that is already there.
fn real_directory(parent: &Path, path: &Path) -> io::Result<()> {
    match symlink_entry(path)? {
        Some(metadata) if metadata.is_dir() => Ok(()),
        Some(_) => Err(invalid(
            "the desktop entry directory is not a real directory",
        )),
        None => {
            fs::create_dir(path)?;
            File::open(parent)?.sync_all()
        }
    }
}

/// Write one entry atomically: stage it beside the target, make it world-readable, rename it.
/// A symbolic link at the target is replaced, not followed.
fn write_entry(directory: &Path, name: &str, contents: &str) -> io::Result<()> {
    let target = directory.join(name);
    match symlink_entry(&target)? {
        Some(metadata) if metadata.is_file() && fs::read(&target)? == contents.as_bytes() => {
            return Ok(());
        }
        Some(metadata) if metadata.is_dir() => {
            return Err(invalid("a directory is in the way of a desktop entry"));
        }
        _ => {}
    }
    let mut staged = tempfile::NamedTempFile::new_in(directory)?;
    staged.write_all(contents.as_bytes())?;
    staged
        .as_file()
        .set_permissions(Permissions::from_mode(0o644))?;
    staged.as_file().sync_all()?;
    staged.persist(&target).map_err(io::Error::other)?;
    Ok(())
}

/// Publish the desktop entries of `generation` under `<store>/share/applications` and withdraw
/// any entry the generation does not contain. Every package file is checked before the first write.
fn publish(store: &Path, generation: &Generation) -> io::Result<()> {
    let mut wanted = BTreeMap::new();
    for (id, app) in &generation.apps {
        let payload = store
            .join("objects")
            .join(&app.release.sha256)
            .join("payload");
        let Some(files) = package_desktop_files(&payload)? else {
            continue;
        };
        if app.entry_points.wayland.is_none() {
            return Err(invalid(
                "package ships a desktop entry but has no Wayland entry",
            ));
        }
        for (name, bytes) in files {
            let rendered = desktop::render(id, &bytes, &payload)?;
            if let Some(icon) = &rendered.icon {
                match symlink_entry(icon)? {
                    Some(metadata) if metadata.is_file() => {}
                    _ => return Err(invalid("desktop icon is not a file in the package")),
                }
            }
            if wanted.insert(name, rendered.contents).is_some() {
                return Err(invalid("two packages publish the same desktop entry name"));
            }
        }
    }

    let share = store.join("share");
    let applications = share.join("applications");
    if wanted.is_empty() && symlink_entry(&share)?.is_none() {
        return Ok(());
    }
    real_directory(store, &share)?;
    real_directory(&share, &applications)?;
    for (name, contents) in &wanted {
        write_entry(&applications, name, contents)?;
    }
    for entry in fs::read_dir(&applications)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if wanted.contains_key(name.as_ref())
            || !(name.ends_with(".desktop") || name.starts_with(".tmp"))
        {
            continue;
        }
        if entry.file_type()?.is_dir() {
            return Err(invalid("a directory is in the desktop entry directory"));
        }
        // Removing a symbolic link removes the link, never its target.
        fs::remove_file(entry.path())?;
    }
    File::open(&applications)?.sync_all()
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
    apply_checked(store, source, base, change, None)
}

/// Apply a transaction only if its freshly resolved plan matches the expected JSON.
///
/// # Errors
/// Returns `WouldBlock` if the expected plan is stale. Other errors are the same as for [apply].
pub fn apply_checked(
    store: &Path,
    source: Option<&Source<'_>>,
    base: u32,
    change: Change<'_>,
    expected: Option<&serde_json::Value>,
) -> io::Result<Plan> {
    fs::create_dir_all(store)?;
    let _lock = writer_lock(store)?;
    let mut plan = make_plan(store, source, base, change)?;
    if let Some(expected) = expected
        && &serde_json::to_value(&plan).map_err(io::Error::other)? != expected
    {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "transaction plan changed; run rack --plan again",
        ));
    }
    if plan.changes.is_empty()
        && plan
            .rollback
            .as_ref()
            .is_none_or(|id| Some(id) == plan.active.as_ref())
    {
        return Ok(plan);
    }
    let (next, record) = if let Some(id) = &plan.rollback {
        (id.clone(), generation(store, Some(id))?)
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
        let record = build_generation(store, std::mem::take(&mut plan.selected))?;
        let mut bytes = serde_json::to_vec(&record).map_err(io::Error::other)?;
        bytes.push(b'\n');
        let digest = hex::encode(Sha256::digest(&bytes));
        store_file(&directory, &directory.join(&digest), &bytes)?;
        (digest, record)
    };
    // Entries are published before the active record moves, so a refused package leaves the
    // previous generation and its entries in place.
    if let Err(error) = publish(store, &record) {
        if let Ok(previous) = generation(store, plan.active.as_deref()) {
            let _ = publish(store, &previous);
        }
        return Err(error);
    }
    let active = Active {
        current: Some(next),
        previous: plan.retained_generation.clone(),
    };
    let bytes = serde_json::to_vec(&active).map_err(io::Error::other)?;
    store_file(store, &store.join("active.json"), &bytes)?;
    Ok(plan)
}

fn writer_lock(store: &Path) -> io::Result<File> {
    lock_file(&store.join("writer.lock"))
}

fn lock_file(path: &Path) -> io::Result<File> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    lock.lock()?;
    Ok(lock)
}

/// Reserve the app's data schema and return its persistent data directory.
///
/// # Errors
/// Returns an error when the stored schema is newer, invalid, or cannot be updated.
pub fn prepare_app_data(
    data_home: &Path,
    id: &str,
    schema: Option<std::num::NonZeroU32>,
) -> io::Result<PathBuf> {
    if !is_id(id) || !data_home.is_absolute() {
        return Err(invalid("invalid app identity or data directory"));
    }
    let root = data_home.join("hatos/rack/apps").join(id);
    fs::create_dir_all(&root)?;
    let _lock = lock_file(&root.join(".rack-data.lock"))?;
    let path = root.join(".rack-data-schema");
    let schema = schema.map_or(1, std::num::NonZeroU32::get);
    let existing =
        read_optional::<std::num::NonZeroU32>(&path)?.map_or(0, std::num::NonZeroU32::get);
    if existing > schema {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{id} data requires schema {existing}, but this release supports {schema}"),
        ));
    }
    if existing < schema {
        store_file(&root, &path, format!("{schema}\n").as_bytes())?;
        for ancestor in root.ancestors().skip(1) {
            File::open(ancestor)?.sync_all()?;
        }
    }
    Ok(root)
}

/// A CLI entry resolved from the effective generation.
#[derive(Debug)]
pub struct CliApp {
    pub id: String,
    pub data_schema: Option<std::num::NonZeroU32>,
    pub executable: PathBuf,
}

/// Resolve a package executable from a single effective generation.
///
/// # Errors
/// Returns an error if the command is absent or the generation cannot be read.
pub fn resolve_command(store: &Path, base: u32, name: &str) -> io::Result<CliApp> {
    for app in installed(store, base)? {
        if let Some(command) = app
            .entry_points
            .cli
            .iter()
            .find(|command| command.name == name)
        {
            if !is_digest(&app.release.sha256)
                || !is_id(&app.release.id)
                || !crate::package::valid_path(&command.executable)
            {
                return Err(invalid("invalid installed CLI registration"));
            }
            let root = store
                .join("objects")
                .join(app.release.sha256)
                .join("payload");
            return Ok(CliApp {
                id: app.release.id,
                data_schema: app.release.data_schema,
                executable: root.join(&command.executable),
            });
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
    pub data_schema: Option<std::num::NonZeroU32>,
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
                data_schema: release.data_schema,
            });
        }
    }
    Ok(apps)
}

/// The publication date recorded in an installed package's origin (`origin.built`, Unix seconds).
///
/// # Errors
/// Returns an error when the installed manifest cannot be read.
pub fn package_built(store: &Path, app: &Installed) -> io::Result<Option<u64>> {
    #[derive(Deserialize)]
    struct Built {
        built: Option<u64>,
    }
    #[derive(Deserialize)]
    struct Recorded {
        origin: Option<Built>,
    }
    let digest = &app.release.sha256;
    if !is_digest(digest) {
        return Err(invalid("invalid installed package digest"));
    }
    let bytes = read_state(&store.join("objects").join(digest).join("manifest.json"))?
        .ok_or_else(|| invalid("installed manifest is missing"))?;
    let recorded: Recorded = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    Ok(recorded.origin.and_then(|origin| origin.built))
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{self, Cursor},
        os::unix::fs::{PermissionsExt, symlink},
        path::{Path, PathBuf},
    };

    use ed25519_dalek::SigningKey;
    use tempfile::TempDir;

    use super::{Change, Installed, Source, apply, installed, package_built, prepare_app_data};
    use crate::{PublicKey, import, support::Fixture};

    const ICON: &str = "share/icons/hicolor/256x256/apps/sample.png";
    const DESKTOP: &str = "[Desktop Entry]\nType=Application\nName=Sample Browser\nComment=Test\n\
        Categories=Network;\nIcon=share/icons/hicolor/256x256/apps/sample.png\n";

    struct Lab {
        dir: TempDir,
        store: PathBuf,
        key: SigningKey,
        public: PublicKey,
    }

    impl Lab {
        fn new() -> io::Result<Self> {
            let dir = tempfile::tempdir()?;
            let store = dir.path().join("store");
            let key = SigningKey::from_bytes(&[7; 32]);
            let public = PublicKey::Ed25519(key.verifying_key().to_bytes());
            Ok(Self {
                dir,
                store,
                key,
                public,
            })
        }

        fn import(&self, fixture: &Fixture<'_>) -> io::Result<()> {
            import(
                &self.store,
                "test",
                &self.public,
                Some(500),
                Cursor::new(fixture.bundle(&self.key)),
            )
            .map(drop)
        }

        fn apply(&self, change: Change<'_>) -> io::Result<()> {
            let source = Source {
                repository: "test",
                key: &self.public,
                now: Some(500),
            };
            apply(&self.store, Some(&source), 1, change).map(drop)
        }

        fn share(&self) -> PathBuf {
            self.store.join("share/applications")
        }

        fn entry(&self) -> Option<String> {
            fs::read_to_string(self.share().join("sample.desktop")).ok()
        }

        fn installed(&self) -> io::Result<Vec<Installed>> {
            installed(&self.store, 1)
        }

        fn payload(&self, app: &Installed) -> PathBuf {
            self.store
                .join("objects")
                .join(&app.release.sha256)
                .join("payload")
        }
    }

    /// A release of `sample` at `version`. The icon bytes change with the version, so each
    /// release has its own payload.
    fn app<'a>(revision: u64, version: &'a str, desktop: Option<&str>) -> Fixture<'a> {
        let mut files = vec![(
            ICON.to_owned(),
            0o644,
            format!("icon {version}").into_bytes(),
        )];
        if let Some(desktop) = desktop {
            files.push((
                "share/applications/sample.desktop".to_owned(),
                0o644,
                desktop.as_bytes().to_vec(),
            ));
        }
        Fixture {
            id: "sample",
            version,
            revision,
            max_base: 1,
            wayland: true,
            files,
            extra: serde_json::json!({}),
        }
    }

    fn names(directory: &Path) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(directory)? {
            names.push(entry?.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        Ok(names)
    }

    #[test]
    fn install_publishes_a_0644_entry_with_rack_launch_and_an_absolute_icon() -> io::Result<()> {
        let lab = Lab::new()?;
        lab.import(&app(1, "1.0.0", Some(DESKTOP)))?;
        lab.apply(Change::Install("sample"))?;
        let entry = lab.entry().expect("the entry is published");
        let mode = fs::metadata(lab.share().join("sample.desktop"))?
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o777,
            0o644,
            "the desktop session runs as another user"
        );
        // The desktop user also reads the active pointer and the generation record to resolve the app.
        let active = fs::metadata(lab.store.join("active.json"))?;
        assert_eq!(active.permissions().mode() & 0o777, 0o644);
        for generation in fs::read_dir(lab.store.join("generations"))? {
            let mode = generation?.metadata()?.permissions().mode();
            assert_eq!(mode & 0o777, 0o644, "generation records are world-readable");
        }
        let app = &lab.installed()?[0];
        let icon = lab.payload(app).join(ICON);
        assert!(entry.contains("Name=Sample Browser\n"), "{entry}");
        assert!(entry.contains("Exec=/bin/rack launch sample\n"), "{entry}");
        assert!(
            entry.contains(&format!("Icon={}\n", icon.display())),
            "{entry}"
        );
        assert_eq!(
            names(&lab.share())?,
            ["sample.desktop"],
            "no temporary file is left"
        );
        Ok(())
    }

    #[test]
    fn upgrade_rewrites_the_entry_to_the_new_payload() -> io::Result<()> {
        let lab = Lab::new()?;
        lab.import(&app(1, "1.0.0", Some(DESKTOP)))?;
        lab.apply(Change::Install("sample"))?;
        let old = lab.payload(&lab.installed()?[0]);
        lab.import(&app(2, "1.1.0", Some(DESKTOP)))?;
        lab.apply(Change::Upgrade(None))?;
        let new = lab.payload(&lab.installed()?[0]);
        assert_ne!(old, new);
        let entry = lab.entry().expect("the entry is published");
        assert!(entry.contains(&format!("Icon={}\n", new.join(ICON).display())));
        assert!(!entry.contains(&old.display().to_string()));
        Ok(())
    }

    #[test]
    fn remove_withdraws_the_entry_and_keeps_the_user_data_and_profile() -> io::Result<()> {
        let lab = Lab::new()?;
        lab.import(&app(1, "1.0.0", Some(DESKTOP)))?;
        lab.apply(Change::Install("sample"))?;
        let data_home = lab.dir.path().join("data");
        let data = prepare_app_data(&data_home, "sample", None)?;
        fs::write(data.join("saved"), b"user data")?;
        let profile = lab.dir.path().join("home/.mozilla/firefox/profile");
        fs::create_dir_all(&profile)?;
        fs::write(profile.join("prefs.js"), b"user prefs")?;

        lab.apply(Change::Remove("sample"))?;

        assert!(lab.entry().is_none(), "removal withdraws the entry");
        assert_eq!(fs::read(data.join("saved"))?, b"user data");
        assert_eq!(fs::read(profile.join("prefs.js"))?, b"user prefs");
        Ok(())
    }

    #[test]
    fn rollback_withdraws_an_entry_the_previous_generation_did_not_have() -> io::Result<()> {
        let lab = Lab::new()?;
        lab.import(&app(1, "1.0.0", None))?;
        lab.apply(Change::Install("sample"))?;
        assert!(lab.entry().is_none());
        lab.import(&app(2, "1.1.0", Some(DESKTOP)))?;
        lab.apply(Change::Upgrade(None))?;
        assert!(lab.entry().is_some());
        lab.apply(Change::Rollback(None))?;
        assert!(
            lab.entry().is_none(),
            "rollback restores the earlier set of entries"
        );
        Ok(())
    }

    #[test]
    fn a_refused_entry_leaves_the_previous_generation_and_its_entry_in_place() -> io::Result<()> {
        let lab = Lab::new()?;
        lab.import(&app(1, "1.0.0", Some(DESKTOP)))?;
        lab.apply(Change::Install("sample"))?;
        let before_entry = lab.entry();
        let before_active = fs::read(lab.store.join("active.json"))?;
        let variants = [
            "Exec=../../../bin/sh\n",
            "Icon=../../../../etc/passwd\n",
            "Icon=/etc/passwd\n",
            "Icon=share/icons/hicolor/256x256/apps/missing.png\n",
        ];
        for (index, icon_line) in variants.iter().enumerate() {
            let desktop = format!("[Desktop Entry]\nType=Application\nName=Evil\n{icon_line}");
            let revision = 2 + u64::try_from(index).expect("index");
            let version = format!("1.{}.0", index + 1);
            lab.import(&app(revision, &version, Some(&desktop)))?;
            let error = lab
                .apply(Change::Upgrade(None))
                .expect_err("the entry is refused");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{icon_line}");
            assert_eq!(fs::read(lab.store.join("active.json"))?, before_active);
            assert_eq!(lab.entry(), before_entry, "{icon_line} changed the entry");
            assert_eq!(lab.installed()?[0].release.version, "1.0.0");
        }
        Ok(())
    }

    #[test]
    fn a_publish_directory_that_is_a_symlink_is_not_followed() -> io::Result<()> {
        let lab = Lab::new()?;
        lab.import(&app(1, "1.0.0", Some(DESKTOP)))?;
        let outside = lab.dir.path().join("outside");
        fs::create_dir(&outside)?;
        fs::create_dir_all(&lab.store)?;
        symlink(&outside, lab.store.join("share"))?;

        let error = lab
            .apply(Change::Install("sample"))
            .expect_err("a symlinked share directory is refused");

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(
            names(&outside)?.is_empty(),
            "nothing was written through the link"
        );
        assert!(!lab.store.join("active.json").exists());
        Ok(())
    }

    #[test]
    fn a_desktop_file_needs_a_wayland_entry() -> io::Result<()> {
        let lab = Lab::new()?;
        let mut fixture = app(1, "1.0.0", Some(DESKTOP));
        fixture.wayland = false;
        lab.import(&fixture)?;
        let error = lab
            .apply(Change::Install("sample"))
            .expect_err("a launcher entry for an app with no Wayland entry is refused");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        Ok(())
    }

    #[test]
    fn two_packages_cannot_publish_the_same_file_name() -> io::Result<()> {
        let lab = Lab::new()?;
        lab.import(&app(1, "1.0.0", Some(DESKTOP)))?;
        lab.apply(Change::Install("sample"))?;
        let other = Fixture {
            id: "other",
            version: "1.0.0",
            revision: 2,
            max_base: 1,
            wayland: true,
            files: vec![
                (
                    "share/applications/sample.desktop".to_owned(),
                    0o644,
                    DESKTOP.as_bytes().to_vec(),
                ),
                (ICON.to_owned(), 0o644, b"other icon".to_vec()),
            ],
            extra: serde_json::json!({}),
        };
        lab.import(&other)?;
        let error = lab
            .apply(Change::Install("other"))
            .expect_err("a second package cannot take the same entry name");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(
            lab.entry()
                .is_some_and(|entry| entry.contains("Sample Browser"))
        );
        Ok(())
    }

    #[test]
    fn package_date_is_the_origin_build_date_recorded_in_the_installed_manifest() -> io::Result<()>
    {
        let lab = Lab::new()?;
        let mut dated = app(1, "1.0.0", None);
        dated.files.push((
            "share/licenses/packages.spdx".to_owned(),
            0o644,
            b"MIT\n".to_vec(),
        ));
        dated.extra = serde_json::json!({
            "license_files": ["share/licenses/packages.spdx"],
            "origin": {"kind": "third-party", "name": "Upstream", "version": "1.0",
                "source": "upstream archive", "built": 1_767_225_600_u64},
        });
        lab.import(&dated)?;
        lab.apply(Change::Install("sample"))?;
        let installed_app = &lab.installed()?[0];
        assert_eq!(
            package_built(&lab.store, installed_app)?,
            Some(1_767_225_600)
        );

        let undated = app(2, "1.1.0", None);
        lab.import(&undated)?;
        lab.apply(Change::Upgrade(None))?;
        assert_eq!(package_built(&lab.store, &lab.installed()?[0])?, None);
        Ok(())
    }
}
