use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

pub const STOPPED: &str = "Stopped";

/// Shared between a long job and the window: how far it is, and whether to stop.
#[derive(Default)]
pub struct Progress {
    step: Mutex<String>,
    done: AtomicU64,
    total: AtomicU64,
    stop: AtomicBool,
}

impl Progress {
    pub fn start(&self, step: impl Into<String>, total: u64) {
        *self.step.lock().unwrap() = step.into();
        self.done.store(0, Relaxed);
        self.total.store(total, Relaxed);
    }

    pub fn add(&self, n: u64) {
        self.done.fetch_add(n, Relaxed);
    }

    /// Set the position, after a retry or a file that failed halfway.
    pub fn rewind(&self, to: u64) {
        self.done.store(to, Relaxed);
    }

    pub fn done(&self) -> u64 {
        self.done.load(Relaxed)
    }

    pub fn total(&self) -> u64 {
        self.total.load(Relaxed)
    }

    pub fn step(&self) -> String {
        self.step.lock().unwrap().clone()
    }

    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
    }

    pub fn is_stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }

    pub fn check(&self) -> Result<(), String> {
        if self.is_stopped() { Err(STOPPED.into()) } else { Ok(()) }
    }
}
