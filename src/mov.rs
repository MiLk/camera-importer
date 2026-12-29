//! The recording date of a Fujifilm MOV.

use std::fs::File;
use std::io::Read;
use std::path::Path;

/// The camera writes the `moov` box, about 1 MB, before the video itself.
const HEADER_BYTES: u64 = 4 * 1024 * 1024;
const TAG_DATE_TIME: u16 = 0x0132;
/// `MVTG` holds an EXIF-style tag table after this many bytes. Offsets inside
/// the table count from its start.
const MVTG_PREFIX: usize = 16;

fn find_box<'a>(mut data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    loop {
        let size = u32::from_be_bytes(data.get(..4)?.try_into().ok()?) as usize;
        let name = data.get(4..8)?;
        if name == kind {
            return data.get(8..size);
        }
        if size < 8 {
            return None;
        }
        data = data.get(size..)?;
    }
}

fn find_date(header: &[u8]) -> Option<String> {
    let moov = find_box(header, b"moov")?;
    let table = find_box(find_box(moov, b"udta")?, b"MVTG")?.get(MVTG_PREFIX..)?;
    let u16_at = |at: usize| Some(u16::from_le_bytes(table.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(table.get(at..at + 4)?.try_into().ok()?));
    let entry = (0..u16_at(0)? as usize)
        .map(|i| 2 + i * 12)
        .find(|at| u16_at(*at) == Some(TAG_DATE_TIME))?;
    let (len, offset) = (u32_at(entry + 4)? as usize, u32_at(entry + 8)? as usize);
    let text = table.get(offset..offset.checked_add(len)?)?;
    Some(String::from_utf8_lossy(text).into_owned())
}

/// When the recording started, in the camera's local time, like a photo's EXIF.
///
/// The standard `mvhd` date is no use here: depending on the camera's settings
/// it is local time or UTC, with nothing to tell which.
pub fn date_time(path: &Path) -> Result<String, String> {
    let mut header = Vec::new();
    File::open(path)
        .and_then(|f| f.take(HEADER_BYTES).read_to_end(&mut header))
        .map_err(|e| e.to_string())?;
    find_date(&header).ok_or_else(|| "No recording date found".to_string())
}
