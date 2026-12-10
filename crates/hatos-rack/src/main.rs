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

use hatos_rack::{Change, Source};
use serde::Deserialize;

const USAGE: &str = "usage: rack [--store PATH] [--trust FILE] [--base-api-file FILE]
    [--plan | --expect-plan FILE]
    import <bundle> | list | install <id>[@<version>] | upgrade [<id>]
    remove <id> | rollback [<generation>] | run <command> [<args>...]
    search [<substring>] | info <id> | history | verify [<id>] | gc";
const STORE: &str = "/var/lib/hatos/rack";
const TRUST: &str = "/etc/local/rack/trust.json";
const BASE_API: &str = "/etc/hatos/app-api";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Trust {
    repository: String,
    ed25519_public_key: String,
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

    fn key(&self) -> io::Result<[u8; 32]> {
        let mut bytes = [0; 32];
        hex::decode_to_slice(&self.ed25519_public_key, &mut bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid Ed25519 key"))?;
        Ok(bytes)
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

fn import(
    store: &Path,
    trust: &Path,
    bundle: &Path,
    output: &mut impl io::Write,
) -> io::Result<()> {
    let trust = Trust::read(trust)?;
    let catalog = hatos_rack::import(
        store,
        &trust.repository,
        &trust.key()?,
        trust.trusted_time(),
        File::open(bundle)?,
    )?;
    writeln!(
        output,
        "Imported {} catalog revision {} ({} releases)",
        catalog.repository,
        catalog.revision,
        catalog.releases.len()
    )
}

fn browse(
    store: &Path,
    trust_file: &Path,
    base: u32,
    command: &str,
    query: Option<&str>,
    mut output: impl io::Write,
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
        serde_json::to_writer_pretty(&mut output, &releases).map_err(io::Error::other)?;
        return writeln!(output);
    }
    let ids: std::collections::BTreeSet<_> = catalog
        .releases
        .iter()
        .filter(|r| r.id.contains(query) && (r.base_api.min..=r.base_api.max).contains(&base))
        .map(|r| &r.id)
        .collect();
    for id in ids {
        writeln!(output, "{id}")?;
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
}

impl Options {
    fn parse(args: &mut impl Iterator<Item = OsString>) -> io::Result<(Self, String)> {
        let mut options = Self {
            store: STORE.into(),
            trust_file: TRUST.into(),
            base_api: BASE_API.into(),
            mode: TransactionMode::Apply,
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

fn run(args: impl IntoIterator<Item = OsString>, mut output: impl io::Write) -> io::Result<()> {
    let mut args = args.into_iter();
    let (
        Options {
            store,
            trust_file,
            base_api,
            mode,
        },
        command,
    ) = Options::parse(&mut args)?;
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
        "--help" | "-h" => return writeln!(output, "{USAGE}"),
        "gc" => {
            require_end(&mut args)?;
            let paths = hatos_rack::gc(&store, plan_only)?;
            serde_json::to_writer_pretty(&mut output, &paths).map_err(io::Error::other)?;
            return writeln!(output);
        }
        "import" if !plan_only => {
            let bundle = args.next().ok_or_else(usage)?;
            require_end(&mut args)?;
            return import(&store, &trust_file, Path::new(&bundle), &mut output);
        }
        "list" | "run" | "install" | "upgrade" | "remove" | "rollback" => {}
        "search" | "info" | "history" | "verify" if !plan_only => {}
        _ => return Err(usage()),
    }
    let base = fs::read_to_string(base_api)?
        .trim()
        .parse::<u32>()
        .map_err(io::Error::other)?;
    if command == "list" && !plan_only {
        require_end(&mut args)?;
        let (status, apps) = hatos_rack::installed_with_status(&store, base)?;
        if let Some(reason) = status.reason {
            let effective = status.effective.as_deref().unwrap_or("no optional apps");
            eprintln!("rack: {reason}; using {effective}");
        }
        for app in apps {
            writeln!(
                output,
                "{} {}-r{}",
                app.release.id, app.release.version, app.release.revision
            )?;
        }
        return Ok(());
    }
    if command == "history" {
        require_end(&mut args)?;
        let generations = hatos_rack::history(&store, base)?;
        serde_json::to_writer_pretty(&mut output, &generations).map_err(io::Error::other)?;
        return writeln!(output);
    }
    let operand = args
        .next()
        .map(|arg| arg.into_string().map_err(|_| usage()))
        .transpose()?;
    if command == "run" && !plan_only {
        let store = store.canonicalize()?;
        let (program, _) =
            hatos_rack::resolve_command(&store, base, operand.as_deref().ok_or_else(usage)?)?;
        return Err(Command::new(program).args(args).exec());
    }
    require_end(&mut args)?;
    if command == "verify" {
        for id in hatos_rack::verify(&store, base, operand.as_deref())? {
            writeln!(output, "Verified {id}")?;
        }
        return Ok(());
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
            output,
        );
    }
    let change = match command.as_str() {
        "install" => Change::Install(operand.as_deref().ok_or_else(usage)?),
        "upgrade" => Change::Upgrade(operand.as_deref()),
        "remove" => Change::Remove(operand.as_deref().ok_or_else(usage)?),
        "rollback" => Change::Rollback(operand.as_deref()),
        _ => return Err(usage()),
    };
    transact(&store, &trust_file, base, mode, change, output)
}

fn transact(
    store: &Path,
    trust_file: &Path,
    base: u32,
    mode: TransactionMode,
    change: Change<'_>,
    mut output: impl io::Write,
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
    serde_json::to_writer_pretty(&mut output, &result).map_err(io::Error::other)?;
    writeln!(output)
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
