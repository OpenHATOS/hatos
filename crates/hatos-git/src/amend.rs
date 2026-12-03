//! Rewrite the current commit while retaining its author and parents.
use crate::{Error, Result, commit};
use gix::{
    bstr::ByteSlice,
    refs::{
        Target,
        transaction::{PreviousValue, RefEdit},
    },
};

/// Amend HEAD using the current index and optionally a new message.
///
/// # Errors
/// Returns an error if HEAD is unborn, the index is invalid or the new commit is empty.
pub fn amend(
    repo: &gix::Repository,
    message: Option<&str>,
    allow_empty: bool,
) -> Result<(gix::ObjectId, String)> {
    let head = repo
        .head_commit()
        .map_err(|_| Error::msg("nothing to amend"))?;
    let index = commit::load_index(repo)?;
    for entry in index.entries() {
        let path = entry.path(&index);
        let name = path
            .to_str()
            .map_err(|_| Error::msg(format!("'{path}' is not valid UTF-8")))?;
        if entry.mode == gix::index::entry::Mode::COMMIT {
            return Err(Error::msg(format!(
                "'{name}' is a submodule (not supported)"
            )));
        }
    }
    let tree = commit::tree_from_index(repo, &index)?;
    let mut object = head.decode()?.to_owned()?;
    if !allow_empty && object.parents.len() <= 1 {
        let parent_tree = if let Some(parent) = object.parents.first() {
            repo.find_commit(*parent)?.tree_id()?.detach()
        } else {
            gix::ObjectId::empty_tree(repo.object_hash())
        };
        if tree == parent_tree {
            return Err(Error::msg("would make it empty"));
        }
    }
    object.tree = tree;
    object.committer = repo
        .committer()
        .ok_or_else(|| Error::msg("no committer identity configured"))??
        .to_owned()?;
    if let Some(message) = message {
        object.message = commit::finish_message(message).into();
        object.encoding = None;
    }
    object.extra_headers.clear();
    let subject = object
        .message
        .to_str_lossy()
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    let id = repo.write_object(&object)?.detach();
    repo.edit_reference(
        RefEdit::update(
            "HEAD".try_into().map_err(|_| Error::msg("invalid HEAD"))?,
            id,
            PreviousValue::MustExistAndMatch(Target::Object(head.id)),
            format!("commit (amend): {subject}"),
        )
        .with_deref(true),
    )?;
    Ok((id, subject))
}
