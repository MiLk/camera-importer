//! The folders to work with, and what the app remembers, in a small JSON file.
//!
//! Nothing here has a default folder: they are chosen in the window, or in the file.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::progress::Progress;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Where photos are filed by date.
    pub library: Option<PathBuf>,
    /// Where the memory card shows up, if it always has the same place.
    pub card: Option<PathBuf>,
    /// Run one after the other, so that one can carry on from where another ends.
    pub backups: Vec<Backup>,
    /// A year of the library that isn't sorted yet, left out of the backups unless
    /// included.
    pub unsorted_year: Option<i32>,
    pub include_unsorted: bool,
    pub last_backup: Option<LastBackup>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LastBackup {
    pub when: String,
    /// The year that was left out, if any.
    pub without_year: Option<i32>,
}

/// Copying what is new in one folder to another.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Backup {
    pub from: PathBuf,
    pub to: PathBuf,
    /// Folders inside `from` that stay out of `to`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<PathBuf>,
    /// How long to keep trying to reach the folders. Without it, a network folder
    /// gets time to wake up, and any other has to be there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_seconds: Option<u64>,
}

impl Backup {
    pub fn wait(&self, folder: &Path) -> Duration {
        let network = folder.to_string_lossy().replace('\\', "/").starts_with("//");
        Duration::from_secs(self.wait_seconds.unwrap_or(if network { NETWORK_WAIT_SECONDS } else { 0 }))
    }

    /// The longest it waits for one of its folders.
    pub fn longest_wait(&self) -> Duration {
        self.wait(&self.from).max(self.wait(&self.to))
    }

    /// Wait for a drive that is asleep, or not. A NAS behind a drive letter looks like
    /// any other drive, so it has to be told.
    pub fn set_waiting(&mut self, wait: bool) {
        self.wait_seconds = Some(if wait { NETWORK_WAIT_SECONDS } else { 0 });
    }

    fn leaves_out(&self, relative: &Path) -> bool {
        self.exclude.iter().any(|e| below(relative, e).is_some())
    }
}

const NETWORK_WAIT_SECONDS: u64 = 90;

/// A copy of the library made by a backup.
#[derive(Clone, Debug, PartialEq)]
pub struct LibraryCopy {
    /// Where that backup writes. If it isn't there, the drive isn't either.
    pub drive: PathBuf,
    pub library: PathBuf,
    pub wait: Duration,
}

/// A path to compare with others: Windows ignores case, and takes both slashes.
pub(crate) fn plain(p: &Path) -> String {
    let parts = p.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase().replace('\\', "/"));
    parts.collect::<Vec<_>>().join("/")
}

/// The rest of `p` if it is `base` or inside it, going by their names. It doesn't
/// look at the drives, which may be asleep.
pub(crate) fn below(p: &Path, base: &Path) -> Option<PathBuf> {
    let mut parts = p.components();
    for b in base.components() {
        if plain(Path::new(&parts.next()?)) != plain(Path::new(&b)) {
            return None;
        }
    }
    Some(parts.as_path().to_path_buf())
}

fn overlap(a: &Path, b: &Path) -> bool {
    below(a, b).is_some() || below(b, a).is_some()
}

/// Joining an empty path would add a slash.
fn join(base: &Path, relative: &Path) -> PathBuf {
    if relative.as_os_str().is_empty() { base.to_path_buf() } else { base.join(relative) }
}

/// Wait until a folder answers. The inner error says why it didn't; the outer one
/// means the job was stopped.
pub fn reach(folder: &Path, wait: Duration, progress: &Progress) -> Result<Result<(), String>, String> {
    let start = Instant::now();
    loop {
        progress.check()?;
        // Listing it, not just asking whether it exists, also proves access.
        let Err(e) = fs::read_dir(folder) else { return Ok(Ok(())) };
        if start.elapsed() >= wait {
            return Ok(Err(format!("{}: {e}", folder.display())));
        }
        progress.start(format!("Waiting for {}", folder.display()), 0);
        std::thread::sleep(Duration::from_secs(1));
    }
}

impl Settings {
    pub fn default_path() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".config")))
            .unwrap_or_default();
        base.join("camera-importer").join("settings.json")
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| format!("Can't read {}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("Can't read {}: {e}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        crate::library::write_whole(path, &json)
    }

    pub fn library(&self) -> Result<&Path, String> {
        self.check_folders()?;
        self.library.as_deref().ok_or_else(|| "Choose the photo library first.".to_string())
    }

    /// What is wrong with the folders and backups that are set, if anything.
    pub fn check_folders(&self) -> Result<(), String> {
        let backups = self.backups.iter().flat_map(|b| [&b.from, &b.to]);
        for folder in self.library.iter().chain(&self.card).chain(backups) {
            if !folder.is_absolute() || folder.components().any(|c| c == Component::ParentDir) {
                return Err(format!("{} has to be a full path, with its drive.", folder.display()));
            }
        }
        for (i, backup) in self.backups.iter().enumerate() {
            let (from, to) = (&backup.from, &backup.to);
            if overlap(from, to) {
                return Err(format!("{} and {} overlap, so one can't be a backup of the other.", from.display(), to.display()));
            }
            for own in self.library.iter().chain(&self.card) {
                if overlap(to, own) {
                    return Err(format!("A backup to {} could replace originals in {}.", to.display(), own.display()));
                }
            }
            for earlier in &self.backups[..i] {
                if overlap(to, &earlier.from) {
                    return Err(format!(
                        "The backup to {} has to come before the one from {}.",
                        to.display(),
                        earlier.from.display()
                    ));
                }
                if overlap(to, &earlier.to) {
                    return Err(format!("Two backups can't both write to {}.", to.display()));
                }
            }
            for folder in &backup.exclude {
                let inside = folder.components().all(|c| matches!(c, Component::Normal(_)));
                if !inside || folder.as_os_str().is_empty() {
                    return Err(format!("{:?} can't be left out: name a folder inside {}.", folder, from.display()));
                }
            }
        }
        Ok(())
    }

    /// Add a backup where it fits: before those that carry on from it, or else last.
    pub fn add_backup(&mut self, backup: Backup) -> Result<(), String> {
        let mut problem = Ok(());
        for at in (0..=self.backups.len()).rev() {
            self.backups.insert(at, backup.clone());
            let checked = self.check_folders();
            if checked.is_ok() {
                return Ok(());
            }
            self.backups.remove(at);
            // The first one is about the place where it would normally go.
            problem = problem.and(checked);
        }
        problem
    }

    /// Keep a folder out of one of the backups.
    pub fn leave_out(&mut self, backup: &Backup, folder: &Path) -> Result<(), String> {
        let found = self.backups.iter_mut().find(|b| *b == backup);
        let backup = found.ok_or("That backup has changed meanwhile.")?;
        match below(folder, &backup.from).filter(|f| !f.as_os_str().is_empty()) {
            Some(relative) if backup.leaves_out(&relative) => Ok(()),
            Some(relative) => {
                backup.exclude.push(relative);
                Ok(())
            }
            None => Err(format!("{} isn't inside {}.", folder.display(), backup.from.display())),
        }
    }

    /// Where the backups bring the library, following one after the other.
    pub fn library_copies(&self) -> Vec<LibraryCopy> {
        let mut copies: Vec<LibraryCopy> = Vec::new();
        for backup in &self.backups {
            let known = self.library.iter().chain(copies.iter().map(|c| &c.library));
            let new: Vec<LibraryCopy> = known
                .filter_map(|library| below(library, &backup.from))
                .filter(|relative| !backup.leaves_out(relative))
                .map(|relative| LibraryCopy {
                    drive: backup.to.clone(),
                    library: join(&backup.to, &relative),
                    wait: backup.wait(&backup.to),
                })
                .collect();
            copies.extend(new);
        }
        copies
    }

    /// Whether there are backups, but none of the photo library.
    pub fn backups_miss_library(&self) -> bool {
        self.library.is_some() && !self.backups.is_empty() && self.library_copies().is_empty()
    }

    pub fn left_out_year(&self) -> Option<i32> {
        self.unsorted_year.filter(|_| !self.include_unsorted)
    }
}
