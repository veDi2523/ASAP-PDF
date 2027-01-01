//! Lightweight background worker executor for non-blocking image and PDF processing.

use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

type Job = Box<dyn FnOnce() + Send + 'static>;

/// Single-threaded background worker preserving job ordering without spawning
/// unnecessary Tokio runtime overhead on Android.
pub struct BackgroundWorker {
    sender: Option<Sender<Job>>,
    handle: Option<JoinHandle<()>>,
}

impl Default for BackgroundWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl BackgroundWorker {
    /// Spawns a dedicated background worker thread.
    pub fn new() -> Self {
        let (tx, rx): (Sender<Job>, Receiver<Job>) = mpsc::channel();
        let handle = thread::Builder::new()
            .name("asap-pdf-worker".to_string())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    job();
                }
            })
            .expect("failed to spawn asap-pdf background worker thread");

        Self {
            sender: Some(tx),
            handle: Some(handle),
        }
    }

    /// Submits a closure to execute on the background worker thread.
    pub fn submit<F>(&self, job: F)
    where
        F: FnOnce() + Send + 'static,
    {
        if let Some(tx) = &self.sender {
            let _ = tx.send(Box::new(job));
        }
    }
}

impl Drop for BackgroundWorker {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
