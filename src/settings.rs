//! The folders to work with, and what the app remembers, in a small JSON file.
//!
//! Nothing here has a default folder: they are chosen in the window, or in the file.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::progress::Progress;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Where photos are filed by date. This is also what gets backed up.
    pub library: Option<PathBuf>,
    /// Where the memory card shows up, if it always has the same place.
    pub card: Option<PathBuf>,
    /// The library is backed up to a folder of the same name in `hard_disk`, and
    /// from there to one in `nas`.
    pub hard_disk: Option<PathBuf>,
    pub nas: Option<PathBuf>,
    /// How long to keep trying to reach the NAS, which may have to wake up.
    pub nas_wait_seconds: u64,
    /// A year that isn't sorted yet, left out of the backup unless included.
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

impl Default for Settings {
    fn default() -> Self {
        Self {
            library: None,
            card: None,
            hard_disk: None,
            nas: None,
            nas_wait_seconds: 90,
            unsorted_year: None,
            include_unsorted: false,
            last_backup: None,
        }
    }
}

/// One backup of the library.
#[derive(Clone, Debug, PartialEq)]
pub struct Copy {
    /// The folder that was chosen. If it isn't there, the drive isn't either.
    pub drive: PathBuf,
    /// The library's copy inside it.
    pub library: PathBuf,
}

/// Everything a backup or a card check needs.
#[derive(Clone, Debug, PartialEq)]
pub struct Places {
    pub library: PathBuf,
    pub hard_disk: Copy,
    pub nas: Copy,
}

/// Whether two folders are the same or one holds the other, going by their names.
/// It doesn't look at the drives, which may be asleep.
fn overlap(a: &Path, b: &Path) -> bool {
    let plain = |p: &Path| {
        let p = p.to_string_lossy().to_lowercase().replace('\\', "/");
        format!("{}/", p.trim_end_matches('/'))
    };
    let (a, b) = (plain(a), plain(b));
    a.starts_with(&b) || b.starts_with(&a)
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

    /// The library's folder inside a backup drive.
    pub fn copy_in(&self, drive: &Path) -> Option<PathBuf> {
        Some(drive.join(self.library.as_ref()?.file_name()?))
    }

    /// What is wrong with the folders that are set, if anything.
    pub fn check_folders(&self) -> Result<(), String> {
        for folder in [&self.library, &self.card, &self.hard_disk, &self.nas].into_iter().flatten() {
            if !folder.is_absolute() {
                return Err(format!("{} has to be a full path, with its drive.", folder.display()));
            }
        }
        let Some(library) = &self.library else { return Ok(()) };
        if library.file_name().is_none() {
            return Err("The photo library has to be a folder, not a whole drive.".into());
        }
        let copy = |drive: &Option<PathBuf>| self.copy_in(drive.as_deref()?);
        let folders: Vec<PathBuf> =
            [Some(library.clone()), copy(&self.hard_disk), copy(&self.nas)].into_iter().flatten().collect();
        for (i, a) in folders.iter().enumerate() {
            if let Some(b) = folders[i + 1..].iter().find(|b| overlap(a, b)) {
                return Err(format!(
                    "{} and {} overlap. The library and its backups need separate folders.",
                    a.display(),
                    b.display()
                ));
            }
        }
        Ok(())
    }

    /// The library and both backups. One that isn't set is an error, so that a job
    /// never succeeds with fewer copies than expected.
    pub fn places(&self) -> Result<Places, String> {
        let library = self.library()?.to_path_buf();
        let copy = |drive: &Option<PathBuf>, what: &str| {
            let drive = drive.clone().ok_or_else(|| format!("Choose the backup folder on {what} first."))?;
            let library = drive.join(library.file_name().unwrap_or_default());
            Ok::<_, String>(Copy { drive, library })
        };
        let (hard_disk, nas) = (copy(&self.hard_disk, "the hard disk")?, copy(&self.nas, "the NAS")?);
        Ok(Places { library, hard_disk, nas })
    }

    /// Wait until the NAS answers. The inner error says why it didn't; the outer one
    /// means the job was stopped.
    pub fn reach_nas(&self, nas: &Path, progress: &Progress) -> Result<Result<(), String>, String> {
        let start = Instant::now();
        let limit = Duration::from_secs(self.nas_wait_seconds);
        loop {
            progress.check()?;
            // Listing it, not just asking whether it exists, also proves access.
            let Err(e) = fs::read_dir(nas) else { return Ok(Ok(())) };
            if start.elapsed() >= limit {
                return Ok(Err(format!("{}: {e}", nas.display())));
            }
            progress.start("Waiting for the NAS", 0);
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    pub fn left_out_year(&self) -> Option<i32> {
        self.unsorted_year.filter(|_| !self.include_unsorted)
    }
}
