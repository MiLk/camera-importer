//! Bringing photos and videos into their date folders.
//!
//! From the library's own `Import` folder they are moved. From anywhere else, such
//! as a memory card, they are copied, and the originals stay untouched.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::copy::{check_space, copy_checked, gigabytes, same_content};
use crate::progress::{Progress, STOPPED};
use crate::{collect_files, date_folder, is_shot, is_video, taken_at};

/// The folder of the library where photos wait to be filed.
pub const IMPORT_FOLDER: &str = "Import";

#[derive(Debug, Default)]
pub struct ImportReport {
    pub moved: usize,
    pub copied: usize,
    /// Already in the library.
    pub already: usize,
    /// Files not imported, and why.
    pub left: Vec<(PathBuf, String)>,
    pub stopped: bool,
}

/// What is in the `Import` folder.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Waiting {
    pub photos: usize,
    pub videos: usize,
    /// Files that an import would leave behind.
    pub others: usize,
}

pub fn import_folder(root: &Path) -> PathBuf {
    root.join(IMPORT_FOLDER)
}

pub fn waiting(root: &Path) -> Waiting {
    let mut waiting = Waiting::default();
    for f in collect_files(&import_folder(root)).unwrap_or_default() {
        *match (is_video(&f), is_shot(&f)) {
            (true, _) => &mut waiting.videos,
            (_, true) => &mut waiting.photos,
            _ => &mut waiting.others,
        } += 1;
    }
    waiting
}

struct Shot {
    from: PathBuf,
    to: PathBuf,
    size: u64,
}

/// Where every photo and video in `source` belongs. A JPG and RAF of the same shot
/// stay together, so they share one date, even if their names differ in case.
fn plan(source: &Path, root: &Path, report: &mut ImportReport, progress: &Progress) -> Result<Vec<Shot>, String> {
    let files = collect_files(source).map_err(|e| format!("Can't read {}: {e}", source.display()))?;
    progress.start("Reading dates", files.len() as u64);
    let mut shots: BTreeMap<(PathBuf, OsString), Vec<PathBuf>> = BTreeMap::new();
    for f in files {
        match (f.parent(), f.file_stem()) {
            (Some(dir), Some(stem)) if is_shot(&f) => {
                shots.entry((dir.to_path_buf(), stem.to_ascii_uppercase())).or_default().push(f)
            }
            _ => report.left.push((f, "Not a JPG, RAF or MOV".into())),
        }
    }
    let mut planned = Vec::new();
    for files in shots.into_values() {
        progress.check()?;
        let at = files.iter().map(|f| taken_at(f)).reduce(|a, b| a.or(b)).unwrap();
        for from in files {
            progress.add(1);
            let size = fs::metadata(&from).map(|m| m.len()).map_err(|e| e.to_string());
            match (at.clone(), size) {
                (Ok(at), Ok(size)) => {
                    let to = root.join(date_folder(at)).join(from.file_name().unwrap_or_default());
                    planned.push(Shot { from, to, size });
                }
                (Err(e), _) | (_, Err(e)) => report.left.push((from, e)),
            }
        }
    }
    Ok(planned)
}

fn move_one(shot: &Shot) -> Result<(), String> {
    fs::create_dir_all(shot.to.parent().unwrap()).map_err(|e| e.to_string())?;
    // A rename silently replaces what is there, so only allow it for the same file.
    if shot.to.exists() {
        let same_size = fs::metadata(&shot.to).is_ok_and(|m| m.len() == shot.size);
        if !same_size || !same_content(&shot.from, &shot.to, &Progress::default())? {
            return Err(format!("A different {} is already there", shot.to.display()));
        }
    }
    fs::rename(&shot.from, &shot.to).map_err(|e| e.to_string())
}

fn same_place(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

fn inside(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a.starts_with(&b))
}

pub fn import(source: &Path, root: &Path, progress: &Progress) -> Result<ImportReport, String> {
    let own = import_folder(root);
    let moving = same_place(source, &own) || inside(source, &own);
    if !moving && (inside(source, root) || inside(root, source)) {
        return Err(format!(
            "{} is part of the photo library. To file its photos again, move them to {} first.",
            source.display(),
            own.display()
        ));
    }
    let mut report = ImportReport::default();
    let mut shots = plan(source, root, &mut report, progress)?;

    if moving {
        progress.start("Moving", shots.len() as u64);
        for shot in shots {
            if progress.is_stopped() {
                report.stopped = true;
                break;
            }
            match move_one(&shot) {
                Ok(()) => report.moved += 1,
                Err(e) => report.left.push((shot.from, e)),
            }
            progress.add(1);
        }
        return Ok(report);
    }

    // Copies only get their name once complete, so the same size means the same photo.
    // The card check compares every byte.
    shots.retain(|shot| match fs::metadata(&shot.to) {
        Ok(there) if there.len() == shot.size => {
            report.already += 1;
            false
        }
        Ok(_) => {
            let why = format!("A different {} is already there", shot.to.display());
            report.left.push((shot.from.clone(), why));
            false
        }
        Err(_) => true,
    });
    let bytes: u64 = shots.iter().map(|s| s.size).sum();
    check_space(root, bytes)?;
    progress.start(format!("Copying {} files, {}", shots.len(), gigabytes(bytes)), 2 * bytes);
    let mut planned = 0;
    for shot in shots {
        match copy_checked(&shot.from, &shot.to, false, progress) {
            Ok(()) => report.copied += 1,
            Err(e) if progress.is_stopped() && e == STOPPED => {
                report.stopped = true;
                break;
            }
            Err(e) => report.left.push((shot.from, e)),
        }
        planned += 2 * shot.size;
        progress.rewind(planned);
    }
    Ok(report)
}
