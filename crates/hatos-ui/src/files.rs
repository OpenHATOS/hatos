//! Read-only directory browsing and background fuzzy file search.
use crate::{env::Env, ui::State};
use std::{
    error::Error,
    fs,
    path::Path,
    sync::mpsc::{self, TryRecvError},
};

const VISIBLE_RESULTS: usize = 16;

fn directory(path: &Path) -> String {
    match fs::read_dir(path) {
        Ok(entries) => {
            let mut paths: Vec<_> = entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            paths.sort();
            paths.truncate(VISIBLE_RESULTS);
            if paths.is_empty() {
                "Directory is empty.".into()
            } else {
                paths.join("\n")
            }
        }
        Err(error) => format!("{}: {error}", path.display()),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Browse {
    List(String),
    Search { path: String, query: String },
}

fn browse(path: &str, query: &str) -> Browse {
    if query.trim().is_empty() {
        Browse::List(directory(Path::new(path)))
    } else {
        Browse::Search {
            path: path.into(),
            query: query.into(),
        }
    }
}

fn search_text(result: Result<Vec<String>, Box<dyn Error>>) -> String {
    match result {
        Ok(paths) if paths.is_empty() => "No matching files.".into(),
        Ok(paths) => paths.join("\n"),
        Err(error) => format!("Search failed: {error}"),
    }
}

fn spawn_search(path: String, query: String) -> std::io::Result<mpsc::Receiver<String>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("files-search".into())
        .spawn(move || {
            let result = search_text(hatos_ff::search(Path::new(&path), &query, VISIBLE_RESULTS));
            let _ = sender.send(result);
        })?;
    Ok(receiver)
}

pub fn install(state: &mut State, env: &Env) {
    state.path = env.files_root.to_string_lossy().into_owned();
    state.details = directory(&env.files_root);
}

pub fn start_search(
    state: &mut State,
    env: &Env,
    path: &str,
    query: &str,
) -> Option<mpsc::Receiver<String>> {
    let (path, query) = match browse(path, query) {
        Browse::List(list) => {
            state.details = list;
            return None;
        }
        Browse::Search { path, query } => (path, query),
    };
    #[cfg(test)]
    let controlled = env.search_control.as_ref().map(|control| {
        let (sender, receiver) = mpsc::channel();
        let mut control = control.borrow_mut();
        control.requests.push((path.clone(), query.clone()));
        control.pending.push_back(sender);
        receiver
    });
    #[cfg(test)]
    let worker = controlled.map_or_else(|| spawn_search(path, query), Ok);
    #[cfg(not(test))]
    let worker = {
        let _ = env;
        spawn_search(path, query)
    };
    match worker {
        Ok(receiver) => {
            state.files_searching = true;
            state.details = "Searching…".into();
            Some(receiver)
        }
        Err(error) => {
            state.details = format!("Could not start search: {error}");
            None
        }
    }
}

pub fn poll(state: &mut State, search: &mut Option<mpsc::Receiver<String>>) -> bool {
    let Some(receiver) = search else { return false };
    state.details = match receiver.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return false,
        Err(TryRecvError::Disconnected) => "Search ended unexpectedly.".into(),
    };
    state.files_searching = false;
    *search = None;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    mod positive {
        use super::*;
        #[test]
        fn blank_queries_list_the_directory() {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join("b"), "").unwrap();
            fs::write(dir.path().join("a"), "").unwrap();
            let path = dir.path().to_str().unwrap();
            assert_eq!(browse(path, ""), Browse::List("a\nb".into()));
            assert_eq!(browse(path, "   "), Browse::List("a\nb".into()));
        }
        #[test]
        fn a_query_starts_a_search_with_the_untrimmed_text() {
            assert_eq!(
                browse("/tmp", " a "),
                Browse::Search {
                    path: "/tmp".into(),
                    query: " a ".into()
                }
            );
        }
        #[test]
        fn search_text_joins_paths_by_newline() {
            assert_eq!(search_text(Ok(vec!["a".into(), "b/c".into()])), "a\nb/c");
        }
        #[test]
        fn search_text_reports_an_empty_result() {
            assert_eq!(search_text(Ok(vec![])), "No matching files.");
        }
        #[test]
        fn directory_listing_is_sorted_and_capped_at_16_entries() {
            let dir = tempfile::tempdir().unwrap();
            for i in (0..20).rev() {
                fs::write(dir.path().join(format!("{i:02}")), "").unwrap();
            }
            let expected = (0..16)
                .map(|i| format!("{i:02}"))
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(directory(dir.path()), expected);
        }
    }
    mod negative {
        use super::*;
        #[test]
        fn a_rejected_root_uses_the_wrapper_message() {
            assert_eq!(
                search_text(hatos_ff::search(Path::new("/"), "x", 16)),
                "Search failed: choose a search directory below the filesystem root"
            );
        }
        #[test]
        fn directory_reports_errors_as_text() {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("file");
            fs::write(&file, "").unwrap();
            for path in [dir.path().join("missing"), file] {
                let text = directory(&path);
                assert!(text.starts_with(&format!("{}: ", path.display())));
                assert!(text.len() > path.display().to_string().len() + 2);
            }
        }
    }
    mod robustness {
        use super::*;

        #[test]
        fn search_text_formats_errors() {
            assert_eq!(search_text(Err("boom".into())), "Search failed: boom");
        }
        #[test]
        fn an_empty_directory_has_a_message_instead_of_a_blank_listing() {
            let dir = tempfile::tempdir().unwrap();
            assert_eq!(directory(dir.path()), "Directory is empty.");
        }
    }
}
