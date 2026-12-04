//! Read-only directory browsing and background fuzzy file search.
use crate::{App, env::Env};
use slint::{ComponentHandle, Timer, TimerMode};
use std::{
    error::Error,
    fs,
    path::Path,
    rc::Rc,
    sync::mpsc::{self, TryRecvError},
    time::Duration,
};

const VISIBLE_RESULTS: usize = 16;

fn directory(path: &str) -> String {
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
        Err(error) => format!("{path}: {error}"),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Browse {
    List(String),
    Search { path: String, query: String },
}

fn browse(path: &str, query: &str) -> Browse {
    if query.trim().is_empty() {
        Browse::List(directory(path))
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

pub fn install(app: &App, env: &Env) {
    let root = env.files_root.to_string_lossy();
    app.set_files_path(root.as_ref().into());
    app.set_details(directory(&root).into());
    let timer = Rc::new(Timer::default());
    let weak = app.as_weak();
    #[cfg(test)]
    let control = env.search_control.clone();
    app.on_browse(move |path, query| {
        let Some(app) = weak.upgrade() else { return };
        if app.get_files_searching() {
            return;
        }
        let (path, query) = match browse(&path, &query) {
            Browse::List(list) => {
                app.set_details(list.into());
                return;
            }
            Browse::Search { path, query } => (path, query),
        };
        #[cfg(test)]
        let controlled = control.as_ref().map(|control| {
            let (sender, receiver) = mpsc::channel();
            let mut control = control.borrow_mut();
            control.requests.push((path.clone(), query.clone()));
            control.pending.push_back(sender);
            receiver
        });
        #[cfg(test)]
        let worker = controlled.map_or_else(|| spawn_search(path, query), Ok);
        #[cfg(not(test))]
        let worker = spawn_search(path, query);
        let receiver = match worker {
            Ok(receiver) => receiver,
            Err(error) => {
                app.set_details(format!("Could not start search: {error}").into());
                return;
            }
        };

        app.set_files_searching(true);
        app.set_details("Searching…".into());
        let weak_timer = Rc::downgrade(&timer);
        let weak_app = app.as_weak();
        timer.start(TimerMode::Repeated, Duration::from_millis(60), move || {
            let result = match receiver.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => "Search ended unexpectedly.".into(),
            };
            if let Some(app) = weak_app.upgrade() {
                app.set_details(result.into());
                app.set_files_searching(false);
            }
            if let Some(timer) = weak_timer.upgrade() {
                timer.stop();
            }
        });
    });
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
            assert_eq!(directory(dir.path().to_str().unwrap()), expected);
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
                let text = directory(path.to_str().unwrap());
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
            assert_eq!(
                directory(dir.path().to_str().unwrap()),
                "Directory is empty."
            );
        }
    }
}
