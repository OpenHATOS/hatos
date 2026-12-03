//! Network operations for anonymous HTTP remotes.
use crate::{Error, Result};
use std::sync::atomic::AtomicBool;

fn validate_url(url: &gix::Url) -> Result<()> {
    if !matches!(url.scheme, gix::url::Scheme::Http | gix::url::Scheme::Https) || url.host.is_none()
    {
        return Err(Error::msg(
            "unsupported URL: hgit supports only http:// and https:// remotes",
        ));
    }
    if url.user.is_some() || url.password.is_some() {
        return Err(Error::msg(
            "unsupported URL: user names and passwords in URLs are not supported",
        ));
    }
    if url.path.contains(&b'?') || url.path.contains(&b'#') {
        return Err(Error::msg(
            "unsupported URL: query strings and fragments are not supported",
        ));
    }
    Ok(())
}

#[allow(dead_code)] // Used by the upcoming fetch command.
fn receive(repo: &gix::Repository, name: &str) -> Result<gix::remote::fetch::Outcome> {
    let remote = repo
        .find_remote(name)
        .map_err(|_| Error::msg(format!("unknown remote '{name}'")))?;
    validate_url(
        remote
            .url(gix::remote::Direction::Fetch)
            .ok_or_else(|| Error::msg("remote has no URL"))?,
    )?;
    let (url, version) = remote
        .sanitized_url_and_version(gix::remote::Direction::Fetch)
        .map_err(|_| Error::msg("invalid remote URL or protocol configuration"))?;
    validate_url(&url)?;
    let transport = gix_transport::client::blocking_io::http::connect_http(
        crate::net_http::Client::new(),
        url,
        version,
        false,
    );
    let result = remote
        .to_connection_with_transport(transport)
        .with_credentials(|_| {
            Err(gix::Error::from_error(std::io::Error::other(
                "authentication is not supported",
            )))
        })
        .prepare_fetch(
            gix::progress::Discard,
            gix::remote::ref_map::Options::default(),
        )
        .and_then(|p| {
            p.with_reflog_message(gix::remote::fetch::RefLogMessage::Override {
                message: format!("fetch from {name}").into(),
            })
            .receive(gix::progress::Discard, &AtomicBool::new(false))
        });
    result.map_err(|_| Error::msg(format!("could not fetch from '{name}'")))
}

#[cfg(test)]
#[path = "../tests/http_server/mod.rs"]
mod http_server;
#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    #[test]
    fn fetches_from_smart_http() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let run = |dir: &std::path::Path, args: &[&str]| {
            assert!(
                Command::new("git")
                    .current_dir(dir)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        run(root, &["init", "-q", "--bare", "r.git"]);
        run(root, &["init", "-q", "source"]);
        let source = root.join("source");
        run(&source, &["config", "user.name", "Test"]);
        run(&source, &["config", "user.email", "test@example.org"]);
        std::fs::write(source.join("file"), "hello").unwrap();
        run(&source, &["add", "."]);
        run(&source, &["commit", "-qm", "test"]);
        run(&source, &["push", "-q", "../r.git", "HEAD:refs/heads/main"]);
        let server = http_server::Server::new(root.to_owned());
        run(root, &["init", "-q", "dest"]);
        let dest = root.join("dest");
        run(&dest, &["remote", "add", "origin", &server.url]);
        let repo = gix::open(dest).unwrap();
        receive(&repo, "origin").unwrap();
        assert!(repo.find_reference("refs/remotes/origin/main").is_ok());
    }
}

/// A configured remote. Unsupported URLs are hidden.
#[derive(Debug)]
pub struct Remote {
    pub name: String,
    pub url: Option<String>,
}
/// List configured remotes in name order.
///
/// # Errors
/// Returns an error when remote configuration cannot be read.
pub fn remotes(repo: &gix::Repository) -> Result<Vec<Remote>> {
    let mut result = Vec::new();
    for name in repo.remote_names() {
        let name = name.to_string();
        let remote = repo.find_remote(name.as_str())?;
        let url = remote
            .url(gix::remote::Direction::Fetch)
            .filter(|u| validate_url(u).is_ok())
            .map(|u| u.to_bstring().to_string());
        result.push(Remote { name, url });
    }
    result.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(result)
}
/// Add a remote with Git's standard branch fetch mapping.
///
/// # Errors
/// Returns an error for invalid names or URLs, duplicate names, or failed config writes.
#[allow(clippy::default_trait_access)] // Permission type is not re-exported by gix.
pub fn remote_add(repo: &gix::Repository, name: &str, url: &str) -> Result<()> {
    gix::remote::name::validated(name).map_err(|_| Error::msg("invalid remote name"))?;
    let parsed = gix::url::parse(url).map_err(|_| {
        Error::msg("unsupported URL: hgit supports only http:// and https:// remotes")
    })?;
    validate_url(&parsed)?;
    let path = repo.git_dir().join("config");
    let mut lock = gix::lock::File::acquire_to_update_resource(
        &path,
        gix::lock::acquire::Fail::Immediately,
        None,
        Default::default(),
    )
    .map_err(|_| Error::msg("config is locked by another process; try again"))?;
    let mut config = gix::config::File::from_path_no_includes(path, gix::config::Source::Local)?;
    if config.section("remote", name).is_ok() {
        return Err(Error::msg(format!("remote {name} already exists.")));
    }
    let spec = format!("+refs/heads/*:refs/remotes/{name}/*");
    repo.remote_at_without_url_rewrite(url)?
        .with_refspecs(Some(spec.as_str()), gix::remote::Direction::Fetch)?
        .save_as_to(name, &mut config)?;
    config.write_to(&mut lock)?;
    lock.commit()?;
    Ok(())
}
