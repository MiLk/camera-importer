//! Checking that everything on a memory card exists elsewhere before it is formatted.

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::copy::read_piece;
use crate::progress::Progress;
use crate::settings::{Places, Settings};
use crate::{collect_files, date_folder, is_shot, taken_at};

const PIECE: usize = 4 << 20;

/// One place that should hold a copy of every shot.
#[derive(Debug)]
pub struct Place {
    pub name: String,
    pub reachable: bool,
    /// Shots with no copy there, or a copy that isn't identical.
    pub missing: Vec<String>,
}

#[derive(Debug)]
pub struct CardReport {
    pub shots: usize,
    pub places: Vec<Place>,
    /// Shots whose date can't be read, so there is no telling where they went.
    pub undated: Vec<String>,
    /// Files that aren't JPG, RAF or MOV. Not checked.
    pub others: usize,
}

impl CardReport {
    pub fn safe_to_format(&self) -> bool {
        self.shots > 0
            && self.undated.is_empty()
            && self.places.iter().all(|p| p.reachable && p.missing.is_empty())
    }
}

/// Which of `copies` are identical to `original`, byte for byte.
fn identical(original: &Path, copies: &[Option<PathBuf>], progress: &Progress) -> Result<Vec<bool>, String> {
    let fail = |e: std::io::Error| format!("{}: {e}", original.display());
    let mut file = File::open(original).map_err(fail)?;
    let size = file.metadata().map_err(fail)?.len();
    let mut open: Vec<Option<File>> = copies
        .iter()
        .map(|p| {
            let f = File::open(p.as_ref()?).ok()?;
            (f.metadata().ok()?.len() == size).then_some(f)
        })
        .collect();
    let mut expected = vec![0; PIECE];
    loop {
        progress.check()?;
        let n = read_piece(&mut file, &mut expected).map_err(fail)?;
        // All places at once: the slowest drive sets the pace, not their sum.
        open.par_iter_mut().for_each(|slot| {
            let Some(f) = slot else { return };
            let mut piece = vec![0; n];
            if !matches!(read_piece(f, &mut piece), Ok(m) if m == n) || piece != expected[..n] {
                *slot = None;
            }
        });
        progress.add(n as u64);
        if n < PIECE {
            return Ok(open.iter().map(Option::is_some).collect());
        }
    }
}

pub fn check(card: &Path, settings: &Settings, progress: &Progress) -> Result<CardReport, String> {
    let Places { library, hard_disk, nas } = settings.places()?;
    progress.start("Reading the card", 0);
    let files = collect_files(card).map_err(|e| format!("Can't read {}: {e}", card.display()))?;
    let (shots, others): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| is_shot(f));
    // Up to a minute and a half for a sleeping NAS; the places below note if it failed.
    let _ = settings.reach_nas(&nas.drive, progress)?;

    // What to call each place, how to tell that it's there, and its library folder.
    let places: [(String, &Path, &Path); 3] = [
        (library.display().to_string(), &library, &library),
        (hard_disk.library.display().to_string(), &hard_disk.drive, &hard_disk.library),
        ("the NAS".to_string(), &nas.drive, &nas.library),
    ];
    let mut report = CardReport {
        shots: shots.len(),
        others: others.len(),
        undated: Vec::new(),
        places: places
            .iter()
            .map(|(name, drive, _)| Place { name: name.clone(), reachable: drive.is_dir(), missing: Vec::new() })
            .collect(),
    };
    let size = |f: &PathBuf| fs::metadata(f).map_or(0, |m| m.len());
    progress.start("Comparing the card with every copy", shots.iter().map(size).sum());
    for shot in &shots {
        progress.check()?;
        let name = shot.file_name().unwrap_or_default();
        let shown = name.to_string_lossy().into_owned();
        let folder = match taken_at(shot) {
            Ok(at) => date_folder(at),
            Err(_) => {
                report.undated.push(shown);
                progress.add(size(shot));
                continue;
            }
        };
        let copies: Vec<Option<PathBuf>> = places
            .iter()
            .zip(&report.places)
            .map(|((_, _, dir), place)| place.reachable.then(|| dir.join(&folder).join(name)))
            .collect();
        for (place, same) in report.places.iter_mut().zip(identical(shot, &copies, progress)?) {
            if place.reachable && !same {
                place.missing.push(shown.clone());
            }
        }
    }
    Ok(report)
}
