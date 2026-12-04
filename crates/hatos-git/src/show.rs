//! Render Git objects in the default show format.
use crate::{Error, Result, revdiff};
use gix::bstr::ByteSlice;
use std::io::Write;

fn indented(out: &mut Vec<u8>, message: &[u8]) {
    for line in message.trim_ascii_end().split(|byte| *byte == b'\n') {
        out.extend_from_slice(b"    ");
        out.extend_from_slice(line);
        out.push(b'\n');
    }
}

/// Render a commit, tag, tree or blob as bytes.
///
/// # Errors
/// Returns an error when a revision or object cannot be read.
pub fn show(repo: &gix::Repository, revision: Option<&str>) -> Result<Vec<u8>> {
    let spec = revision.unwrap_or("HEAD");
    let mut id = repo.rev_parse_single(spec)?.detach();
    let mut out = Vec::new();
    loop {
        let object = repo.find_object(id)?;
        match object.kind {
            gix::object::Kind::Blob => {
                out.extend_from_slice(&object.data);
                break;
            }
            gix::object::Kind::Tree => {
                let tree = object.into_tree();
                writeln!(out, "tree {spec}\n")?;
                for entry in tree.iter() {
                    let entry = entry?;
                    let name = entry.filename().to_str().map_err(|_| {
                        Error::msg(format!("'{}' is not valid UTF-8", entry.filename()))
                    })?;
                    if entry.mode().is_commit() {
                        return Err(Error::msg(format!(
                            "'{name}' is a submodule (not supported)"
                        )));
                    }
                    writeln!(
                        out,
                        "{name}{}",
                        if entry.mode().is_tree() { "/" } else { "" }
                    )?;
                }
                break;
            }
            gix::object::Kind::Tag => {
                let tag = object.into_tag();
                let data = tag.decode()?;
                writeln!(out, "tag {}", data.name)?;
                if let Some(tagger) = tag.tagger()? {
                    writeln!(out, "Tagger: {} <{}>", tagger.name, tagger.email)?;
                    writeln!(
                        out,
                        "Date:   {}",
                        tagger.time()?.format(gix::date::time::format::DEFAULT)?
                    )?;
                }
                writeln!(out)?;
                out.extend_from_slice(data.message);
                if !data.message.ends_with(b"\n") {
                    writeln!(out)?;
                }
                writeln!(out)?;
                id = tag.target_id()?.detach();
            }
            gix::object::Kind::Commit => {
                let commit = object.into_commit();
                writeln!(out, "commit {}", commit.id)?;
                let parents: Vec<_> = commit.parent_ids().collect();
                if parents.len() > 1 {
                    write!(out, "Merge:")?;
                    for parent in &parents {
                        write!(out, " {}", parent.shorten()?)?;
                    }
                    writeln!(out)?;
                }
                let author = commit.author()?;
                writeln!(out, "Author: {} <{}>", author.name, author.email)?;
                writeln!(
                    out,
                    "Date:   {}\n",
                    author.time()?.format(gix::date::time::format::DEFAULT)?
                )?;
                indented(&mut out, commit.message_raw()?.as_ref());
                if parents.len() <= 1 {
                    let before = parents.first().map_or_else(
                        || gix::ObjectId::empty_tree(repo.object_hash()),
                        |id| id.detach(),
                    );
                    let diff = revdiff::tree_diff(repo, before, commit.tree_id()?.detach())?;
                    if !diff.is_empty() {
                        writeln!(out)?;
                        out.extend_from_slice(diff.as_bytes());
                    }
                }
                break;
            }
        }
    }
    Ok(out)
}
