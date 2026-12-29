//! A text file of every import, export, backup and card check, next to the settings.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// `settings.json` has its log in `settings.log`.
pub fn log_path(settings_path: &Path) -> PathBuf {
    settings_path.with_extension("log")
}

/// A job that is running. It's in the log from the start: if the app is closed or the
/// computer stops, the missing end shows it.
pub struct Run {
    path: PathBuf,
    name: String,
    start: Instant,
    /// Why the log can't be written. That is no reason not to do the job.
    problem: Option<String>,
}

impl Run {
    pub fn start(settings_path: &Path, name: impl Into<String>) -> Self {
        let (path, name) = (log_path(settings_path), name.into());
        let problem = append(&path, &format!("{name}: started"), &[]).err();
        Self { path, name, start: Instant::now(), problem }
    }

    /// Log how it went, with everything there is to know about each problem.
    pub fn finish(self, summary: &str, details: &[String]) -> Result<(), String> {
        let text = format!("{}: ended after {}. {summary}", self.name, duration(self.start.elapsed()));
        append(&self.path, &text, details)?;
        self.problem.map_or(Ok(()), Err)
    }
}

fn append(path: &Path, text: &str, details: &[String]) -> Result<(), String> {
    let mut entry = format!("{}  {text}\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
    for line in details {
        entry += &format!("    {line}\n");
    }
    // In one go, so that two running apps don't mix their lines.
    path.parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|_| OpenOptions::new().create(true).append(true).open(path)?.write_all(entry.as_bytes()))
        .map_err(|e| format!("Can't write the log {}: {e}", path.display()))
}

fn duration(d: Duration) -> String {
    match d.as_secs() {
        s @ 0..60 => format!("{s} s"),
        s @ 60..3600 => format!("{} min {} s", s / 60, s % 60),
        s => format!("{} h {} min", s / 3600, s / 60 % 60),
    }
}
