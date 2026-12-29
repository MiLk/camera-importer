//! Backing up the library to the hard disk, then from there to the NAS. Never deletes
//! anything, and touches nothing beside the library's own folder on either.

use std::collections::HashMap;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::copy::{check_space, copy_checked, gigabytes, same_content, set_modified, PARTIAL};
use crate::import::IMPORT_FOLDER;
use crate::progress::{Progress, STOPPED};
use crate::settings::{Places, Settings};

/// Where files go when a backup has to put another version in their place.
const REPLACED: &str = "_replaced";
const IGNORED_FILES: [&str; 2] = ["Thumbs.db", "desktop.ini"];
/// Network drives and memory cards round file times.
const SAME_TIME: Duration = Duration::from_secs(2);
const ATTEMPTS: u32 = 3;

#[derive(Debug, Default)]
pub struct StepReport {
    pub copied: usize,
    /// Different versions found in the backup, moved to the `_replaced` folder.
    pub set_aside: Vec<PathBuf>,
    pub errors: Vec<String>,
}

#[derive(Debug, Default)]
pub struct BackupReport {
    pub local: StepReport,
    /// None if the NAS couldn't be reached.
    pub nas: Option<StepReport>,
    /// Why it couldn't.
    pub nas_problem: Option<String>,
}

impl BackupReport {
    pub fn is_complete(&self) -> bool {
        self.local.errors.is_empty() && self.nas.as_ref().is_some_and(|n| n.errors.is_empty())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Why {
    Missing,
    /// The original changed after the backup.
    Outdated,
    /// The backup is as new or newer, yet not the same. Mostly copies that another
    /// program was interrupted in, which have the full size and a recent date.
    Suspect,
}

struct Todo {
    relative: PathBuf,
    size: u64,
    why: Why,
}

struct Scan<'a> {
    from: &'a Path,
    to: &'a Path,
    skip: &'a [PathBuf],
    progress: &'a Progress,
    todo: Vec<Todo>,
    errors: Vec<String>,
}

fn key(name: &std::ffi::OsStr) -> String {
    name.to_string_lossy().to_lowercase()
}

fn compare(original: &Metadata, backup: &Metadata) -> Option<Why> {
    let (Ok(o), Ok(b)) = (original.modified(), backup.modified()) else { return Some(Why::Suspect) };
    let newer_by = |a: std::time::SystemTime, b| a.duration_since(b).unwrap_or_default();
    if newer_by(o, b) > SAME_TIME {
        Some(Why::Outdated)
    } else if original.len() == backup.len() && newer_by(b, o) <= SAME_TIME {
        None
    } else {
        Some(Why::Suspect)
    }
}

impl Scan<'_> {
    fn folder(&mut self, relative: &Path) -> Result<(), String> {
        self.progress.check()?;
        let (from, to) = (self.from.join(relative), self.to.join(relative));
        // One listing per folder, rather than one question per file: much faster on a NAS.
        let mut there = HashMap::new();
        match fs::read_dir(&to) {
            Ok(entries) => {
                for e in entries.flatten() {
                    if let Ok(m) = e.metadata() {
                        there.insert(key(&e.file_name()), m);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                self.errors.push(format!("{}: {e}", to.display()));
                return Ok(());
            }
        }
        let entries = match fs::read_dir(&from).and_then(|e| e.collect::<Result<Vec<_>, _>>()) {
            Ok(entries) => entries,
            Err(e) => {
                self.errors.push(format!("{}: {e}", from.display()));
                return Ok(());
            }
        };
        for entry in entries {
            let relative = relative.join(entry.file_name());
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(e) => {
                    self.errors.push(format!("{}: {e}", entry.path().display()));
                    continue;
                }
            };
            let name = entry.file_name();
            if meta.is_dir() {
                if !self.skip.contains(&relative) {
                    self.folder(&relative)?;
                }
            } else if meta.is_file()
                && !IGNORED_FILES.iter().any(|i| name.eq_ignore_ascii_case(i))
                && !name.to_string_lossy().ends_with(PARTIAL)
            {
                let why = match there.get(&key(&name)) {
                    Some(backup) => compare(&meta, backup),
                    None => Some(Why::Missing),
                };
                if let Some(why) = why {
                    self.todo.push(Todo { relative, size: meta.len(), why });
                }
            }
        }
        Ok(())
    }
}

/// Move the version in the backup out of the way, keeping its place in the tree.
fn set_aside(root: &Path, relative: &Path, stamp: &str) -> Result<PathBuf, String> {
    let aside = root.join(REPLACED).join(stamp).join(relative);
    fs::create_dir_all(aside.parent().unwrap_or(root))
        .and_then(|_| fs::rename(root.join(relative), &aside))
        .map_err(|e| format!("Can't set the old version aside: {e}"))?;
    Ok(aside)
}

fn update_one(from: &Path, to_root: &Path, todo: &Todo, stamp: &str, progress: &Progress) -> Result<Option<PathBuf>, String> {
    let (src, dst) = (from.join(&todo.relative), to_root.join(&todo.relative));
    let mut aside = None;
    if todo.why == Why::Suspect {
        let len = |p: &Path| fs::metadata(p).map(|m| m.len()).map_err(|e| e.to_string());
        // This reading isn't part of the planned work, so it gets its own counter.
        let quiet = Progress::default();
        if len(&src)? == len(&dst)? && same_content(&src, &dst, &quiet)? {
            // Only the date was off. Correct it, so that next time it's quick.
            let modified = fs::metadata(&src).and_then(|m| m.modified()).map_err(|e| e.to_string())?;
            let _ = set_modified(&dst, modified);
            progress.add(2 * todo.size);
            return Ok(None);
        }
        aside = Some(set_aside(to_root, &todo.relative, stamp)?);
    }
    let mut attempt = 1;
    loop {
        let before = progress.done();
        match copy_checked(&src, &dst, todo.why == Why::Outdated, progress) {
            Ok(()) => return Ok(aside),
            Err(e) if attempt == ATTEMPTS || progress.is_stopped() => {
                // Better the old version than none.
                if let Some(aside) = aside.filter(|_| !dst.exists()) {
                    let _ = fs::rename(aside, &dst);
                }
                return Err(e);
            }
            Err(_) => {
                progress.rewind(before);
                attempt += 1;
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    }
}

fn run_step(label: &str, from: &Path, to: &Path, skip: &[PathBuf], stamp: &str, progress: &Progress) -> Result<StepReport, String> {
    progress.start(format!("{label}: looking for changes"), 0);
    let mut scan = Scan { from, to, skip, progress, todo: Vec::new(), errors: Vec::new() };
    scan.folder(Path::new(""))?;
    let (todo, errors) = (scan.todo, scan.errors);
    let bytes: u64 = todo.iter().map(|t| t.size).sum();
    check_space(to, bytes)?;

    let mut report = StepReport { errors, ..Default::default() };
    progress.start(format!("{label}: {} files, {}", todo.len(), gigabytes(bytes)), 2 * bytes);
    let mut planned = 0;
    for t in &todo {
        match update_one(from, to, t, stamp, progress) {
            Ok(aside) => {
                report.copied += 1;
                report.set_aside.extend(aside);
            }
            Err(_) if progress.is_stopped() => return Err(STOPPED.into()),
            Err(e) => report.errors.push(format!("{}: {e}", t.relative.display())),
        }
        planned += 2 * t.size;
        progress.rewind(planned);
    }
    Ok(report)
}

pub fn backup(settings: &Settings, progress: &Progress) -> Result<BackupReport, String> {
    let Places { library, hard_disk, nas } = settings.places()?;
    // Wakes the NAS now, so that it's ready when the first step is done. Whether it
    // answers yet doesn't matter: that step is worth doing either way.
    let _ = std::thread::spawn({
        let nas = nas.drive.clone();
        move || fs::read_dir(nas).is_ok()
    });
    for dir in [&library, &hard_disk.drive] {
        if !dir.is_dir() {
            return Err(format!("Can't find {}. Nothing was backed up.", dir.display()));
        }
    }
    let months: Vec<PathBuf> = settings
        .left_out_year()
        .into_iter()
        .flat_map(|y| (1..=12).map(move |m| PathBuf::from(format!("{y}_{m:02}"))))
        .collect();
    let stamp = chrono::Local::now().format("%Y-%m-%d %H%M%S").to_string();
    let mut report = BackupReport::default();

    let mut skip = months.clone();
    skip.push(IMPORT_FOLDER.into());
    let copy = &hard_disk.library;
    fs::create_dir_all(copy).map_err(|e| format!("Can't create {}: {e}", copy.display()))?;
    report.local = run_step(&format!("To {}", copy.display()), &library, copy, &skip, &stamp, progress)?;

    match settings.reach_nas(&nas.drive, progress)? {
        Ok(()) => {
            let mut skip = months;
            skip.push(REPLACED.into());
            report.nas = Some(run_step("To the NAS", copy, &nas.library, &skip, &stamp, progress)?);
        }
        Err(e) => report.nas_problem = Some(e),
    }
    Ok(report)
}
