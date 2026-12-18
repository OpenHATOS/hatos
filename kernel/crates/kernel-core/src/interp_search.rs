//! Fallback lookup for an ELF interpreter that is missing at its `PT_INTERP` path (ADR 0008,
//! contract K24 in `specs/001-firefox-on-hatos/contracts/kernel-abi.md`).
//!
//! A relocated package carries a program and its loader in a directory of its own. The program's
//! `PT_INTERP` names the loader's path in the base image, which the guest does not have. When the
//! absolute path does not exist, the kernel tries the candidates from [`fallback_candidates`], in
//! order, and stops at the first one that exists. The absolute path itself is tried first by the
//! caller and is not part of this list.
//!
//! The search is bounded:
//!
//! - The candidates are `<program dir>/<name>` and `<program dir>/../lib/<name>`, where `<name>` is
//!   the last component of `PT_INTERP`. Nothing else is searched, and the search goes up one
//!   directory at most.
//! - A program directly under `/` gets only `/<name>`. A program in a top-level directory (its
//!   directory is `/x`) gets no sibling candidate, so `/lib` is never named.
//! - A program path or interpreter name with an empty, `.` or `..` component gets no candidates. So
//!   does a relative program path. A candidate of 4095 bytes or more is skipped.
//!
//! This module is pure path logic. It does not look at files. The kernel checks each candidate
//! with the same rules as the absolute path, except that the final component is not followed when
//! it is a symbolic link.

extern crate alloc;

use alloc::{string::String, vec::Vec};

/// The longest candidate path, in bytes, not counting the NUL that ends it (`PATH_MAX` - 1).
pub const MAX_CANDIDATE_LEN: usize = 4095;

/// The fallback candidates for a program at `program` whose `PT_INTERP` is `interpreter`, in the
/// order to try them. `program` is the resolved absolute path of the program. `interpreter` is the
/// absolute path from `PT_INTERP`, without its NUL.
///
/// Returns an empty list when no fallback applies.
#[must_use]
pub fn fallback_candidates(program: &str, interpreter: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    let Some(name) = interpreter_name(interpreter) else {
        return candidates;
    };
    let Some((dir, parent)) = program_directories(program) else {
        return candidates;
    };
    push_fitting(&mut candidates, join(&dir, name));
    if let Some(parent) = parent {
        push_fitting(&mut candidates, format_lib(&parent, name));
    }
    candidates
}

/// The last component of an absolute `PT_INTERP`, or `None` when it has no usable name.
fn interpreter_name(interpreter: &str) -> Option<&str> {
    if !interpreter.starts_with('/') {
        return None;
    }
    let name = interpreter
        .rsplit_once('/')
        .map_or(interpreter, |(_, name)| name);
    (!name.is_empty() && name != "." && name != "..").then_some(name)
}

/// The directory of `program` and, when it has one, the directory above that. The second value is
/// `None` for a program in a top-level directory and for a program directly under `/`.
fn program_directories(program: &str) -> Option<(String, Option<String>)> {
    let rest = program.strip_prefix('/')?;
    if rest
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return None;
    }
    let (dir, _) = program.rsplit_once('/')?;
    let dir = if dir.is_empty() { "/" } else { dir };
    // The parent of `/a/b` is `/a`. The parent of `/a` would be `/`, which is not searched.
    let parent = dir
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .filter(|parent| !parent.is_empty())
        .map(String::from);
    Some((String::from(dir), parent))
}

/// `dir` joined with `name`, without a doubled slash at `/`.
fn join(dir: &str, name: &str) -> String {
    if dir == "/" {
        alloc::format!("/{name}")
    } else {
        alloc::format!("{dir}/{name}")
    }
}

/// `<parent>/lib/<name>`.
fn format_lib(parent: &str, name: &str) -> String {
    alloc::format!("{parent}/lib/{name}")
}

fn push_fitting(candidates: &mut Vec<String>, path: String) {
    if path.len() <= MAX_CANDIDATE_LEN {
        candidates.push(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidates(program: &str, interpreter: &str) -> Vec<String> {
        fallback_candidates(program, interpreter)
    }

    #[test]
    fn beside_the_program_comes_before_the_sibling_lib() {
        assert_eq!(
            candidates("/mnt/a/bin/firefox-esr", "/lib/ld-musl-x86_64.so.1"),
            vec![
                String::from("/mnt/a/bin/ld-musl-x86_64.so.1"),
                String::from("/mnt/a/lib/ld-musl-x86_64.so.1"),
            ]
        );
    }

    #[test]
    fn the_package_layout_finds_the_loader_beside_the_binary_and_in_lib() {
        let program = "/var/lib/hatos/rack/objects/abc/payload/firefox-esr/firefox-esr";
        assert_eq!(
            candidates(program, "/lib/ld-musl-x86_64.so.1"),
            vec![
                String::from(
                    "/var/lib/hatos/rack/objects/abc/payload/firefox-esr/ld-musl-x86_64.so.1"
                ),
                String::from("/var/lib/hatos/rack/objects/abc/payload/lib/ld-musl-x86_64.so.1"),
            ]
        );
    }

    #[test]
    fn the_search_goes_up_one_directory_only() {
        assert_eq!(
            candidates("/a/b/c/prog", "/lib/ld.so"),
            vec![String::from("/a/b/c/ld.so"), String::from("/a/b/lib/ld.so")]
        );
    }

    #[test]
    fn a_program_in_a_top_level_directory_gets_no_sibling_so_lib_is_never_named() {
        assert_eq!(
            candidates("/a/prog", "/lib/ld.so"),
            vec![String::from("/a/ld.so")]
        );
    }

    #[test]
    fn a_program_directly_under_root_gets_only_the_root_candidate() {
        assert_eq!(
            candidates("/prog", "/lib/ld.so"),
            vec![String::from("/ld.so")]
        );
    }

    #[test]
    fn a_program_under_a_base_bin_directory_gets_the_base_lib_as_its_sibling() {
        // Accepted and documented in ADR 0008: the base lib directory is read-only.
        assert_eq!(
            candidates("/usr/bin/x", "/lib/ld.so"),
            vec![
                String::from("/usr/bin/ld.so"),
                String::from("/usr/lib/ld.so")
            ]
        );
    }

    #[test]
    fn only_the_basename_of_the_interpreter_is_used() {
        assert_eq!(
            candidates("/data/app/prog", "/usr/lib/x/ld-k24.so.1"),
            vec![
                String::from("/data/app/ld-k24.so.1"),
                String::from("/data/lib/ld-k24.so.1")
            ]
        );
    }

    #[test]
    fn a_relative_or_malformed_program_path_gets_no_fallback() {
        for program in [
            "prog", "", "/", "/a/", "/a//b", "/a/./b", "/a/../b", "/a/b/..",
        ] {
            assert!(candidates(program, "/lib/ld.so").is_empty(), "{program:?}");
        }
    }

    #[test]
    fn an_interpreter_without_a_usable_name_gets_no_fallback() {
        for interpreter in ["lib/ld.so", "/lib/", "/lib/.", "/lib/..", "/", ""] {
            assert!(
                candidates("/a/b/prog", interpreter).is_empty(),
                "{interpreter:?}"
            );
        }
    }

    #[test]
    fn a_candidate_longer_than_path_max_is_skipped_and_a_shorter_one_is_kept() {
        let long_dir = alloc::format!("/{}", "d".repeat(4090));
        let program = alloc::format!("{long_dir}/prog");
        // The beside candidate is 1 + 4090 + 1 + len("ld.so") = 4097 bytes: too long. There is no
        // sibling candidate, because the directory's parent is the root.
        assert_eq!(candidates(&program, "/lib/ld.so"), Vec::<String>::new());

        let shorter = alloc::format!("/{}/x/prog", "d".repeat(4000));
        let kept = candidates(&shorter, "/lib/ld.so");
        assert_eq!(kept.len(), 2, "both candidates fit: {kept:?}");
        assert!(kept.iter().all(|path| path.len() <= MAX_CANDIDATE_LEN));
    }

    #[test]
    fn no_candidate_contains_a_dot_component() {
        for program in ["/a/b/prog", "/x/prog", "/p/q/r/s/prog"] {
            for path in candidates(program, "/lib/ld.so") {
                assert!(
                    !path.split('/').any(|part| part == "." || part == ".."),
                    "{path}"
                );
            }
        }
    }
}
