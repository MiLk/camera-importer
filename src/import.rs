//! Bringing photos and videos into their date folders.
//!
//! From the library's own `Import` folder they are moved. From anywhere else, such
//! as a memory card, they are copied, and the originals stay untouched.

use std::fs;
use std::path::{Path, PathBuf};

use crate::copy::{check_space, copy_checked, gigabytes, same_content, same_samples};
use crate::progress::{Progress, STOPPED};
use crate::{collect_files, date_folder, is_shot, is_video, shot_dates};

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

/// Where every photo and video in `source` belongs.
fn plan(source: &Path, root: &Path, report: &mut ImportReport, progress: &Progress) -> Result<Vec<Shot>, String> {
    let files = collect_files(source).map_err(|e| format!("Can't read {}: {e}", source.display()))?;
    let (shots, others): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| is_shot(f));
    report.left.extend(others.into_iter().map(|f| (f, "Not a JPG, RAF or MOV".into())));
    let mut planned = Vec::new();
    for (from, at) in shot_dates(shots, progress)? {
        let size = fs::metadata(&from).map(|m| m.len()).map_err(|e| e.to_string());
        match (at, size) {
            (Ok(at), Ok(size)) => {
                let to = root.join(date_folder(at)).join(from.file_name().unwrap_or_default());
                planned.push(Shot { from, to, size });
            }
            (Err(e), _) | (_, Err(e)) => report.left.push((from, e)),
        }
    }
    Ok(planned)
}

/// Whether a shot on a card is in the library already. The card check compares every
/// byte; this only has to be sure that it is the same photo, and all of it.
fn is_imported(shot: &Shot) -> Result<bool, String> {
    let Ok(there) = fs::metadata(&shot.to) else { return Ok(false) };
    if there.len() == shot.size && same_samples(&shot.from, &shot.to, shot.size)? {
        Ok(true)
    } else {
        Err(format!("A different {} is already there", shot.to.display()))
    }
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

pub(crate) fn inside(a: &Path, b: &Path) -> bool {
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
    let planned = plan(source, root, &mut report, progress)?;

    if moving {
        progress.start("Moving", planned.len() as u64);
        for shot in planned {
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

    progress.start("Looking for what is new", planned.len() as u64);
    let mut shots = Vec::new();
    for shot in planned {
        progress.check()?;
        match is_imported(&shot) {
            Ok(true) => report.already += 1,
            Ok(false) => shots.push(shot),
            Err(why) => report.left.push((shot.from, why)),
        }
        progress.add(1);
    }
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
