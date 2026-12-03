use clap::Subcommand;
use hatos_git::Result;
#[derive(Subcommand)]
pub enum Network {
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
    let repo = hatos_git::open(cwd)?;
    match command {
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
                    let url = remote.url.as_deref().unwrap_or("<unsupported URL hidden>");
                    println!(
                        "{}\t{} (fetch)\n{}\t{} (push)",
                        remote.name, url, remote.name, url
                    );
                } else {
                    println!("{}", remote.name);
                }
            }
        }
    }
    Ok(())
}
