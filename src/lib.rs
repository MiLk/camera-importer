use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;

pub mod awake;
pub mod backup;
pub mod card;
pub mod copy;
pub mod import;
pub mod jpeg;
pub mod library;
pub mod log;
mod mov;
pub mod progress;
mod raf;
pub mod settings;

/// Enough of a photo to include its EXIF block and the camera's thumbnail.
pub const PHOTO_START: u64 = 256 * 1024;

/// Folders Windows keeps on every drive. They can't be read, and hold no photos.
const SYSTEM_DIRS: [&str; 2] = ["System Volume Information", "$RECYCLE.BIN"];

/// Every file in `dir` and its subfolders, in order.
pub fn collect_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    let mut files = Vec::new();
    for entry in entries {
        if entry.file_type()?.is_dir() {
            if !SYSTEM_DIRS.iter().any(|d| entry.file_name().eq_ignore_ascii_case(d)) {
                files.append(&mut collect_files(&entry.path())?);
            }
        } else {
            files.push(entry.path());
        }
    }
    Ok(files)
}

/// Windows ignores upper and lower case in names, so this does too.
fn has_extension(p: &Path, extension: &str) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case(extension))
}

pub fn is_video(p: &Path) -> bool {
    has_extension(p, "MOV")
}

/// Whether this is something the camera shoots: JPG, RAF or MOV.
pub fn is_shot(p: &Path) -> bool {
    is_video(p) || has_extension(p, "JPG") || has_extension(p, "RAF")
}

/// When a photo or video was taken, in the camera's local time. Reads only the
/// start of the file, so that going through a whole card stays quick.
pub fn taken_at(p: &Path) -> Result<NaiveDateTime, String> {
    let text = if is_video(p) {
        mov::date_time(p)?
    } else if has_extension(p, "RAF") {
        jpeg::date_time(&raf::embedded_jpeg_start(p, PHOTO_START)?)?
    } else {
        let mut start = Vec::new();
        File::open(p)
            .and_then(|f| f.take(PHOTO_START).read_to_end(&mut start))
            .map_err(|e| e.to_string())?;
        jpeg::date_time(&start)?
    };
    NaiveDateTime::parse_from_str(text.trim_matches(char::from(0)).trim(), "%Y:%m:%d %H:%M:%S")
        .map_err(|e| format!("Bad date {text:?}: {e}"))
}

/// The date folder of a photo or video, below the library's root.
pub fn date_folder(at: NaiveDateTime) -> PathBuf {
    at.format("%Y_%m/%Y%m%d").to_string().into()
}
