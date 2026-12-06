//! Non-blocking background worker bridging `hatos-imager-gui` to the
//! privilege-separated `hatos-imager internal-write-helper` process.

use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver},
    thread::{self, JoinHandle},
};

use hatos_imager_core::helper::{HelperEvent, HelperRequest};

use crate::{
    elevation::{ElevationMethod, run_write_helper},
    state::{ImagerApp, Message},
};

/// Background thread executing one write job and streaming [`HelperEvent`]s
/// back to the UI thread without blocking redraws.
pub struct FlashWorker {
    rx: Receiver<HelperEvent>,
    handle: Option<JoinHandle<()>>,
}

impl FlashWorker {
    /// Spawn a background worker thread that invokes `helper_bin` using
    /// `method` and forwards every [`HelperEvent`] into the channel.
    #[must_use]
    pub fn spawn(method: ElevationMethod, helper_bin: PathBuf, request: HelperRequest) -> Self {
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let mut saw_terminal = false;
            let result = run_write_helper(method, &helper_bin, &request, |event| {
                if matches!(event, HelperEvent::Completed(_) | HelperEvent::Error { .. }) {
                    saw_terminal = true;
                }
                let _ = tx.send(event);
            });
            if let Err(err) = result
                && !saw_terminal
            {
                let _ = tx.send(HelperEvent::Error {
                    message: err.to_string(),
                });
            }
        });
        Self {
            rx,
            handle: Some(handle),
        }
    }

    /// Non-blockingly drain all currently queued [`HelperEvent`]s into `app`.
    ///
    /// Returns the number of events processed.
    pub fn poll_into(&self, app: &mut ImagerApp) -> usize {
        let mut count = 0;
        while let Ok(event) = self.rx.try_recv() {
            app.update(Message::HelperEventReceived(event));
            count += 1;
        }
        count
    }

    /// Block until the worker thread finishes and drain all remaining events
    /// into `app`.
    pub fn wait_and_drain(&mut self, app: &mut ImagerApp) -> usize {
        let mut count = 0;
        while let Ok(event) = self.rx.recv() {
            app.update(Message::HelperEventReceived(event));
            count += 1;
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        count
    }
}
