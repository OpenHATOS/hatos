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
