//! Local tag operations.
use crate::{Error, Result, commit};
use gix::prelude::ObjectIdExt;
use gix::refs::transaction::{Change, PreviousValue, RefEdit, RefLog};

fn name(name: &str) -> Result<gix::refs::FullName> {
    gix::refs::FullName::try_from(format!("refs/tags/{name}"))
        .map_err(|_| Error::msg(format!("'{name}' is not a valid tag name")))
}

/// List local tags in bytewise order.
///
/// # Errors
/// Returns an error if a reference cannot be read.
pub fn tags(repo: &gix::Repository) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for reference in repo.references()?.tags()? {
        let reference = reference?;
        names.push(reference.name().shorten().to_string());
    }
    names.sort();
    Ok(names)
}

/// Create a lightweight or annotated tag. Returns an update message when replaced.
///
/// # Errors
/// Returns an error for invalid names, duplicate tags, invalid revisions or missing identity.
pub fn create_tag(
    repo: &gix::Repository,
    tag: &str,
    revision: Option<&str>,
    message: Option<&str>,
    force: bool,
) -> Result<Option<String>> {
    let full = name(tag)?;
    let old = repo
        .try_find_reference(full.as_ref())?
        .map(|r| r.id().detach());
    if old.is_some() && !force {
        return Err(Error::msg(format!("tag '{tag}' already exists")));
    }
    let id = repo.rev_parse_single(revision.unwrap_or("HEAD"))?;
    let kind = id.object()?.kind;
    let constraint = if force {
        PreviousValue::Any
    } else {
        PreviousValue::MustNotExist
    };
    let new = if let Some(message) = message {
        let tagger = repo
            .committer()
            .ok_or_else(|| Error::msg("no committer identity configured"))??;
        repo.tag(
            tag,
            id,
            kind,
            Some(tagger),
            commit::finish_message(message),
            constraint,
        )?
        .id()
        .detach()
    } else {
        repo.tag_reference(tag, id, constraint)?.id().detach()
    };
    Ok(old
        .filter(|old| *old != new)
        .map(|old| format!("Updated tag '{tag}' (was {})", old.to_hex_with_len(7))))
}

/// Delete a tag and return the old abbreviated object id.
///
/// # Errors
/// Returns an error if the tag cannot be deleted.
pub fn delete_tag(repo: &gix::Repository, tag: &str) -> Result<String> {
    let edits = repo.edit_reference(RefEdit {
        name: name(tag)?,
        deref: false,
        change: Change::Delete {
            expected: PreviousValue::MustExist,
            log: RefLog::AndReference,
        },
    })?;
    let id = edits
        .first()
        .and_then(|edit| edit.change.previous_value())
        .and_then(|target| match target {
            gix::refs::TargetRef::Object(id) => Some(id.to_owned()),
            gix::refs::TargetRef::Symbolic(_) => None,
        })
        .ok_or_else(|| Error::msg("tag has no object target"))?;
    Ok(format!(
        "Deleted tag '{tag}' (was {})",
        id.attach(repo).shorten()?
    ))
}
