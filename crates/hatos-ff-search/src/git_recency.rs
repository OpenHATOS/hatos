//! Git commit recency scoring on pure Rust `gix`.
//!
//! HATOS: upstream walks commits and diffs with libgit2 (C code). This version
//! uses `gix` and scores the same way. See `HATOS-CHANGES.md` for differences.

use crate::git::Repository;
use ahash::AHashMap;
use gix::bstr::ByteSlice;
use std::path::Path;

#[derive(Debug, Clone, Copy)]
pub struct GitRecencyConfig {
    pub enabled: bool,
    pub max_commits: usize,
    pub max_files_per_commit: usize,
}

impl Default for GitRecencyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_commits: 10,
            // Ignore commits that touched every single file in the repo
            max_files_per_commit: 50,
        }
    }
}

const MAX_COMMITS_HARD_CAP: usize = 128;

// Computes per file recency bonuses
pub(crate) fn compute_git_recency(
    repo: &Repository,
    config: &GitRecencyConfig,
    base_path: &Path,
) -> Option<AHashMap<String, i16>> {
    if !config.enabled || config.max_commits == 0 {
        return None;
    }
    let repo = repo.inner();

    // Unborn/orphan HEAD: there is no window to compute from.
    let head = repo.head_id().ok()?.detach();
    let head_branch = repo
        .head_name()
        .ok()
        .flatten()
        .map(|name| name.shorten().to_string());

    let subdir = base_path_within_repo(repo, base_path);
    let max_commits = config.max_commits.min(MAX_COMMITS_HARD_CAP);

    // only if we can resolve default branch (master, main) attempt to use the recency
    let mut hidden = None;
    if let Some((base_branch, base)) = resolve_base_branch(repo)
        && head_branch.as_deref() != Some(base_branch.as_str())
        && let Ok(Some(merge_base)) = repo.merge_base(head, base)
        && let merge_base = merge_base.detach()
        && merge_base != head
    {
        hidden = Some(merge_base);
    }

    let mut walk = repo.rev_walk([head]);
    if let Some(hidden) = hidden {
        walk = walk.with_hidden([hidden]);
    }
    let walk = walk
        .sorting(gix::revision::walk::Sorting::ByCommitTime(
            gix::traverse::commit::simple::CommitTimeOrder::NewestFirst,
        ))
        .all()
        .ok()?;

    let mut scores: AHashMap<String, i16> = AHashMap::new();
    let mut qualifying = 0usize;
    // Bounds total walked commits so histories full of skipped (merge/bulk)
    // commits can't turn the walk into a full history scan.
    let walk_budget = (max_commits * 5).max(64);

    for info in walk.take(walk_budget) {
        if qualifying >= max_commits {
            break;
        }
        let Ok(info) = info else { continue };
        let Ok(commit) = repo.find_commit(info.id) else {
            continue;
        };

        // if merge commit
        let mut parents = commit.parent_ids();
        let first_parent = parents.next();
        if parents.next().is_some() {
            continue;
        }

        let Ok(tree) = commit.tree() else { continue };
        let parent_tree = match first_parent {
            Some(parent) => match repo.find_commit(parent).and_then(|c| Ok(c.tree()?)) {
                Ok(tree) => tree,
                Err(_) => continue,
            },
            None => repo.empty_tree(),
        };

        let Some(paths) = changed_paths(repo, &parent_tree, &tree, config.max_files_per_commit)
        else {
            continue;
        };

        for repo_relative in paths {
            // Fold repo-relative down to base_path-relative when indexing a subdir
            let relative_path = match subdir.as_deref() {
                Some(subdir) => match repo_relative
                    .strip_prefix(subdir)
                    .and_then(|rest| rest.strip_prefix('/'))
                {
                    Some(rest) => rest.to_owned(),
                    None => continue,
                },
                None => repo_relative,
            };

            // get-before-insert keeps repeat participations allocation-free
            if let Some(count) = scores.get_mut(&relative_path) {
                *count = count.saturating_add(1);
            } else {
                scores.insert(relative_path, 1);
            }
        }

        qualifying += 1;
    }

    tracing::debug!(
        files_scored = scores.len(),
        commits_analyzed = qualifying,
        "git recency computed"
    );

    Some(scores)
}

// Paths of files (not trees) added, removed or changed between two trees, or
// `None` when more than `max_files` changed.
fn changed_paths(
    repo: &gix::Repository,
    old: &gix::Tree<'_>,
    new: &gix::Tree<'_>,
    max_files: usize,
) -> Option<Vec<String>> {
    use gix::object::tree::diff::Change;

    let mut paths = Vec::new();
    let mut too_many = false;
    let mut platform = old.changes().ok()?;
    platform.options(|options| {
        options.track_rewrites(None);
    });
    let result = platform.for_each_to_obtain_tree(new, |change| {
        let (location, is_file) = match &change {
            Change::Addition {
                location,
                entry_mode,
                ..
            }
            | Change::Deletion {
                location,
                entry_mode,
                ..
            }
            | Change::Modification {
                location,
                entry_mode,
                ..
            } => (location, !entry_mode.is_tree()),
            Change::Rewrite {
                location,
                entry_mode,
                ..
            } => (location, !entry_mode.is_tree()),
        };
        if is_file {
            paths.push(location.to_str_lossy().into_owned());
            if paths.len() > max_files {
                too_many = true;
                return Ok(std::ops::ControlFlow::Break(()));
            }
        }
        Ok(std::ops::ControlFlow::Continue(()))
    });
    let _ = repo;
    if too_many || result.is_err() {
        return None;
    }
    Some(paths)
}

fn base_path_within_repo(repo: &gix::Repository, base_path: &Path) -> Option<String> {
    let workdir = crate::path_utils::normalize(repo.workdir()?.to_path_buf());
    let subdir = base_path.strip_prefix(workdir).ok()?;
    let subdir = crate::path_utils::to_canonical_slashes(&subdir.to_string_lossy()).into_owned();
    (!subdir.is_empty()).then_some(subdir)
}

// The branch feature work is measured against: `origin/HEAD`, else
// `init.defaultBranch` when configured, else `main`, else `master`.
fn resolve_base_branch(repo: &gix::Repository) -> Option<(String, gix::ObjectId)> {
    let remote_head = repo
        .try_find_reference("refs/remotes/origin/HEAD")
        .ok()
        .flatten()
        .and_then(|reference| match reference.target() {
            gix::refs::TargetRef::Symbolic(name) => name
                .as_bstr()
                .to_str()
                .ok()?
                .strip_prefix("refs/remotes/origin/")
                .map(str::to_owned),
            gix::refs::TargetRef::Object(_) => None,
        });

    let configured = repo
        .config_snapshot()
        .string("init.defaultBranch")
        .map(|name| name.to_string())
        .filter(|name| !name.is_empty());

    remote_head
        .as_deref()
        .into_iter()
        .chain(configured.as_deref())
        .chain(["main", "master"])
        .find_map(|branch| {
            // prefer remote branches
            let id = [
                format!("refs/remotes/origin/{branch}"),
                format!("refs/heads/{branch}"),
            ]
            .into_iter()
            .find_map(|name| {
                let mut reference = repo.try_find_reference(name.as_str()).ok().flatten()?;
                reference.peel_to_id().ok().map(gix::Id::detach)
            })?;
            Some((branch.to_owned(), id))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git is installed");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn commit(dir: &Path, files: &[(&str, &str)], message: &str) {
        for (name, body) in files {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", message]);
    }

    #[test]
    fn counts_recent_commits_per_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        git(p, &["init", "-q", "-b", "main"]);
        commit(p, &[("a.txt", "1"), ("b.txt", "1")], "one");
        commit(p, &[("a.txt", "2")], "two");
        commit(p, &[("a.txt", "3"), ("src/c.txt", "1")], "three");

        let repo = Repository::open(p).unwrap();
        let workdir = crate::path_utils::normalize(repo.workdir().unwrap().to_path_buf());
        let scores = compute_git_recency(&repo, &GitRecencyConfig::default(), &workdir).unwrap();
        assert_eq!(scores["a.txt"], 3);
        assert_eq!(scores["b.txt"], 1);
        assert_eq!(scores["src/c.txt"], 1);

        // A subdirectory base path re-roots the keys and drops other files.
        let scores =
            compute_git_recency(&repo, &GitRecencyConfig::default(), &workdir.join("src")).unwrap();
        assert_eq!(scores.len(), 1);
        assert_eq!(scores["c.txt"], 1);
    }

    #[test]
    fn skips_bulk_commits_and_respects_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        git(p, &["init", "-q", "-b", "main"]);
        commit(p, &[("a.txt", "1")], "one");
        let bulk: Vec<(String, &str)> = (0..5).map(|i| (format!("f{i}.txt"), "x")).collect();
        let bulk: Vec<(&str, &str)> = bulk.iter().map(|(n, b)| (n.as_str(), *b)).collect();
        commit(p, &bulk, "bulk");

        let repo = Repository::open(p).unwrap();
        let workdir = crate::path_utils::normalize(repo.workdir().unwrap().to_path_buf());
        let config = GitRecencyConfig {
            max_files_per_commit: 3,
            ..Default::default()
        };
        let scores = compute_git_recency(&repo, &config, &workdir).unwrap();
        assert_eq!(scores.len(), 1);
        assert_eq!(scores["a.txt"], 1);

        let off = GitRecencyConfig {
            enabled: false,
            ..Default::default()
        };
        assert!(compute_git_recency(&repo, &off, &workdir).is_none());
    }

    #[test]
    fn feature_branch_only_counts_its_own_commits() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        git(p, &["init", "-q", "-b", "main"]);
        commit(p, &[("base.txt", "1")], "base");
        git(p, &["checkout", "-q", "-b", "feature"]);
        commit(p, &[("feat.txt", "1")], "feature");

        let repo = Repository::open(p).unwrap();
        let workdir = crate::path_utils::normalize(repo.workdir().unwrap().to_path_buf());
        let scores = compute_git_recency(&repo, &GitRecencyConfig::default(), &workdir).unwrap();
        assert_eq!(scores.len(), 1);
        assert_eq!(scores["feat.txt"], 1);
    }

    #[test]
    fn unborn_head_has_no_scores() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        let repo = Repository::open(dir.path()).unwrap();
        assert!(compute_git_recency(&repo, &GitRecencyConfig::default(), dir.path()).is_none());
    }
}
