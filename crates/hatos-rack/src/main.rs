//! Hat Rack command line for independently delivered apps.

use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::{self, Read},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    time::{SystemTime, UNIX_EPOCH},
};

use hatos_rack::{Change, PublicKey, Source};
use serde::Deserialize;

const USAGE: &str = "usage: rack [--store PATH] [--trust FILE] [--base-api-file FILE]
    [--json] [--plan | --expect-plan FILE]
    import <bundle> | list | install <id>[@<version>] | upgrade [<id>]
    remove <id> | rollback [<generation>] | run <command> [<args>...]
    launch <id>
    search [<substring>] | info <id> | history | verify [<id>] | gc";
const STORE: &str = "/var/lib/hatos/rack";
const TRUST: &str = "/etc/local/rack/trust.json";
const BASE_API: &str = "/etc/hatos/app-api";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Trust {
    repository: String,
    #[serde(default)]
    ed25519_public_key: Option<String>,
    #[serde(default)]
    p256_public_key: Option<String>,
    not_before_unix: u64,
}

impl Trust {
    fn read(path: &Path) -> io::Result<Self> {
        let mut bytes = Vec::new();
        File::open(path)?.take(4097).read_to_end(&mut bytes)?;
        if bytes.len() > 4096 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "trust file exceeds 4096 bytes",
            ));
        }
        serde_json::from_slice(&bytes).map_err(io::Error::other)
    }

    /// The one publisher key the trust file names: an Ed25519 public key (32 bytes, hex) or a
    /// NIST P-256 SEC1 uncompressed point (65 bytes, hex, `04` prefix). Naming both or neither is
    /// an error.
    fn key(&self) -> io::Result<PublicKey> {
        let invalid =
            |message: &str| io::Error::new(io::ErrorKind::InvalidData, message.to_owned());
        match (&self.ed25519_public_key, &self.p256_public_key) {
            (Some(hex), None) => {
                let mut bytes = [0; 32];
                hex::decode_to_slice(hex, &mut bytes)
                    .map_err(|_| invalid("invalid Ed25519 key"))?;
                Ok(PublicKey::Ed25519(bytes))
            }
            (None, Some(hex)) => {
                let bytes = hex::decode(hex).map_err(|_| invalid("invalid P-256 public key"))?;
                PublicKey::p256(&bytes).map_err(|error| invalid(&error.to_string()))
            }
            _ => Err(invalid(
                "trust file must name exactly one public key: ed25519_public_key or p256_public_key",
            )),
        }
    }

    fn trusted_time(&self) -> Option<u64> {
        let seconds = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
        (self.not_before_unix > 0 && seconds >= self.not_before_unix).then_some(seconds)
    }
}

fn usage() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, USAGE)
}

fn require_end(args: &mut impl Iterator) -> io::Result<()> {
    if args.next().is_some() {
        Err(usage())
    } else {
        Ok(())
    }
}

struct Output<W> {
    writer: W,
    json: bool,
}

#[derive(serde::Serialize)]
struct JsonResult {
    schema_version: u32,
    result: serde_json::Value,
}

impl<W: io::Write> Output<W> {
    fn value(&mut self, value: &impl serde::Serialize) -> io::Result<()> {
        serde_json::to_writer_pretty(&mut self.writer, value).map_err(io::Error::other)?;
        writeln!(self.writer)
    }

    fn result(&mut self, result: serde_json::Value) -> io::Result<()> {
        self.value(&JsonResult {
            schema_version: 1,
            result,
        })
    }

    fn line(&mut self, args: std::fmt::Arguments<'_>) -> io::Result<()> {
        writeln!(self.writer, "{args}")
    }
}

fn import(
    store: &Path,
    trust: &Path,
    bundle: &Path,
    output: &mut Output<impl io::Write>,
) -> io::Result<()> {
    let trust = Trust::read(trust)?;
    let catalog = hatos_rack::import(
        store,
        &trust.repository,
        &trust.key()?,
        trust.trusted_time(),
        File::open(bundle)?,
    )?;
    if output.json {
        return output.result(serde_json::json!({
            "repository": catalog.repository,
            "revision": catalog.revision,
            "release_count": catalog.releases.len(),
        }));
    }
    output.line(format_args!(
        "Imported {} catalog revision {} ({} releases)",
        catalog.repository,
        catalog.revision,
        catalog.releases.len()
    ))
}

fn browse(
    store: &Path,
    trust_file: &Path,
    base: u32,
    command: &str,
    query: Option<&str>,
    output: &mut Output<impl io::Write>,
) -> io::Result<()> {
    let trust = Trust::read(trust_file)?;
    let source = Source {
        repository: &trust.repository,
        key: &trust.key()?,
        now: trust.trusted_time(),
    };
    let (catalog, _) = source.catalog(store)?;
    let query = query.unwrap_or_default();
    if command == "info" {
        let releases: Vec<_> = catalog.releases.iter().filter(|r| r.id == query).collect();
        if releases.is_empty() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "unknown app ID"));
        }
        let selected = hatos_rack::installed(store, base)?
            .into_iter()
            .find(|app| app.release.id == query);
        let package_date = selected
            .as_ref()
            .map(|app| hatos_rack::package_built(store, app))
            .transpose()?
            .flatten()
            .map(hatos_rack::civil_date);
        if output.json {
            return output.result(serde_json::json!({
                "repository": catalog.repository, "base_api": base, "selected": selected,
                "package_date": package_date, "releases": releases,
            }));
        }
        match &selected {
            Some(app) => output.line(format_args!(
                "installed: {}-r{}, package date {}",
                app.release.version,
                app.release.revision,
                package_date.as_deref().unwrap_or("not recorded")
            ))?,
            None => output.line(format_args!("installed: no"))?,
        }
        for release in releases {
            output.line(format_args!(
                "available: {}-r{} (base API {}-{})",
                release.version, release.revision, release.base_api.min, release.base_api.max
            ))?;
        }
        return Ok(());
    }
    let ids: std::collections::BTreeSet<_> = catalog
        .releases
        .iter()
        .filter(|r| r.id.contains(query) && (r.base_api.min..=r.base_api.max).contains(&base))
        .map(|r| &r.id)
        .collect();
    if output.json {
        return output.result(serde_json::json!({"base_api": base, "ids": ids}));
    }
    for id in ids {
        output.line(format_args!("{id}"))?;
    }
    Ok(())
}

enum TransactionMode {
    Apply,
    Plan,
    Expect(PathBuf),
}

struct Options {
    store: PathBuf,
    trust_file: PathBuf,
    base_api: PathBuf,
    mode: TransactionMode,
    json: bool,
}

impl Options {
    fn parse(args: &mut impl Iterator<Item = OsString>) -> io::Result<(Self, String)> {
        let mut options = Self {
            store: STORE.into(),
            trust_file: TRUST.into(),
            base_api: BASE_API.into(),
            mode: TransactionMode::Apply,
            json: false,
        };
        loop {
            let argument = args
                .next()
                .and_then(|value| value.into_string().ok())
                .ok_or_else(usage)?;
            match argument.as_str() {
                "--store" => options.store = args.next().ok_or_else(usage)?.into(),
                "--trust" => options.trust_file = args.next().ok_or_else(usage)?.into(),
                "--base-api-file" => options.base_api = args.next().ok_or_else(usage)?.into(),
                "--json" => options.json = true,
                "--plan" if matches!(options.mode, TransactionMode::Apply) => {
                    options.mode = TransactionMode::Plan;
                }
                "--expect-plan" if matches!(options.mode, TransactionMode::Apply) => {
                    options.mode = TransactionMode::Expect(args.next().ok_or_else(usage)?.into());
                }
                "--plan" | "--expect-plan" => return Err(usage()),
                _ => return Ok((options, argument)),
            }
        }
    }
}

fn list(store: &Path, base: u32, output: &mut Output<impl io::Write>) -> io::Result<()> {
    let (status, apps) = hatos_rack::installed_with_status(store, base)?;
    if output.json {
        return output.result(serde_json::json!({"selection": status, "apps": apps}));
    }
    if let Some(reason) = status.reason {
        let effective = status.effective.as_deref().unwrap_or("no optional apps");
        eprintln!("rack: {reason}. Using {effective}.");
    }
    for app in apps {
        output.line(format_args!(
            "{} {}-r{}",
            app.release.id, app.release.version, app.release.revision
        ))?;
    }
    Ok(())
}

fn verify(
    store: &Path,
    base: u32,
    id: Option<&str>,
    output: &mut Output<impl io::Write>,
) -> io::Result<()> {
    let verified = hatos_rack::verify(store, base, id)?;
    if output.json {
        return output.result(serde_json::json!({"verified": verified}));
    }
    for id in verified {
        output.line(format_args!("Verified {id}"))?;
    }
    Ok(())
}

fn launch(store: &Path, base: u32, id: &str) -> io::Result<()> {
    let store = store.canonicalize()?;
    let app = hatos_rack::wayland_apps(&store, base)?
        .into_iter()
        .find(|app| app.id == id)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "no installed Wayland app with that ID",
            )
        })?;
    let dirs = hatos_xdg::BaseDirs::from_env();
    let data = hatos_rack::prepare_app_data(&dirs.data_home, &app.id, app.data_schema)?;
    Err(Command::new(app.executable)
        .current_dir(app.directory)
        .env("HATOS_APP_DATA_DIR", data)
        .exec())
}

fn run(args: impl IntoIterator<Item = OsString>, writer: impl io::Write) -> io::Result<()> {
    let mut args = args.into_iter();
    let (
        Options {
            store,
            trust_file,
            base_api,
            mode,
            json,
        },
        command,
    ) = Options::parse(&mut args)?;
    let mut output = Output { writer, json };
    let plan_only = matches!(mode, TransactionMode::Plan);
    if matches!(mode, TransactionMode::Expect(_))
        && !matches!(
            command.as_str(),
            "install" | "upgrade" | "remove" | "rollback"
        )
    {
        return Err(usage());
    }
    match command.as_str() {
        "--help" | "-h" => return output.line(format_args!("{USAGE}")),
        "gc" => {
            require_end(&mut args)?;
            let paths = hatos_rack::gc(&store, plan_only)?;
            return if json {
                output.result(serde_json::json!({"plan_only": plan_only, "paths": paths}))
            } else {
                output.value(&paths)
            };
        }
        "import" if !plan_only => {
            let bundle = args.next().ok_or_else(usage)?;
            require_end(&mut args)?;
            return import(&store, &trust_file, Path::new(&bundle), &mut output);
        }
        "install" | "upgrade" | "remove" | "rollback" => {}
        "run" | "launch" if !json && !plan_only => {}
        "list" | "search" | "info" | "history" | "verify" if !plan_only => {}
        _ => return Err(usage()),
    }
    let base = fs::read_to_string(base_api)?
        .trim()
        .parse::<u32>()
        .map_err(io::Error::other)?;
    if command == "list" {
        require_end(&mut args)?;
        return list(&store, base, &mut output);
    }
    if command == "history" {
        require_end(&mut args)?;
        return output.value(&hatos_rack::history(&store, base)?);
    }
    let operand = args
        .next()
        .map(|arg| arg.into_string().map_err(|_| usage()))
        .transpose()?;
    if command == "run" {
        let store = store.canonicalize()?;
        let app = hatos_rack::resolve_command(&store, base, operand.as_deref().ok_or_else(usage)?)?;
        let dirs = hatos_xdg::BaseDirs::from_env();
        let data = hatos_rack::prepare_app_data(&dirs.data_home, &app.id, app.data_schema)?;
        return Err(Command::new(app.executable)
            .env("HATOS_APP_DATA_DIR", data)
            .args(args)
            .exec());
    }
    require_end(&mut args)?;
    if command == "launch" {
        return launch(&store, base, operand.as_deref().ok_or_else(usage)?);
    }
    if command == "verify" {
        return verify(&store, base, operand.as_deref(), &mut output);
    }
    if matches!(command.as_str(), "search" | "info") {
        if command == "info" && operand.is_none() {
            return Err(usage());
        }
        return browse(
            &store,
            &trust_file,
            base,
            &command,
            operand.as_deref(),
            &mut output,
        );
    }
    let change = match command.as_str() {
        "install" => Change::Install(operand.as_deref().ok_or_else(usage)?),
        "upgrade" => Change::Upgrade(operand.as_deref()),
        "remove" => Change::Remove(operand.as_deref().ok_or_else(usage)?),
        "rollback" => Change::Rollback(operand.as_deref()),
        _ => return Err(usage()),
    };
    transact(&store, &trust_file, base, mode, change, &mut output)
}

fn transact(
    store: &Path,
    trust_file: &Path,
    base: u32,
    mode: TransactionMode,
    change: Change<'_>,
    output: &mut Output<impl io::Write>,
) -> io::Result<()> {
    let trust = if matches!(change, Change::Install(_) | Change::Upgrade(_)) {
        Some(Trust::read(trust_file)?)
    } else {
        None
    };
    let key = trust.as_ref().map(Trust::key).transpose()?;
    let source = trust.as_ref().zip(key.as_ref()).map(|(trust, key)| Source {
        repository: &trust.repository,
        key,
        now: trust.trusted_time(),
    });
    let result = match mode {
        TransactionMode::Plan => hatos_rack::plan(store, source.as_ref(), base, change)?,
        TransactionMode::Apply => hatos_rack::apply(store, source.as_ref(), base, change)?,
        TransactionMode::Expect(path) => {
            let limit = 64 * 1024 * 1024;
            let mut bytes = Vec::new();
            File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "plan exceeds 64 MiB",
                ));
            }
            let expected = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
            hatos_rack::apply_checked(store, source.as_ref(), base, change, Some(&expected))?
        }
    };
    output.value(&result)
}

fn main() -> ExitCode {
    match run(env::args_os().skip(1), io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("rack: {error}");
            match error.kind() {
                io::ErrorKind::InvalidInput => ExitCode::from(2),
                io::ErrorKind::WouldBlock => ExitCode::from(3),
                _ => ExitCode::FAILURE,
            }
        }
    }
}
