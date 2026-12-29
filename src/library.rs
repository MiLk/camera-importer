//! The date folders (`YYYY_MM/YYYYMMDD`), which photos are picked, and exporting them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::NaiveDate;
use rayon::prelude::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::jpeg;
use crate::progress::Progress;

const SELECTION_FILE: &str = "selection.json";
/// What each export was made with, to tell when one is out of date.
const EXPORTED_FILE: &str = "exported.json";
const EXPORT_DIR: &str = "exports";
pub const EXPORT_EDGE: u32 = 2048;
pub const EXPORT_QUALITY: u8 = 90;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mark {
    Pick,
    Reject,
}

/// What was decided about one photo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "StoredChoice", into = "StoredChoice")]
pub struct Choice {
    pub mark: Option<Mark>,
    /// Exposure change in stops.
    pub exposure: f32,
}

/// In the file, a photo with no exposure change is just "pick" or "reject".
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(untagged)]
enum StoredChoice {
    Mark(Mark),
    Full {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mark: Option<Mark>,
        exposure: f32,
    },
}

impl From<StoredChoice> for Choice {
    fn from(stored: StoredChoice) -> Self {
        match stored {
            StoredChoice::Mark(mark) => Self { mark: Some(mark), exposure: 0. },
            StoredChoice::Full { mark, exposure } => Self { mark, exposure },
        }
    }
}

impl From<Choice> for StoredChoice {
    fn from(choice: Choice) -> Self {
        match choice {
            Choice { mark: Some(mark), exposure: 0. } => Self::Mark(mark),
            Choice { mark, exposure } => Self::Full { mark, exposure },
        }
    }
}

pub type Choices = BTreeMap<String, Choice>;

#[derive(Clone, Debug)]
pub struct DaySummary {
    pub date: NaiveDate,
    pub path: PathBuf,
    pub photos: usize,
    pub picks: usize,
    pub rejects: usize,
    /// JPEGs in the `exports` folder, whichever program wrote them.
    pub exports: usize,
}

#[derive(Debug)]
pub struct Day {
    pub date: NaiveDate,
    pub path: PathBuf,
    /// File names, in shooting order.
    pub photos: Vec<String>,
    pub choices: Choices,
}

fn has_jpeg_extension(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|e| e.eq_ignore_ascii_case("jpg"))
}

fn jpegs_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| has_jpeg_extension(n))
        .collect();
    names.sort();
    // The counter restarts at 0001 after 9999: if both ends are in one day, the
    // high numbers were taken first.
    let number = |n: &String| n.get(4..8).and_then(|d| d.parse::<u32>().ok());
    if names.first().and_then(number).is_some_and(|n| n < 1000)
        && names.last().and_then(number).is_some_and(|n| n >= 9000)
    {
        let split = names.partition_point(|n| number(n).is_some_and(|n| n < 5000));
        names.rotate_left(split);
    }
    names
}

/// The content of a JSON file, or the default if there is no such file.
fn read_json<T: Default + DeserializeOwned>(path: &Path) -> Result<T, String> {
    match fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|e| format!("Can't read {}: {e}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(format!("Can't read {}: {e}", path.display())),
    }
}

/// Write to a temporary file first, so an interruption never leaves half a file. It has
/// to be on the drive before the rename, or a power cut could keep only the name.
pub(crate) fn write_whole(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    File::create(&tmp)
        .and_then(|mut f| f.write_all(bytes).and_then(|_| f.sync_all()))
        .and_then(|_| fs::rename(&tmp, path))
        .map_err(|e| format!("Can't write {}: {e}", path.display()))
}

/// Every date folder holding JPEGs, newest first. RAW-only days are left out.
pub fn list_days(root: &Path) -> Vec<DaySummary> {
    let subdirs = |dir: &Path| -> Vec<PathBuf> {
        fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()
    };
    let mut days: Vec<DaySummary> = subdirs(root)
        .iter()
        .flat_map(|month| subdirs(month))
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?;
            let date = NaiveDate::parse_from_str(name, "%Y%m%d").ok().filter(|_| name.len() == 8)?;
            let month = path.parent()?.file_name()?.to_str()?;
            if month != date.format("%Y_%m").to_string() {
                return None;
            }
            let choices = read_json(&path.join(SELECTION_FILE)).unwrap_or_default();
            let day = Day { date, photos: jpegs_in(&path), choices, path };
            (!day.photos.is_empty()).then(|| day.summary())
        })
        .collect();
    days.sort_by_key(|d| std::cmp::Reverse(d.date));
    days
}

impl Day {
    pub fn open(summary: &DaySummary) -> Result<Self, String> {
        Ok(Self {
            date: summary.date,
            photos: jpegs_in(&summary.path),
            choices: read_json(&summary.path.join(SELECTION_FILE))?,
            path: summary.path.clone(),
        })
    }

    /// List the photos again, such as after an import. What was decided stays.
    pub fn reload_photos(&mut self) {
        self.photos = jpegs_in(&self.path);
    }

    pub fn choice(&self, name: &str) -> Choice {
        self.choices.get(name).copied().unwrap_or_default()
    }

    pub fn mark(&self, name: &str) -> Option<Mark> {
        self.choice(name).mark
    }

    fn put(&mut self, name: &str, choice: Choice) {
        if choice == Choice::default() {
            self.choices.remove(name);
        } else {
            self.choices.insert(name.to_string(), choice);
        }
    }

    /// Remember a decision, in the file as well.
    pub fn set_choice(&mut self, name: &str, choice: Choice) -> Result<(), String> {
        let before = self.choice(name);
        self.put(name, choice);
        let json = serde_json::to_vec_pretty(&self.choices).map_err(|e| e.to_string())?;
        // If it can't be saved, don't show it as if it were.
        write_whole(&self.path.join(SELECTION_FILE), &json).inspect_err(|_| self.put(name, before))
    }

    pub fn count(&self, mark: Mark) -> usize {
        self.photos.iter().filter(|p| self.mark(p) == Some(mark)).count()
    }

    /// The picked photos and their exposure changes.
    pub fn picks(&self) -> Vec<(String, f32)> {
        self.photos
            .iter()
            .map(|p| (p.clone(), self.choice(p)))
            .filter(|(_, c)| c.mark == Some(Mark::Pick))
            .map(|(p, c)| (p, c.exposure))
            .collect()
    }

    pub fn export_dir(&self) -> PathBuf {
        self.path.join(EXPORT_DIR)
    }

    pub fn summary(&self) -> DaySummary {
        DaySummary {
            date: self.date,
            path: self.path.clone(),
            photos: self.photos.len(),
            picks: self.count(Mark::Pick),
            rejects: self.count(Mark::Reject),
            exports: jpegs_in(&self.export_dir()).len(),
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Exported {
    exposure: f32,
    /// Size of the file written, to notice if something else changed it since.
    bytes: u64,
}

enum Outcome {
    Written(Exported),
    Updated(Exported),
    UpToDate,
    /// Something else made or edited the file that is there.
    Foreign,
}

#[derive(Debug, Default)]
pub struct ExportReport {
    pub written: usize,
    /// Written again because the exposure changed.
    pub updated: usize,
    /// Already in the export folder, left untouched.
    pub skipped: usize,
    /// Exposure changes not exported, to protect a file this program didn't write.
    pub protected: Vec<String>,
    /// Other JPEGs in the export folder that aren't in this selection.
    pub others: usize,
    pub errors: Vec<String>,
}

fn export_one(from: &Path, to: &Path, ev: f32, last: Option<&Exported>) -> Result<Outcome, String> {
    let shrink = |ev| {
        let jpeg = fs::read(from).map_err(|e| e.to_string())?;
        jpeg::shrink(&jpeg, EXPORT_EDGE, EXPORT_QUALITY, ev)
    };
    let write = |small: Vec<u8>| {
        write_whole(to, &small)?;
        Ok::<_, String>(Exported { exposure: ev, bytes: small.len() as u64 })
    };
    let Ok(there) = fs::metadata(to) else {
        return Ok(Outcome::Written(write(shrink(ev)?)?));
    };
    let last = last.filter(|l| l.bytes == there.len());
    if last.map_or(0., |l| l.exposure) == ev {
        return Ok(Outcome::UpToDate);
    }
    // Exports from before exposure changes existed are not on record, but a
    // fresh unchanged export comes out identical to them.
    if last.is_none() && fs::read(to).map_err(|e| e.to_string())? != shrink(0.)? {
        return Ok(Outcome::Foreign);
    }
    Ok(Outcome::Updated(write(shrink(ev)?)?))
}

/// Write a small copy of each photo to the day's `exports` folder. The only files it
/// replaces are its own, when their exposure has changed.
pub fn export(day: &Path, picks: &[(String, f32)], progress: &Progress) -> Result<ExportReport, String> {
    let dir = day.join(EXPORT_DIR);
    fs::create_dir_all(&dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
    let record_path = day.join(EXPORTED_FILE);
    let record: Mutex<BTreeMap<String, Exported>> = Mutex::new(read_json(&record_path)?);
    // After every photo: an export that is interrupted has to know its own files later.
    let remember = |name: &str, exported: Exported| {
        let mut record = record.lock().unwrap();
        record.insert(name.to_string(), exported);
        let json = serde_json::to_vec_pretty(&*record).map_err(|e| e.to_string())?;
        write_whole(&record_path, &json)
    };
    let target = |name: &str| Path::new(name).with_extension("jpg");

    progress.start("Exporting", picks.len() as u64);
    let results: HashMap<&str, Result<Outcome, String>> = picks
        .par_iter()
        .map(|(name, ev)| {
            let last = record.lock().unwrap().get(name).copied();
            let result = export_one(&day.join(name), &dir.join(target(name)), *ev, last.as_ref());
            let result = result.and_then(|outcome| {
                if let Outcome::Written(e) | Outcome::Updated(e) = outcome {
                    remember(name, e)?;
                }
                Ok(outcome)
            });
            progress.add(1);
            (name.as_str(), result)
        })
        .collect();

    let mut report = ExportReport::default();
    for (name, _) in picks {
        match &results[name.as_str()] {
            Ok(Outcome::Written(_)) => report.written += 1,
            Ok(Outcome::Updated(_)) => report.updated += 1,
            Ok(Outcome::UpToDate) => report.skipped += 1,
            Ok(Outcome::Foreign) => report.protected.push(name.clone()),
            Err(e) => report.errors.push(format!("{name}: {e}")),
        }
    }
    let ours: HashSet<String> =
        picks.iter().map(|(n, _)| target(n).to_string_lossy().to_lowercase()).collect();
    report.others = jpegs_in(&dir).iter().filter(|n| !ours.contains(&n.to_lowercase())).count();
    Ok(report)
}
