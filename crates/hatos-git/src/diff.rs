//! `hgit diff`: unified diffs of the working tree or the staged changes.

use crate::commit::{matches, repo_relative};
use crate::{Change, Error, Result, status, workdir};
use gix::bstr::{BString, ByteSlice};
use gix::diff::blob::{
    Algorithm, InternedInput, UnifiedDiff, diff_with_slider_heuristics,
    sources::byte_lines,
    unified_diff::{ConsumeBinaryHunk, ContextSize},
};
use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
};

pub(crate) struct Side {
    bytes: Vec<u8>,
    executable: bool,
    id: gix::ObjectId,
}

/// Git omits a hunk length of 1 (`@@ -1 +0,0 @@`, not `@@ -1,1 +1,0 @@`) and
/// starts an empty side at line 0.
fn shorten_hunk_headers(hunks: &str) -> String {
    fn range(text: &str) -> String {
        match text.split_once(',') {
            Some((start, "1")) => start.to_owned(),
            // An empty side (a new or deleted file) starts at line 0.
            Some((_, "0")) => "0,0".to_owned(),
            _ => text.to_owned(),
        }
    }
    let mut out = String::with_capacity(hunks.len());
    for line in hunks.split_inclusive('\n') {
        let rewritten = line
            .strip_prefix("@@ -")
            .and_then(|rest| rest.strip_suffix(" @@\n"))
            .and_then(|rest| rest.split_once(" +"))
            .map(|(old, new)| format!("@@ -{} +{} @@\n", range(old), range(new)));
        out.push_str(rewritten.as_deref().unwrap_or(line));
    }
    out
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8000).any(|b| *b == 0)
}

// Encode repository-controlled text before it reaches a terminal. Newlines in
// diff hunks are structural; path newlines must never introduce output lines.
pub(crate) fn terminal_safe(text: &str, preserve_newlines: bool) -> String {
    use std::fmt::Write;
    let mut safe = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '\n' && preserve_newlines {
            safe.push(ch);
        } else if ch.is_control() {
            let _ = write!(safe, "\\u{{{:04x}}}", u32::from(ch));
        } else {
            safe.push(ch);
        }
    }
    safe
}

pub(crate) fn render(path: &str, old: Option<&Side>, new: Option<&Side>) -> Result<String> {
    if let (Some(old), Some(new)) = (old, new)
        && old.id == new.id
        && old.executable == new.executable
    {
        return Ok(String::new());
    }
    let path = terminal_safe(path, false);
    let mode = |side: &Side| if side.executable { "100755" } else { "100644" };
    let mut out = String::new();
    writeln!(out, "diff --git a/{path} b/{path}")?;
    match (old, new) {
        (None, Some(new)) => writeln!(out, "new file mode {}", mode(new))?,
        (Some(old), None) => writeln!(out, "deleted file mode {}", mode(old))?,
        (Some(old), Some(new)) if old.executable != new.executable => {
            writeln!(out, "old mode {}\nnew mode {}", mode(old), mode(new))?;
        }
        _ => {}
    }
    let null = gix::ObjectId::null(gix::hash::Kind::Sha1);
    let short = |id: gix::ObjectId| id.to_hex_with_len(7).to_string();
    if old.is_none_or(|o| new.is_none_or(|n| o.id != n.id)) {
        let suffix = match (old, new) {
            (Some(old), Some(new)) if old.executable == new.executable => {
                format!(" {}", mode(new))
            }
            _ => String::new(),
        };
        writeln!(
            out,
            "index {}..{}{suffix}",
            short(old.map_or(null, |s| s.id)),
            short(new.map_or(null, |s| s.id)),
        )?;
    }
    let empty = Vec::new();
    let old_bytes = old.map_or(&empty, |s| &s.bytes);
    let new_bytes = new.map_or(&empty, |s| &s.bytes);
    if old_bytes == new_bytes {
        return Ok(out);
    }
    if is_binary(old_bytes) || is_binary(new_bytes) {
        let left = if old.is_some() {
            format!("a/{path}")
        } else {
            "/dev/null".to_owned()
        };
        let right = if new.is_some() {
            format!("b/{path}")
        } else {
            "/dev/null".to_owned()
        };
        writeln!(out, "Binary files {left} and {right} differ")?;
        return Ok(out);
    }
    match old {
        Some(_) => writeln!(out, "--- a/{path}")?,
        None => writeln!(out, "--- /dev/null")?,
    }
    match new {
        Some(_) => writeln!(out, "+++ b/{path}")?,
        None => writeln!(out, "+++ /dev/null")?,
    }
    let input = InternedInput::new(byte_lines(old_bytes), byte_lines(new_bytes));
    let diff = diff_with_slider_heuristics(Algorithm::Histogram, &input);
    let hunks: BString = UnifiedDiff::new(
        &diff,
        &input,
        ConsumeBinaryHunk::new(BString::default(), "\n"),
        ContextSize::symmetrical(3),
    )
    .consume()?;
    out.push_str(&terminal_safe(
        &shorten_hunk_headers(&hunks.to_str_lossy()),
        true,
    ));
    Ok(out)
}

pub(crate) fn blob_side(
    repo: &gix::Repository,
    id: gix::ObjectId,
    executable: bool,
) -> Result<Side> {
    Ok(Side {
        bytes: repo.find_blob(id)?.data.clone(),
        executable,
        id,
    })
}

pub(crate) fn worktree_side(
    repo: &gix::Repository,
    worktree: &crate::worktree::Worktree,
    path: &str,
) -> Result<Option<Side>> {
    let Some((bytes, executable)) = worktree.read_entry(path)? else {
        return Ok(None);
    };
    let id = gix::objs::compute_hash(repo.object_hash(), gix::object::Kind::Blob, &bytes)?;
    Ok(Some(Side {
        bytes,
        executable,
        id,
    }))
}

/// Unified diff of unstaged changes (index to working tree), or with `cached`
/// of staged changes (HEAD to index). `specs` limit the paths; an empty list
/// means everything. Untracked files are not shown, as in `git diff`.
///
/// # Errors
///
/// Returns an error if a path lies outside the repository or objects cannot be read.
pub fn diff(repo: &gix::Repository, cached: bool, specs: &[PathBuf], cwd: &Path) -> Result<String> {
    let root = workdir(repo)?;
    let cwd = std::fs::canonicalize(cwd)?;
    let mut limits = specs
        .iter()
        .map(|spec| repo_relative(&root, &cwd, spec))
        .collect::<Result<Vec<_>>>()?;
    if limits.is_empty() {
        limits.push(String::new());
    }
    let index = repo.open_index().ok();
    if let Some(index) = &index {
        for entry in index.entries() {
            let path = entry.path(index);
            let name = path.to_str().map_err(|_| {
                Error::msg(format!(
                    "'{}' is not valid UTF-8",
                    terminal_safe(&path.to_string(), false)
                ))
            })?;
            if entry.mode == gix::index::entry::Mode::COMMIT
                && limits.iter().any(|limit| matches(limit, name))
            {
                return Err(Error::msg(format!(
                    "'{}' is a submodule (not supported)",
                    terminal_safe(name, false)
                )));
            }
        }
    }
    let head_tree = repo
        .head_commit()
        .ok()
        .and_then(|commit| commit.tree().ok());

    let from_index = |path: &str| -> Result<Option<Side>> {
        let Some(entry) = index.as_ref().and_then(|i| i.entry_by_path(path.into())) else {
            return Ok(None);
        };
        let executable = entry.mode == gix::index::entry::Mode::FILE_EXECUTABLE;
        blob_side(repo, entry.id, executable).map(Some)
    };
    let from_head = |path: &str| -> Result<Option<Side>> {
        let Some(tree) = head_tree.as_ref() else {
            return Ok(None);
        };
        let Some(entry) = tree.lookup_entry_by_path(path)? else {
            return Ok(None);
        };
        let executable = entry.mode().kind() == gix::object::tree::EntryKind::BlobExecutable;
        blob_side(repo, entry.object_id(), executable).map(Some)
    };

    let worktree = crate::worktree::Worktree::open(&root)?;
    let mut output = String::new();
    for entry in status(repo)? {
        if !limits.iter().any(|limit| matches(limit, &entry.path)) {
            continue;
        }
        let (old, new) = if cached {
            if entry.staged.is_none() {
                continue;
            }
            (from_head(&entry.path)?, from_index(&entry.path)?)
        } else {
            if !matches!(
                entry.unstaged,
                Some(Change::Modified | Change::Deleted | Change::TypeChange)
            ) {
                continue;
            }
            let new = worktree_side(repo, &worktree, &entry.path)?;
            (from_index(&entry.path)?, new)
        };
        if old.is_none() && new.is_none() {
            return Err(Error::msg(format!(
                "cannot read '{}'",
                terminal_safe(&entry.path, false)
            )));
        }
        output.push_str(&render(&entry.path, old.as_ref(), new.as_ref())?);
    }
    Ok(output)
}

#[cfg(test)]
mod terminal_tests {
    use super::*;

    #[test]
    fn diff_escapes_controls_in_paths_and_content() {
        let side = Side {
            bytes: b"hello\x1b]0;title\x07\rworld\n".to_vec(),
            executable: false,
            id: gix::ObjectId::from_hex(b"1111111111111111111111111111111111111111").unwrap(),
        };
        let rendered = render("evil\n\x1b[31m", None, Some(&side)).unwrap();
        assert!(rendered.contains("evil\\u{000a}\\u{001b}[31m"));
        assert!(rendered.contains("hello\\u{001b}]0;title\\u{0007}\\u{000d}world\n"));
        assert!(!rendered.contains('\x1b'));
        assert!(!rendered.contains('\r'));
    }

    #[test]
    fn binary_diff_escapes_controlled_paths() {
        let side = Side {
            bytes: vec![0],
            executable: false,
            id: gix::ObjectId::from_hex(b"1111111111111111111111111111111111111111").unwrap(),
        };
        let rendered = render("x\x7f", None, Some(&side)).unwrap();
        assert!(rendered.contains("Binary files /dev/null and b/x\\u{007f} differ"));
    }

    #[test]
    fn worktree_side_uses_descriptor_relative_read() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let repo = gix::init(tmp.path()).unwrap();
        std::fs::write(tmp.path().join("script.sh"), b"echo hi\n").unwrap();
        std::fs::set_permissions(
            tmp.path().join("script.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::os::unix::fs::symlink("target-path", tmp.path().join("link")).unwrap();
        std::fs::write(outside.path().join("secret"), b"nope").unwrap();
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("escape")).unwrap();

        let worktree = crate::worktree::Worktree::open(tmp.path()).unwrap();
        let script = worktree_side(&repo, &worktree, "script.sh")
            .unwrap()
            .unwrap();
        assert_eq!(script.bytes, b"echo hi\n");
        assert!(script.executable);

        let link = worktree_side(&repo, &worktree, "link").unwrap().unwrap();
        assert_eq!(link.bytes, b"target-path");
        assert!(!link.executable);

        assert!(
            worktree_side(&repo, &worktree, "missing")
                .unwrap()
                .is_none()
        );
        assert!(worktree_side(&repo, &worktree, "escape/secret").is_err());
    }
}
