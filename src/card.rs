//! Checking that everything on a memory card exists elsewhere before it is formatted.

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::copy::{read_piece, DriveReader, PIECE};
use crate::import::inside;
use crate::progress::Progress;
use crate::settings::{reach, Settings};
use crate::{collect_files, date_folder, is_shot, shot_dates};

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
    let mut open: Vec<Option<DriveReader>> = copies
        .iter()
        .map(|p| DriveReader::open(p.as_ref()?).ok().filter(|copy| copy.size() == size))
        .collect();
    let mut expected = vec![0; PIECE];
    loop {
        progress.check()?;
        let n = read_piece(&mut file, &mut expected).map_err(fail)?;
        // All places at once: the slowest drive sets the pace, not their sum.
        open.par_iter_mut().for_each(|slot| {
            let Some(copy) = slot else { return };
            let same = copy.next_piece().is_ok_and(|piece| piece == &expected[..n]);
            if !same {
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
    let root = settings.library()?.to_path_buf();
    let copies = settings.library_copies();
    if copies.is_empty() {
        return Err("No backup of the photo library is set up, so a card is never safe to format.".into());
    }
    progress.start("Reading the card", 0);
    let files = collect_files(card).map_err(|e| format!("Can't read {}: {e}", card.display()))?;
    let (shots, others): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| is_shot(f));
    // This gives a sleeping NAS time to wake up; the places below note if it didn't.
    for copy in &copies {
        let _ = reach(&copy.drive, copy.wait, progress)?;
    }

    // How to tell that each place is there, and its library folder.
    let backups = copies.iter().map(|c| (c.drive.as_path(), c.library.as_path()));
    let places: Vec<(&Path, &Path)> = std::iter::once((root.as_path(), root.as_path())).chain(backups).collect();
    // A copy is always identical to itself, which says nothing about the others.
    if let Some((_, copy)) = places.iter().find(|(_, copy)| inside(card, copy) || inside(copy, card)) {
        return Err(format!(
            "{} isn't a card: it overlaps {}, which cards are compared with.",
            card.display(),
            copy.display()
        ));
    }
    let mut report = CardReport {
        shots: shots.len(),
        others: others.len(),
        undated: Vec::new(),
        places: places
            .iter()
            .map(|(drive, library)| Place { name: library.display().to_string(), reachable: drive.is_dir(), missing: Vec::new() })
            .collect(),
    };
    let size = |f: &Path| fs::metadata(f).map_or(0, |m| m.len());
    let bytes = shots.iter().map(|s| size(s)).sum();
    // Dated as an import does, to look for each shot where that put it.
    let dated = shot_dates(shots, progress)?;
    progress.start("Comparing the card with every copy", bytes);
    for (shot, at) in &dated {
        progress.check()?;
        let name = shot.file_name().unwrap_or_default();
        let shown = name.to_string_lossy().into_owned();
        let folder = match at {
            Ok(at) => date_folder(*at),
            Err(_) => {
                report.undated.push(shown);
                progress.add(size(shot));
                continue;
            }
        };
        let copies: Vec<Option<PathBuf>> = places
            .iter()
            .zip(&report.places)
            .map(|((_, dir), place)| place.reachable.then(|| dir.join(&folder).join(name)))
            .collect();
        for (place, same) in report.places.iter_mut().zip(identical(shot, &copies, progress)?) {
            if place.reachable && !same {
                place.missing.push(shown.clone());
            }
        }
    }
    Ok(report)
}
