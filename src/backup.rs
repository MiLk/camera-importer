//! Running the backups, one after the other. Never deletes anything.

use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::copy::{check_space, copy_checked, gigabytes, same_content, set_modified, PARTIAL};
use crate::import::IMPORT_FOLDER;
use crate::is_system_dir;
use crate::progress::Progress;
use crate::settings::{below, plain, reach, Backup, Settings};

/// Where files go when a backup has to put another version in their place.
const REPLACED: &str = "_replaced";
const IGNORED_FILES: [&str; 2] = ["Thumbs.db", "desktop.ini"];
/// Network drives and memory cards round file times.
const SAME_TIME: Duration = Duration::from_secs(2);
const ATTEMPTS: u32 = 3;

/// How one backup went.
#[derive(Debug, Default)]
pub struct StepReport {
    pub to: PathBuf,
    pub copied: usize,
    /// Files that were there already, and only had the wrong date.
    pub redated: usize,
    /// Different versions found in the backup, moved to the `_replaced` folder.
    pub set_aside: Vec<PathBuf>,
    pub errors: Vec<String>,
    /// Why it couldn't run, or not to the end.
    pub problem: Option<String>,
}

#[derive(Debug, Default)]
pub struct BackupReport {
    pub steps: Vec<StepReport>,
    pub stopped: bool,
    /// The photo library isn't in any of the backups.
    pub without_library: bool,
}

impl BackupReport {
    pub fn has_problems(&self) -> bool {
        self.steps.iter().any(|s| !s.errors.is_empty() || s.problem.is_some())
    }

    pub fn is_complete(&self) -> bool {
        !self.steps.is_empty() && !self.stopped && !self.has_problems()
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
    /// The backup has the same size, so perhaps only its date is off.
    same_size: bool,
}

impl Todo {
    fn space_needed(&self) -> u64 {
        if self.why == Why::Suspect && self.same_size { 0 } else { self.size }
    }
}

enum Done {
    /// And where a different version that was there went.
    Copied(Option<PathBuf>),
    Redated,
}

struct Scan<'a> {
    from: &'a Path,
    to: &'a Path,
    /// What stays out of the backup, and which of it was found. All as `plain`.
    skip: &'a HashSet<String>,
    skipped: HashSet<String>,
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
            let plainly = plain(&relative);
            if self.skip.contains(&plainly) {
                self.skipped.insert(plainly);
            } else if meta.is_dir() {
                if !is_system_dir(&name) {
                    self.folder(&relative)?;
                }
            } else if !meta.is_file() {
                // Following it could lead anywhere, even to a folder that was left out.
                self.errors.push(format!("{} is a link, and those aren't copied", entry.path().display()));
            } else if !IGNORED_FILES.iter().any(|i| name.eq_ignore_ascii_case(i))
                && !name.to_string_lossy().ends_with(PARTIAL)
            {
                let backup = there.get(&key(&name));
                if let Some(why) = backup.map_or(Some(Why::Missing), |b| compare(&meta, b)) {
                    let same_size = backup.is_some_and(|b| b.len() == meta.len());
                    self.todo.push(Todo { relative, size: meta.len(), why, same_size });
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

fn update_one(from: &Path, to_root: &Path, todo: &Todo, stamp: &str, progress: &Progress) -> Result<Done, String> {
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
            return Ok(Done::Redated);
        }
        aside = Some(set_aside(to_root, &todo.relative, stamp)?);
    }
    let mut attempt = 1;
    loop {
        let before = progress.done();
        match copy_checked(&src, &dst, todo.why == Why::Outdated, progress) {
            Ok(()) => return Ok(Done::Copied(aside)),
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

/// Run one backup. What it did is in `report`, even if it fails or is stopped halfway.
fn run_step(
    backup: &Backup,
    skip: &HashSet<String>,
    stamp: &str,
    progress: &Progress,
    report: &mut StepReport,
) -> Result<(), String> {
    let Backup { from, to, .. } = backup;
    for folder in [from, to] {
        reach(folder, backup.wait(folder), progress)??;
    }
    let label = format!("To {}", to.display());
    progress.start(format!("{label}: looking for changes"), 0);
    let mut scan =
        Scan { from, to, skip, skipped: HashSet::new(), progress, todo: Vec::new(), errors: Vec::new() };
    scan.folder(Path::new(""))?;
    let (todo, skipped) = (scan.todo, scan.skipped);
    report.errors = scan.errors;
    // A misspelled name would send a folder where it must not go.
    for folder in &backup.exclude {
        if !skipped.iter().any(|s| below(Path::new(&plain(folder)), Path::new(s)).is_some()) {
            return Err(format!(
                "{} should be left out, but isn't in {}. Check its name under Folders",
                folder.display(),
                from.display()
            ));
        }
    }
    check_space(to, todo.iter().map(Todo::space_needed).sum())?;

    let bytes: u64 = todo.iter().map(|t| t.size).sum();
    let step = format!("{label}: {} files, {}", todo.len(), gigabytes(bytes));
    progress.start(step.clone(), 2 * bytes);
    let mut planned = 0;
    for t in &todo {
        match update_one(from, to, t, stamp, progress) {
            Ok(Done::Copied(aside)) => {
                report.copied += 1;
                report.set_aside.extend(aside);
            }
            Ok(Done::Redated) => report.redated += 1,
            Err(e) if progress.is_stopped() => return Err(e),
            Err(e) => {
                report.errors.push(format!("{}: {e}", t.relative.display()));
                // If a drive is gone, every other file would fail as well, and slowly.
                for folder in [from, to] {
                    reach(folder, backup.wait(folder), progress)??;
                }
                progress.start(step.clone(), 2 * bytes);
            }
        }
        planned += 2 * t.size;
        progress.rewind(planned);
    }
    Ok(())
}

/// Everything that stays out of any backup: photos that aren't filed yet, the year
/// that isn't sorted, and versions that were set aside.
fn always_left_out(settings: &Settings) -> Vec<PathBuf> {
    let copies = settings.library_copies();
    let mut paths: Vec<PathBuf> = settings.library.iter().map(|l| l.join(IMPORT_FOLDER)).collect();
    if let Some(year) = settings.left_out_year() {
        for library in settings.library.iter().chain(copies.iter().map(|c| &c.library)) {
            paths.extend((1..=12).map(|month| library.join(format!("{year}_{month:02}"))));
        }
    }
    paths.extend(settings.backups.iter().map(|b| b.to.join(REPLACED)));
    paths
}

/// Run every backup in order. One that fails doesn't stop the next: what it can still
/// bring to safety is worth copying.
pub fn backup(settings: &Settings, progress: &Progress) -> Result<BackupReport, String> {
    settings.check_folders()?;
    if settings.backups.is_empty() {
        return Err("Add a backup first, under Folders.".into());
    }
    progress.check()?;
    // Wakes network drives now, so that they're ready when their turn comes. Whether
    // they answer yet doesn't matter.
    for b in settings.backups.iter().filter(|b| !b.wait(&b.to).is_zero()) {
        let to = b.to.clone();
        std::thread::spawn(move || fs::read_dir(to).is_ok());
    }
    let left_out = always_left_out(settings);
    let stamp = chrono::Local::now().format("%Y-%m-%d %H%M%S").to_string();
    let mut report = BackupReport { without_library: settings.backups_miss_library(), ..Default::default() };
    for b in &settings.backups {
        let skip: HashSet<String> = left_out
            .iter()
            .filter_map(|p| below(p, &b.from))
            .chain(b.exclude.iter().cloned())
            .map(|p| plain(&p))
            .filter(|p| !p.is_empty())
            .collect();
        let mut step = StepReport { to: b.to.clone(), ..Default::default() };
        match run_step(b, &skip, &stamp, progress, &mut step) {
            Err(_) if progress.is_stopped() => report.stopped = true,
            result => step.problem = result.err(),
        }
        report.steps.push(step);
        if report.stopped {
            break;
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_may_only_have_the_wrong_date_needs_no_space() {
        let space = |why, same_size| Todo { relative: PathBuf::new(), size: 7, why, same_size }.space_needed();
        assert_eq!(space(Why::Suspect, true), 0);
        assert_eq!(space(Why::Suspect, false), 7);
        assert_eq!(space(Why::Outdated, true), 7);
        assert_eq!(space(Why::Missing, false), 7);
    }
}
