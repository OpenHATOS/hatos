//! Network operations for anonymous HTTP remotes.
use crate::{Error, Result};
use gix::bstr::ByteSlice;
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit};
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
    Ok(())
}

fn validate_raw_url(raw: &str) -> Result<()> {
    let (scheme, rest) = raw
        .split_once("://")
        .ok_or_else(|| Error::msg("unsupported URL"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https")
        || authority.is_empty()
        || authority.contains('@')
        || rest.contains(['?', '#'])
    {
        return Err(Error::msg(
            "unsupported URL: only anonymous HTTP(S) URLs without queries or fragments are supported",
        ));
    }
    Ok(())
}

// gitoxide parses URLs before exposing them, losing an empty userinfo marker.
// Recover the selected raw spelling using its trust filter and reset rules, then
// reproduce its rewrite on the parsed spelling and verify against its result.
fn validate_config_url(repo: &gix::Repository, name: &str, effective: &gix::Url) -> Result<()> {
    validate_config_url_key(repo, &format!("remote.{name}.url"), effective)
}

fn validate_config_push_url(
    repo: &gix::Repository,
    name: &str,
    effective: &gix::Url,
) -> Result<()> {
    let push_key = format!("remote.{name}.pushurl");
    if repo
        .config_snapshot()
        .plumbing()
        .strings_filter(&push_key, gix::config::section::is_trusted)
        .is_some()
    {
        validate_config_url_key(repo, &push_key, effective)
    } else {
        validate_config_url(repo, name, effective)
    }
}

fn validate_config_url_key(repo: &gix::Repository, key: &str, effective: &gix::Url) -> Result<()> {
    let config = repo.config_snapshot();
    let values = config
        .plumbing()
        .strings_filter(key, gix::config::section::is_trusted)
        .ok_or_else(|| Error::msg("remote has no URL"))?;
    let raw = values
        .iter()
        .rev()
        .take_while(|v| !v.is_empty())
        .last()
        .ok_or_else(|| Error::msg("remote has no URL"))?;
    let raw = raw.to_str().map_err(|_| Error::msg("unsupported URL"))?;
    validate_raw_url(raw)?;
    let parsed = gix::url::parse(raw).map_err(|_| Error::msg("unsupported URL"))?;
    let normalized = parsed.to_bstring();
    let mut selected: Option<(usize, gix::bstr::BString)> = None;
    if let Some(sections) = config
        .plumbing()
        .sections_by_name_and_filter("url", gix::config::section::is_trusted)
    {
        for section in sections {
            let Some(base) = section.header().subsection_name() else {
                continue;
            };
            for prefix in section.values("insteadOf") {
                if normalized.starts_with(prefix.as_slice())
                    && selected.as_ref().is_none_or(|(len, _)| prefix.len() > *len)
                {
                    let mut rewritten = base.to_vec();
                    rewritten.extend_from_slice(&normalized[prefix.len()..]);
                    selected = Some((prefix.len(), rewritten.into()));
                }
            }
        }
    }
    let spelling = selected
        .as_ref()
        .map_or(raw.as_bytes(), |(_, url)| url.as_slice());
    let spelling = std::str::from_utf8(spelling).map_err(|_| Error::msg("unsupported URL"))?;
    validate_raw_url(spelling)?;
    let reconstructed = gix::url::parse(spelling).map_err(|_| Error::msg("unsupported URL"))?;
    if &reconstructed != effective {
        return Err(Error::msg(
            "unsupported URL: effective remote URL could not be verified",
        ));
    }
    validate_url(effective)
}

/// A copy of `repo` whose reflog committer falls back to `hgit <hgit@localhost>`
/// when none is configured, so ref updates never fail for lack of identity.
fn with_fallback_committer(repo: &gix::Repository) -> Result<gix::Repository> {
    let mut repo = repo.clone();
    repo.committer_or_set_fallback("hgit", "hgit@localhost")?;
    Ok(repo)
}

fn receive(repo: &gix::Repository, name: &str, clone: bool) -> Result<gix::remote::fetch::Outcome> {
    let repo = &with_fallback_committer(repo)?;
    let config = repo.config_snapshot();
    if std::env::var_os("GIT_SSL_NO_VERIFY").is_some()
        || config.boolean("http.sslVerify") == Some(false)
    {
        return Err(Error::msg("disabling TLS verification is not supported"));
    }
    if std::env::var_os("GIT_SSL_CAINFO").is_some()
        || config.string("http.sslCAInfo").is_some()
        || config.string("http.sslCAPath").is_some()
    {
        return Err(Error::msg(
            "custom CA files are not supported; hgit trusts only the built-in Mozilla roots",
        ));
    }
    let remote = repo
        .find_remote(name)
        .map_err(|_| Error::msg(format!("unknown remote '{name}'")))?;
    let effective = remote
        .url(gix::remote::Direction::Fetch)
        .ok_or_else(|| Error::msg("remote has no URL"))?;
    validate_config_url(repo, name, effective)?;
    let remote = if clone {
        remote.with_fetch_tags(gix::remote::fetch::Tags::All)
    } else {
        remote
    };
    let (url, version) = remote
        .sanitized_url_and_version(gix::remote::Direction::Fetch)
        .map_err(|_| Error::msg("invalid remote URL or protocol configuration"))?;
    validate_url(&url)?;
    let client = crate::net_http::Client::with_protocol(Some(version));
    let transport =
        gix_transport::client::blocking_io::http::connect_http(client.clone(), url, version, false);
    let mut options = gix::remote::ref_map::Options::default();
    if clone {
        options.extra_refspecs.push(
            gix::refspec::parse("HEAD".into(), gix::refspec::parse::Operation::Fetch)?.to_owned(),
        );
    }
    let result = remote
        .to_connection_with_transport(transport)
        .with_credentials(|_| {
            Err(gix::Error::from_error(std::io::Error::other(
                "authentication is not supported",
            )))
        })
        .prepare_fetch(gix::progress::Discard, options)
        .and_then(|p| {
            p.with_reflog_message(gix::remote::fetch::RefLogMessage::Override {
                message: format!("fetch from {name}").into(),
            })
            .receive(gix::progress::Discard, &AtomicBool::new(false))
        });
    result.map_err(|error| {
        if let Some(transport) = client.last_error() {
            return Error::msg(format!("could not fetch from '{name}': {transport}"));
        }
        if let Some(transport) = error.downcast_any_ref::<crate::net_http::TransportError>() {
            return Error::msg(format!("could not fetch from '{name}': {transport}"));
        }
        Error::msg(format!(
            "could not fetch from '{name}': {}",
            cause_category(&error)
        ))
    })
}

/// A fixed, non-identifying description of why a fetch failed; never echoes
/// the underlying message, which can contain URLs or paths.
fn cause_category(error: &(dyn std::error::Error + 'static)) -> &'static str {
    let mut text = String::new();
    let mut source = Some(error);
    while let Some(error) = source {
        text.push_str(&error.to_string().to_ascii_lowercase());
        text.push('\n');
        source = error.source();
    }
    if text.contains("reflog") || text.contains("update references") {
        "could not update local references"
    } else if text.contains("authentication") || text.contains("credentials") {
        "authentication is not supported"
    } else if text.contains("pack") || text.contains("object") {
        "invalid or incomplete pack data"
    } else if text.contains("refspec") || text.contains("mapping") {
        "no matching references"
    } else {
        "transport or protocol error"
    }
}

#[cfg(test)]
#[path = "../tests/http_server/mod.rs"]
mod http_server;
#[cfg(test)]
mod tests {
    use super::http_server::test_env::IsolatedCommand;
    use super::*;
    use std::process::Command;
    fn isolated_test(name: &str) -> bool {
        if std::env::var_os("HGIT_TEST_ISOLATED").is_some() {
            return false;
        }
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join(".gitconfig"),
            "[user]\n name = Test\n email = test@example.org\n",
        )
        .unwrap();
        let status = Command::new("timeout")
            .args(["30s"])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", name])
            .isolated_env()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HGIT_TEST_ISOLATED", "1")
            .status()
            .unwrap();
        assert!(status.success());
        true
    }
    #[test]
    fn replaced_directory_does_not_match_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("stage");
        std::fs::create_dir(&path).unwrap();
        let identity = std::fs::symlink_metadata(&path).unwrap();
        std::fs::rename(&path, tmp.path().join("original")).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("sentinel"), "keep").unwrap();
        assert!(!same_directory(&path, &identity));
        assert!(path.join("sentinel").exists());
    }
    #[test]
    fn concurrent_replacements_are_preserved() {
        if isolated_test("net::tests::concurrent_replacements_are_preserved") {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(
            Command::new("timeout")
                .args(["20s", "git", "init", "-q", "--bare", "r.git"])
                .current_dir(root)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", root)
                .status()
                .unwrap()
                .success()
        );
        for replace_stage in [true, false] {
            let dest = root.join(if replace_stage {
                "failed"
            } else {
                "destination"
            });
            if !replace_stage {
                std::fs::create_dir(&dest).unwrap();
            }
            let (server, ready, resume) = http_server::Server::paused(root.to_owned());
            let url = if replace_stage {
                server.url.replace("r.git", "missing.git")
            } else {
                server.url.clone()
            };
            let destination = dest.clone();
            let base = root.to_owned();
            let worker =
                std::thread::spawn(move || clone(&url, Some(&destination), &base).map(|_| ()));
            ready
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
            if replace_stage {
                let container = std::fs::read_dir(root)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .find(|path| {
                        path.file_name()
                            .unwrap()
                            .to_string_lossy()
                            .starts_with(".hgit-clone-")
                    })
                    .unwrap();
                let stage = container.join("repo");
                std::fs::rename(&stage, container.join("original")).unwrap();
                std::fs::create_dir(&stage).unwrap();
                std::fs::write(stage.join("sentinel"), "keep").unwrap();
                resume.send(()).unwrap();
                assert!(worker.join().unwrap().is_err());
                assert_eq!(std::fs::read(stage.join("sentinel")).unwrap(), b"keep");
                std::fs::remove_dir_all(container).unwrap();
            } else {
                std::fs::rename(&dest, root.join("original-destination")).unwrap();
                std::fs::create_dir(&dest).unwrap();
                resume.send(()).unwrap();
                assert!(worker.join().unwrap().is_err());
                assert!(std::fs::read_dir(&dest).unwrap().next().is_none());
            }
        }
    }
    #[test]
    fn empty_clone_and_failure_preserve_destination() {
        if isolated_test("net::tests::empty_clone_and_failure_preserve_destination") {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        assert!(
            Command::new("timeout")
                .args(["20s", "git"])
                .current_dir(tmp.path())
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", tmp.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(["init", "-q", "--bare", "r.git"])
                .status()
                .unwrap()
                .success()
        );
        let server = http_server::Server::new(tmp.path().to_owned());
        let empty = clone(&server.url, Some(std::path::Path::new("empty")), tmp.path()).unwrap();
        assert!(empty.branch.is_none());
        let dest = tmp.path().join("existing");
        std::fs::create_dir(&dest).unwrap();
        let bad = server.url.replace("r.git", "missing.git");
        assert!(clone(&bad, Some(&dest), tmp.path()).is_err());
        assert!(dest.is_dir());
        assert!(std::fs::read_dir(dest).unwrap().next().is_none());
    }
    #[test]
    #[allow(clippy::too_many_lines)]
    fn fetches_from_smart_http() {
        if isolated_test("net::tests::fetches_from_smart_http") {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(
            root.join(".gitconfig"),
            "[user]\n name = Test\n email = test@example.org\n",
        )
        .unwrap();
        let run = |dir: &std::path::Path, args: &[&str]| {
            assert!(
                Command::new("timeout")
                    .args(["20s", "git"])
                    .current_dir(dir)
                    .env_clear()
                    .env("PATH", "/usr/bin:/bin")
                    .env("HOME", root)
                    .args(args)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_TERMINAL_PROMPT", "0")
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
        std::fs::write(source.join(".hgit-mode-probe"), "tracked").unwrap();
        run(&source, &["add", "."]);
        run(&source, &["commit", "-qm", "test"]);
        run(&source, &["push", "-q", "../r.git", "HEAD:refs/heads/main"]);
        run(
            root,
            &["--git-dir=r.git", "symbolic-ref", "HEAD", "refs/heads/main"],
        );
        let object = Command::new("timeout")
            .args(["20s", "git"])
            .current_dir(root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["--git-dir=r.git", "rev-parse", "refs/heads/main"])
            .output()
            .unwrap();
        let object = String::from_utf8(object.stdout).unwrap();
        run(
            root,
            &[
                "--git-dir=r.git",
                "update-ref",
                "refs/tags/v1",
                object.trim(),
            ],
        );
        run(
            root,
            &[
                "--git-dir=r.git",
                "update-ref",
                "refs/heads/HEAD",
                object.trim(),
            ],
        );
        std::fs::write(root.join("orphan"), "unrelated tag object").unwrap();
        let blob = Command::new("timeout")
            .args(["20s", "git"])
            .current_dir(root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["--git-dir=r.git", "hash-object", "-w", "orphan"])
            .output()
            .unwrap();
        assert!(blob.status.success());
        let blob = String::from_utf8(blob.stdout).unwrap();
        run(
            root,
            &[
                "--git-dir=r.git",
                "update-ref",
                "refs/tags/outside",
                blob.trim(),
            ],
        );
        let server = http_server::Server::new(root.to_owned());
        run(root, &["init", "-q", "dest"]);
        let dest = root.join("dest");
        run(&dest, &["remote", "add", "origin", &server.url]);
        let cloned = clone(&server.url, Some(std::path::Path::new("cloned")), root).unwrap();
        assert_eq!(cloned.branch.as_deref(), Some("main"));
        assert!(cloned.repo.find_reference("refs/tags/v1").is_ok());
        assert!(cloned.repo.find_reference("refs/tags/outside").is_ok());
        assert_eq!(
            std::fs::read_to_string(root.join("cloned/file")).unwrap(),
            "hello"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("cloned/.hgit-mode-probe")).unwrap(),
            "tracked"
        );
        run(&root.join("cloned"), &["fsck", "--strict"]);
        let repo = gix::open(dest).unwrap();
        let (_, updates) = fetch(&repo, Some("origin")).unwrap();
        assert_eq!(updates.len(), 3);
        assert!(
            updates
                .iter()
                .any(|update| matches!(update.kind, RefUpdateKind::NewBranch))
        );
        assert!(fetch(&repo, Some("origin")).unwrap().1.is_empty());
        assert!(repo.find_reference("refs/remotes/origin/main").is_ok());
        assert!(
            cloned
                .repo
                .find_reference("refs/remotes/origin/HEAD")
                .unwrap()
                .target()
                .try_id()
                .is_some()
        );
        run(
            root,
            &["--git-dir=r.git", "update-ref", "-d", "refs/heads/HEAD"],
        );
        run(
            root,
            &[
                "--git-dir=r.git",
                "update-ref",
                "refs/heads/HEAD/nested",
                object.trim(),
            ],
        );
        let nested = clone(&server.url, Some(std::path::Path::new("nested")), root).unwrap();
        assert!(
            nested
                .repo
                .find_reference("refs/remotes/origin/HEAD/nested")
                .is_ok()
        );
        assert!(
            nested
                .repo
                .find_reference("refs/remotes/origin/HEAD")
                .is_err()
        );
        run(
            root,
            &[
                "--git-dir=r.git",
                "update-ref",
                "-d",
                "refs/heads/HEAD/nested",
            ],
        );
        run(
            root,
            &[
                "--git-dir=r.git",
                "symbolic-ref",
                "HEAD",
                "refs/heads/missing",
            ],
        );
        let Err(error) = clone(&server.url, Some(std::path::Path::new("unresolved")), root) else {
            panic!("unresolved HEAD accepted")
        };
        assert!(
            error
                .to_string()
                .contains("default branch could not be determined")
        );
        run(
            root,
            &[
                "--git-dir=r.git",
                "update-ref",
                "refs/heads/known",
                object.trim(),
            ],
        );
        let (_, updates) = fetch(&repo, Some("origin")).unwrap();
        assert!(
            updates
                .iter()
                .any(|update| update.local_ref == "refs/remotes/origin/known"
                    && matches!(update.kind, RefUpdateKind::NewBranch))
        );
    }

    #[test]
    fn linked_worktree_remote_add_uses_common_dir_rejects_included_and_tracks_push_url() {
        let dir = tempfile::tempdir().unwrap();
        let main_wt = dir.path().join("main-wt");
        let linked_wt = dir.path().join("linked-wt");
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let st = Command::new("git")
                .current_dir(cwd)
                .args(args)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        git(dir.path(), &["init", "main-wt"]);
        git(&main_wt, &["config", "user.email", "a@b.c"]);
        git(&main_wt, &["config", "user.name", "Tester"]);
        std::fs::write(main_wt.join("f.txt"), "hi").unwrap();
        git(&main_wt, &["add", "f.txt"]);
        git(&main_wt, &["commit", "-m", "init"]);
        git(
            &main_wt,
            &["worktree", "add", linked_wt.to_str().unwrap(), "-b", "wt"],
        );

        let wt_repo = gix::open(&linked_wt).unwrap();
        remote_add(&wt_repo, "origin", "https://example.com/repo.git").unwrap();
        let common_cfg = std::fs::read_to_string(wt_repo.common_dir().join("config")).unwrap();
        assert!(common_cfg.contains("[remote \"origin\"]"), "{common_cfg}");
        assert!(!wt_repo.git_dir().join("config").exists());

        // Included remote is rejected as duplicate just like Git.
        let inc_path = dir.path().join("included.cfg");
        std::fs::write(
            &inc_path,
            "[remote \"included\"]\n\turl = https://example.com/inc.git\n",
        )
        .unwrap();
        git(
            &main_wt,
            &["config", "include.path", inc_path.to_str().unwrap()],
        );
        let wt_repo = gix::open(&linked_wt).unwrap();
        let dup_err = remote_add(&wt_repo, "included", "https://example.com/other.git")
            .unwrap_err()
            .to_string();
        assert!(dup_err.contains("already exists"), "{dup_err}");

        // Distinct pushurl is preserved in `remotes`.
        git(
            &main_wt,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                "https://push.example.com/repo.git",
            ],
        );
        let wt_repo = gix::open(&linked_wt).unwrap();
        let list = remotes(&wt_repo).unwrap();
        let origin = list.iter().find(|r| r.name == "origin").unwrap();
        assert_eq!(origin.url.as_deref(), Some("https://example.com/repo.git"));
        assert_eq!(
            origin.push_url.as_deref(),
            Some("https://push.example.com/repo.git")
        );
    }
}

/// A configured remote. Unsupported URLs are hidden.
#[derive(Debug)]
pub struct Remote {
    pub name: String,
    pub url: Option<String>,
    pub push_url: Option<String>,
}
/// List configured remotes in name order.
///
/// # Errors
/// Returns an error when remote configuration cannot be read.
pub fn remotes(repo: &gix::Repository) -> Result<Vec<Remote>> {
    let mut result = Vec::new();
    for name in repo.remote_names() {
        let name = name.to_string();
        let remote = repo
            .try_find_remote(name.as_str())
            .ok_or_else(|| Error::msg("unknown remote"))?;
        let (url, push_url) = match remote {
            Ok(remote) => {
                let fetch = remote
                    .url(gix::remote::Direction::Fetch)
                    .filter(|u| {
                        validate_url(u).is_ok() && validate_config_url(repo, &name, u).is_ok()
                    })
                    .map(|u| u.to_bstring().to_string());
                let push = remote
                    .url(gix::remote::Direction::Push)
                    .filter(|u| {
                        validate_url(u).is_ok() && validate_config_push_url(repo, &name, u).is_ok()
                    })
                    .map(|u| u.to_bstring().to_string());
                (fetch, push)
            }
            Err(_)
                if repo
                    .try_find_remote_without_url_rewrite(name.as_str())
                    .is_some_and(|r| r.is_ok())
                    || {
                        let config = repo.config_snapshot();
                        config
                            .plumbing()
                            .strings_filter(
                                &format!("remote.{name}.url"),
                                gix::config::section::is_trusted,
                            )
                            .and_then(|values| {
                                values
                                    .into_iter()
                                    .rev()
                                    .take_while(|v| !v.is_empty())
                                    .last()
                            })
                            .is_some_and(|raw| gix::url::parse(raw.as_bstr()).is_err())
                    } =>
            {
                (None, None)
            }
            Err(_) => return Err(Error::msg("invalid remote configuration")),
        };
        result.push(Remote {
            name,
            url,
            push_url,
        });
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
    validate_raw_url(url)?;
    let parsed = gix::url::parse(url).map_err(|_| {
        Error::msg("unsupported URL: hgit supports only http:// and https:// remotes")
    })?;
    validate_url(&parsed)?;
    if repo
        .remote_names()
        .iter()
        .any(|n| n.as_slice() == name.as_bytes())
    {
        return Err(Error::msg(format!("remote {name} already exists.")));
    }
    let path = repo.common_dir().join("config");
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

/// The result of updating a remote-tracking reference.
#[derive(Debug)]
pub enum RefUpdateKind {
    NewBranch,
    NewTag,
    FastForward,
    Forced,
    Rejected(String),
}
/// A reference update reported by fetch.
#[derive(Debug)]
pub struct FetchUpdate {
    pub remote_ref: String,
    pub local_ref: String,
    pub old: Option<gix::ObjectId>,
    pub new: Option<gix::ObjectId>,
    pub kind: RefUpdateKind,
}
/// Fetch branches and auto-followed tags from a configured remote.
///
/// # Errors
/// Returns an error when configuration, transport, or object storage fails.
pub fn fetch(repo: &gix::Repository, name: Option<&str>) -> Result<(String, Vec<FetchUpdate>)> {
    let config = repo.config_snapshot();
    let branch_remote = crate::current_branch(repo).and_then(|b| {
        config
            .string(&format!("branch.{b}.remote"))
            .map(|v| v.to_string())
    });
    let name = name.map_or_else(
        || branch_remote.unwrap_or_else(|| "origin".to_owned()),
        str::to_owned,
    );
    gix::remote::name::validated(name.as_str()).map_err(|_| Error::msg("invalid remote name"))?;
    let outcome = receive(repo, &name, false)?;
    let updates = match &outcome.status {
        gix::remote::fetch::Status::Change { update_refs, .. }
        | gix::remote::fetch::Status::NoPackReceived { update_refs, .. } => update_refs,
    };
    let mut result = Vec::new();
    for (update, mapping, _, edit) in updates.iter_mapping_updates(
        &outcome.ref_map.mappings,
        &outcome.ref_map.refspecs,
        &outcome.ref_map.extra_refspecs,
    ) {
        use gix::remote::fetch::refs::update::Mode;
        let Some(local) = &mapping.local else {
            continue;
        };
        let new = mapping.remote.as_id();
        let local_ref = local.to_string();
        let kind = match &update.mode {
            Mode::New => {
                if local_ref.starts_with("refs/tags/") {
                    RefUpdateKind::NewTag
                } else {
                    RefUpdateKind::NewBranch
                }
            }
            Mode::FastForward => RefUpdateKind::FastForward,
            Mode::Forced => RefUpdateKind::Forced,
            Mode::NoChangeNeeded | Mode::ImplicitTagNotSentByRemote => continue,
            mode => RefUpdateKind::Rejected(mode.to_string()),
        };
        let old = edit
            .and_then(|e| e.change.previous_value())
            .and_then(|target| match target {
                gix::refs::TargetRef::Object(id) => Some(id.to_owned()),
                gix::refs::TargetRef::Symbolic(_) => None,
            });
        let remote_ref = mapping
            .remote
            .as_name()
            .map_or_else(String::new, ToString::to_string);
        if !matches!(kind, RefUpdateKind::Rejected(_))
            && let Some(new) = new
            && let Ok(object) = repo.find_object(new.to_owned())
            && let Ok(commit) = object.peel_to_commit()
            && crate::net_safe_tree::check(repo, commit.id, None).is_err()
        {
            eprintln!("warning: {local_ref} contains paths that are unsafe to check out");
        }
        result.push(FetchUpdate {
            remote_ref,
            local_ref,
            old,
            new: new.map(ToOwned::to_owned),
            kind,
        });
    }
    Ok((name, result))
}

/// Result of cloning a repository.
pub struct CloneOutcome {
    pub repo: gix::Repository,
    pub directory: std::path::PathBuf,
    pub branch: Option<String>,
}
fn clone_options() -> gix::open::Options {
    let mut permissions = gix::open::Permissions::all();
    permissions.env.git_prefix = gix::sec::Permission::Deny;
    permissions.env.objects = gix::sec::Permission::Deny;
    gix::open::Options::default().permissions(permissions)
}

fn check_clone_paths(repo: &gix::Repository, stage: &std::path::Path) -> Result<()> {
    let stage = stage.canonicalize()?;
    let git = stage.join(".git");
    if repo.git_dir() != git
        || repo.common_dir() != git
        || repo.workdir() != Some(stage.as_path())
        || repo.index_path() != git.join("index")
    {
        return Err(Error::msg("clone repository paths escape staging"));
    }
    Ok(())
}

fn same_directory(path: &std::path::Path, original: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path).is_ok_and(|current| {
        current.is_dir() && current.dev() == original.dev() && current.ino() == original.ino()
    })
}
/// Clone an anonymous HTTP(S) repository into a private staging directory.
///
/// # Errors
/// Returns an error for unsafe destinations or trees, network errors, or failed writes.
#[allow(clippy::default_trait_access, clippy::too_many_lines)]
pub fn clone(
    url: &str,
    directory: Option<&std::path::Path>,
    cwd: &std::path::Path,
) -> Result<CloneOutcome> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    validate_raw_url(url)?;
    let parsed = gix::url::parse(url).map_err(|_| {
        Error::msg("unsupported URL: hgit supports only http:// and https:// remotes")
    })?;
    validate_url(&parsed)?;
    let guessed = || -> Result<std::path::PathBuf> {
        let path = std::str::from_utf8(parsed.path.as_ref())
            .map_err(|_| Error::msg("could not guess a safe directory name; give DIR"))?
            .trim_end_matches('/');
        let path = path.strip_suffix("/.git").unwrap_or(path);
        let name = path.rsplit('/').next().unwrap_or("");
        let name = name.strip_suffix(".git").unwrap_or(name);
        if name.is_empty()
            || [".", "..", ".git"].contains(&name)
            || name.contains(['/', '\\', '\0'])
        {
            return Err(Error::msg(
                "could not guess a safe directory name; give DIR",
            ));
        }
        Ok(name.into())
    };
    // Aikido path-traversal finding reviewed: an explicit DIR is the operator's
    // own command-line argument (as with `git clone URL DIR`), not remote data.
    // The name guessed from the remote URL is validated above; the destination
    // must be absent or an empty directory and is published with NOREPLACE.
    let dest = cwd.join(directory.map_or_else(guessed, |p| Ok(p.to_owned()))?);
    let existing = match std::fs::symlink_metadata(&dest) {
        Ok(m) if m.file_type().is_dir() && std::fs::read_dir(&dest)?.next().is_none() => Some(m),
        Ok(_) => {
            return Err(Error::msg(format!(
                "destination path '{}' already exists and is not an empty directory",
                dest.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let parent = dest
        .parent()
        .ok_or_else(|| Error::msg("destination has no parent"))?;
    let parent_mode = std::fs::metadata(parent)?.permissions().mode();
    if parent_mode & 0o022 != 0 && parent_mode & 0o1000 == 0 {
        return Err(Error::msg(
            "clone parent directory is writable by group or others without the sticky bit",
        ));
    }
    let container = tempfile::Builder::new()
        .prefix(".hgit-clone-")
        .tempdir_in(parent)?
        .keep();
    let container_identity = std::fs::symlink_metadata(&container)?;
    let stage = container.join("repo");
    std::fs::DirBuilder::new().mode(0o700).create(&stage)?;
    let stage_identity = std::fs::symlink_metadata(&stage)?;
    let result = (|| -> Result<Option<String>> {
        let repo = gix::ThreadSafeRepository::init_opts(
            &stage,
            gix::create::Kind::WithWorktree,
            Default::default(),
            clone_options(),
        )?
        .to_thread_local();
        check_clone_paths(&repo, &stage)?;
        remote_add(&repo, "origin", url)?;
        let repo = with_fallback_committer(&gix::open_opts(&stage, clone_options())?)?;
        check_clone_paths(&repo, &stage)?;
        let outcome = receive(&repo, "origin", true)?;
        let head = outcome
            .ref_map
            .mappings
            .iter()
            .find(|m| m.remote.as_name().is_some_and(|n| n == "HEAD"));
        let target = head
            .and_then(|m| m.remote.as_target())
            .map(ToString::to_string);
        let head_id = head.and_then(|m| m.remote.as_id()).map(ToOwned::to_owned);
        let branch = target
            .and_then(|s| s.strip_prefix("refs/heads/").map(str::to_owned))
            .or_else(|| {
                head_id.and_then(|id| {
                    let mut names: Vec<_> = outcome
                        .ref_map
                        .mappings
                        .iter()
                        .filter(|m| m.remote.as_id().is_some_and(|v| v == id))
                        .filter_map(|m| m.remote.as_name())
                        .filter_map(|n| {
                            n.to_str()
                                .ok()?
                                .strip_prefix("refs/heads/")
                                .map(str::to_owned)
                        })
                        .collect();
                    names.sort_by_key(|n| (n != "main", n != "master", n.clone()));
                    names.into_iter().next()
                })
            });
        let branch = if head_id.is_some() { branch } else { None };
        if let (Some(branch), Some(id)) = (&branch, head_id) {
            check_clone_paths(&repo, &stage)?;
            crate::net_safe_tree::check_tree_safe(
                &repo,
                id,
                repo.workdir()
                    .ok_or_else(|| Error::msg("clone has no worktree"))?,
            )?;
            crate::checkout(&repo, &id.to_string(), false)?;
            crate::create_branch(&repo, branch, Some(&id.to_string()))?;
            let target: gix::refs::FullName = format!("refs/heads/{branch}")
                .try_into()
                .map_err(|_| Error::msg("invalid default branch"))?;
            repo.edit_reference(RefEdit {
                name: "HEAD".try_into().map_err(|_| Error::msg("invalid HEAD"))?,
                deref: false,
                change: Change::Update {
                    log: LogChange {
                        message: "clone: from origin".into(),
                        ..Default::default()
                    },
                    expected: PreviousValue::MustExistAndMatch(id.into()),
                    new: gix::refs::Target::Symbolic(target),
                },
            })?;
            let remote_head: gix::refs::FullName = format!("refs/remotes/origin/{branch}")
                .try_into()
                .map_err(|_| Error::msg("invalid default branch"))?;
            let head_namespace_taken = outcome.ref_map.mappings.iter().any(|mapping| {
                mapping
                    .remote
                    .as_name()
                    .is_some_and(|name| name.starts_with(b"refs/heads/HEAD/"))
            });
            if !head_namespace_taken && repo.find_reference("refs/remotes/origin/HEAD").is_err() {
                repo.edit_reference(RefEdit {
                    name: "refs/remotes/origin/HEAD"
                        .try_into()
                        .map_err(|_| Error::msg("invalid remote HEAD"))?,
                    deref: false,
                    change: Change::Update {
                        log: LogChange::default(),
                        expected: PreviousValue::MustNotExist,
                        new: gix::refs::Target::Symbolic(remote_head),
                    },
                })?;
            }
        } else if head_id.is_some()
            || outcome
                .ref_map
                .mappings
                .iter()
                .any(|m| m.remote.as_id().is_some())
        {
            return Err(Error::msg("remote default branch could not be determined"));
        }
        let tracking = branch.as_deref().unwrap_or("main");
        let config_path = repo.git_dir().join("config");
        let mut lock = gix::lock::File::acquire_to_update_resource(
            &config_path,
            gix::lock::acquire::Fail::Immediately,
            None,
            Default::default(),
        )
        .map_err(|_| Error::msg("config is locked by another process; try again"))?;
        let mut config =
            gix::config::File::from_path_no_includes(config_path, gix::config::Source::Local)?;
        {
            let mut section = config.section_mut_or_create_new("branch", tracking)?;
            section.set("remote", "origin")?;
            section.set("merge", format!("refs/heads/{tracking}"))?;
        }
        config.write_to(&mut lock)?;
        lock.commit()?;
        let mode = if let Some(ref metadata) = existing {
            metadata.permissions().mode()
        } else {
            let probe = container.join("mode-probe");
            std::fs::DirBuilder::new().mode(0o777).create(&probe)?;
            let mode = std::fs::metadata(&probe)?.permissions().mode();
            std::fs::remove_dir(probe)?;
            mode
        };
        if !same_directory(&container, &container_identity)
            || !same_directory(&stage, &stage_identity)
        {
            return Err(Error::msg("clone staging directory changed"));
        }
        if let Some(ref metadata) = existing
            && (!same_directory(&dest, metadata) || std::fs::read_dir(&dest)?.next().is_some())
        {
            return Err(Error::msg("clone destination changed"));
        }
        std::fs::set_permissions(&stage, std::fs::Permissions::from_mode(mode))?;
        if existing.is_some() {
            std::fs::rename(&stage, &dest)?;
        } else {
            rustix::fs::renameat_with(
                rustix::fs::CWD,
                &stage,
                rustix::fs::CWD,
                &dest,
                rustix::fs::RenameFlags::NOREPLACE,
            )?;
        }
        Ok(branch)
    })();
    match result {
        Ok(branch) => {
            if same_directory(&container, &container_identity) {
                let _ = std::fs::remove_dir(&container);
            }
            let repo = gix::open_opts(&dest, clone_options())?;
            check_clone_paths(&repo, &dest)?;
            Ok(CloneOutcome {
                repo,
                directory: dest,
                branch,
            })
        }
        Err(error) => {
            if same_directory(&container, &container_identity)
                && same_directory(&stage, &stage_identity)
            {
                let _ = std::fs::remove_dir_all(&container);
            }
            Err(error)
        }
    }
}
