//! Literal, repository-relative path selection.

use crate::{Error, Result, commit};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

#[allow(dead_code)]
pub(crate) fn resolve_specs(
    root: &Path,
    cwd: &Path,
    specs: &[PathBuf],
) -> Result<Vec<(String, String)>> {
    let mut resolved = Vec::new();
    for spec in specs {
        let display = spec
            .to_str()
            .ok_or_else(|| Error::msg(format!("'{}' is not valid UTF-8", spec.display())))?;
        resolved.push((display.to_owned(), commit::repo_relative(root, cwd, spec)?));
    }
    Ok(resolved)
}

#[allow(dead_code)]
pub(crate) fn select<'a>(
    specs: &[(String, String)],
    paths: impl IntoIterator<Item = &'a String>,
    strict: bool,
) -> Result<BTreeSet<String>> {
    let paths: Vec<_> = paths.into_iter().collect();
    let mut selected = BTreeSet::new();
    for (original, spec) in specs {
        let mut matched = false;
        for path in &paths {
            if commit::matches(spec, path) {
                matched = true;
                selected.insert((*path).clone());
            }
        }
        if strict && !matched {
            return Err(Error::msg(format!(
                "pathspec '{original}' did not match any file(s) known to git"
            )));
        }
    }
    Ok(selected)
}
