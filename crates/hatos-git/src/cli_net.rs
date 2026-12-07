use clap::Subcommand;
use hatos_git::Result;
#[derive(Subcommand)]
pub enum Network {
    /// Clone an anonymous HTTP(S) repository
    Clone {
        url: String,
        directory: Option<std::path::PathBuf>,
    },
    /// Fetch remote branches and tags
    Fetch { remote: Option<String> },
    /// List or add remotes
    Remote {
        #[arg(short, long)]
        verbose: bool,
        #[command(subcommand)]
        command: Option<RemoteCommand>,
    },
}
#[derive(Subcommand)]
pub enum RemoteCommand {
    Add { name: String, url: String },
}
pub fn run(command: Network, cwd: &std::path::Path) -> Result<()> {
    if let Network::Clone { url, directory } = command {
        let outcome = hatos_git::clone(&url, directory.as_deref(), cwd)?;
        eprintln!("Cloning into '{}'...", outcome.directory.display());
        if outcome.branch.is_none() {
            eprintln!("warning: You appear to have cloned an empty repository.");
        }
        return Ok(());
    }
    let repo = hatos_git::open(cwd)?;
    match command {
        Network::Clone { .. } => unreachable!("handled above"),
        Network::Fetch { remote } => {
            let (name, updates) = hatos_git::fetch(&repo, remote.as_deref())?;
            if !updates.is_empty() {
                eprintln!("From {name}");
            }
            let mut rejected = false;
            for update in updates {
                use hatos_git::RefUpdateKind;
                let source = update
                    .remote_ref
                    .strip_prefix("refs/heads/")
                    .or_else(|| update.remote_ref.strip_prefix("refs/tags/"))
                    .unwrap_or(&update.remote_ref);
                let dest = update
                    .local_ref
                    .strip_prefix("refs/remotes/")
                    .or_else(|| update.local_ref.strip_prefix("refs/tags/"))
                    .unwrap_or(&update.local_ref);
                let old = update.old.map_or_else(
                    || "0000000".to_owned(),
                    |id| id.to_hex_with_len(7).to_string(),
                );
                let new = update.new.map_or_else(
                    || "0000000".to_owned(),
                    |id| id.to_hex_with_len(7).to_string(),
                );
                let forced = matches!(update.kind, RefUpdateKind::Forced);
                let label = match update.kind {
                    RefUpdateKind::NewBranch => " * [new branch]     ".to_owned(),
                    RefUpdateKind::NewTag => " * [new tag]        ".to_owned(),
                    RefUpdateKind::FastForward => format!("   {old}..{new}"),
                    RefUpdateKind::Forced => format!(" + {old}...{new}"),
                    RefUpdateKind::Rejected(reason) => {
                        rejected = true;
                        format!(" ! [{reason}]")
                    }
                };
                let suffix = if forced { " (forced update)" } else { "" };
                eprintln!("{label}  {source} -> {dest}{suffix}");
            }
            if rejected {
                return Err(
                    std::io::Error::other("one or more reference updates were rejected").into(),
                );
            }
        }
        Network::Remote {
            command: Some(RemoteCommand::Add { name, url }),
            ..
        } => hatos_git::remote_add(&repo, &name, &url)?,
        Network::Remote {
            command: None,
            verbose,
        } => {
            for remote in hatos_git::remotes(&repo)? {
                if verbose {
                    let fetch_url = remote.url.as_deref().unwrap_or("<unsupported URL hidden>");
                    let push_url = remote.push_url.as_deref().unwrap_or(fetch_url);
                    println!(
                        "{}\t{} (fetch)\n{}\t{} (push)",
                        remote.name, fetch_url, remote.name, push_url
                    );
                } else {
                    println!("{}", remote.name);
                }
            }
        }
    }
    Ok(())
}
