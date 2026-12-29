//! The JPEG preview embedded in a Fujifilm RAF, which carries a standard EXIF block.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

// A big-endian u32 pair at a fixed place in the header points at the preview.
const JPEG_OFFSET_POS: usize = 84;
const JPEG_LENGTH_POS: usize = 88;
const HEADER_LEN: usize = JPEG_LENGTH_POS + 4;
const MAGIC: &[u8] = b"FUJIFILMCCD-RAW";

/// The first `max` bytes of the preview.
pub fn embedded_jpeg_start(path: &Path, max: u64) -> Result<Vec<u8>, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut header = [0; HEADER_LEN];
    if file.read_exact(&mut header).is_err() || !header.starts_with(MAGIC) {
        return Err("Not a valid RAF file".into());
    }
    let be_u32 = |at: usize| u32::from_be_bytes(header[at..at + 4].try_into().unwrap()) as u64;
    let mut start = Vec::new();
    file.seek(SeekFrom::Start(be_u32(JPEG_OFFSET_POS)))
        .and_then(|_| file.take(max.min(be_u32(JPEG_LENGTH_POS))).read_to_end(&mut start))
        .map_err(|e| e.to_string())?;
    Ok(start)
}
