//! Read-only directory browsing and background fuzzy file search.
use crate::App;
use slint::{ComponentHandle, Timer, TimerMode};
use std::{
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

pub fn install(app: &App) {
    app.set_details(directory("/").into());
    let timer = Rc::new(Timer::default());
    let weak = app.as_weak();
    app.on_browse(move |path, query| {
        let Some(app) = weak.upgrade() else { return };
        if app.get_files_searching() {
            return;
        }
        if query.trim().is_empty() {
            app.set_details(directory(&path).into());
            return;
        }

        let path = path.to_string();
        let query = query.to_string();
        let (sender, receiver) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("files-search".into())
            .spawn(move || {
                let result =
                    match hatos_fff::search(Path::new(path.as_str()), &query, VISIBLE_RESULTS) {
                        Ok(paths) if paths.is_empty() => "No matching files.".into(),
                        Ok(paths) => paths.join("\n"),
                        Err(error) => format!("Search failed: {error}"),
                    };
                let _ = sender.send(result);
            });
        if let Err(error) = worker {
            app.set_details(format!("Could not start search: {error}").into());
            return;
        }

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
