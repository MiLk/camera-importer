//! Copying a file so that a finished copy is always a complete and correct one.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::progress::Progress;

/// Added to the name while a copy is being written.
pub const PARTIAL: &str = ".copying";
pub(crate) const PIECE: usize = 4 << 20;
/// Drives are read in blocks of this size, or of one that divides it.
const BLOCK: usize = 4096;

/// Fill as much of `buf` as the file still has.
pub(crate) fn read_piece(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// Open a file so that reading it asks the drive, not the copy that Windows still has
/// in memory. The drive's or NAS's own memory is out of reach.
#[cfg(windows)]
fn open_direct(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
    OpenOptions::new().read(true).custom_flags(FILE_FLAG_NO_BUFFERING).open(path)
}

#[cfg(not(windows))]
fn open_direct(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Reads a copy from the drive it is on, so that comparing it proves what was stored.
pub(crate) struct DriveReader {
    path: PathBuf,
    file: File,
    size: u64,
    at: u64,
    /// Reads then have to line up with the drive's blocks, in the file and in memory.
    direct: bool,
    buf: Vec<u8>,
    /// Where in `buf` a block starts.
    aligned: usize,
}

impl DriveReader {
    pub fn open(path: &Path) -> io::Result<Self> {
        let (file, direct) = match open_direct(path) {
            Ok(file) => (file, true),
            Err(_) => (File::open(path)?, false),
        };
        let buf = vec![0; PIECE + BLOCK];
        let aligned = buf.as_ptr().align_offset(BLOCK);
        Ok(Self { path: path.to_path_buf(), size: file.metadata()?.len(), file, at: 0, direct, buf, aligned })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// The next `PIECE` bytes. Only the end of the file is shorter.
    pub fn next_piece(&mut self) -> io::Result<&[u8]> {
        let piece = self.aligned..self.aligned + PIECE;
        let mut read = Err(ErrorKind::Unsupported.into());
        if self.direct {
            let left = self.size.saturating_sub(self.at).min(PIECE as u64) as usize;
            read = read_blocks(&mut self.file, &mut self.buf[piece.clone()], left);
        }
        if read.is_err() {
            // Not every drive or network share can do it. Carry on the ordinary way.
            if self.direct {
                self.direct = false;
                self.file = File::open(&self.path)?;
                self.file.seek(SeekFrom::Start(self.at))?;
            }
            read = read_piece(&mut self.file, &mut self.buf[piece]);
        }
        let n = read?;
        self.at += n as u64;
        Ok(&self.buf[self.aligned..self.aligned + n])
    }
}

/// Read exactly `wanted` bytes, always asking for whole blocks.
fn read_blocks(file: &mut File, buf: &mut [u8], wanted: usize) -> io::Result<usize> {
    let mut filled = 0;
    while filled < wanted {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    if filled == wanted { Ok(filled) } else { Err(ErrorKind::UnexpectedEof.into()) }
}

/// Compare a file with its copy, byte for byte. The copy is read from its drive.
/// Adds the bytes compared to the progress.
pub fn same_content(original: &Path, copy: &Path, progress: &Progress) -> Result<bool, String> {
    let fail = |p: &Path, e: io::Error| format!("{}: {e}", p.display());
    let mut file = File::open(original).map_err(|e| fail(original, e))?;
    let mut reader = DriveReader::open(copy).map_err(|e| fail(copy, e))?;
    let mut expected = vec![0; PIECE];
    loop {
        progress.check()?;
        let n = read_piece(&mut file, &mut expected).map_err(|e| fail(original, e))?;
        if reader.next_piece().map_err(|e| fail(copy, e))? != &expected[..n] {
            return Ok(false);
        }
        progress.add(n as u64);
        if n < PIECE {
            return Ok(true);
        }
    }
}

/// Compare the start, middle and end of two files of the same size. That tells two
/// photos apart, and finds a copy that was interrupted, without reading a whole card.
pub(crate) fn same_samples(a: &Path, b: &Path, size: u64) -> Result<bool, String> {
    const SAMPLE: u64 = 64 * 1024;
    let sample = |path: &Path, at: u64| -> Result<Vec<u8>, String> {
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|mut f| {
                f.seek(SeekFrom::Start(at))?;
                f.take(SAMPLE).read_to_end(&mut bytes)
            })
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(bytes)
    };
    for at in [0, size / 2, size.saturating_sub(SAMPLE)] {
        if sample(a, at)? != sample(b, at)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Copy `from` to `to`, read the copy back to compare it, and only then give it its
/// name. An interruption can't leave something that looks like the finished file.
///
/// Progress advances by twice the size: once to copy, once to check.
pub fn copy_checked(from: &Path, to: &Path, replace: bool, progress: &Progress) -> Result<(), String> {
    let partial = partial_path(to);
    let result = (|| {
        let fail = |e: std::io::Error| e.to_string();
        if let Some(dir) = to.parent() {
            fs::create_dir_all(dir).map_err(fail)?;
        }
        let mut src = File::open(from).map_err(fail)?;
        let modified = src.metadata().and_then(|m| m.modified()).map_err(fail)?;
        let mut dst = File::create(&partial).map_err(fail)?;
        let mut buf = vec![0; PIECE];
        loop {
            progress.check()?;
            let n = read_piece(&mut src, &mut buf).map_err(fail)?;
            dst.write_all(&buf[..n]).map_err(fail)?;
            progress.add(n as u64);
            if n < PIECE {
                break;
            }
        }
        dst.sync_all().map_err(fail)?;
        drop(dst);
        if !same_content(from, &partial, progress)? {
            return Err("The copy came out different from the original".to_string());
        }
        set_modified(&partial, modified).map_err(fail)?;
        if !replace && to.exists() {
            return Err("A file with that name appeared meanwhile".to_string());
        }
        fs::rename(&partial, to).map_err(fail)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

pub(crate) fn set_modified(path: &Path, time: std::time::SystemTime) -> std::io::Result<()> {
    OpenOptions::new().write(true).open(path)?.set_modified(time)
}

fn partial_path(to: &Path) -> PathBuf {
    let mut name = to.as_os_str().to_os_string();
    name.push(PARTIAL);
    name.into()
}

/// Fail early rather than halfway if a drive is too full.
pub(crate) fn check_space(folder: &Path, needed: u64) -> Result<(), String> {
    let existing = folder.ancestors().find(|p| p.exists()).unwrap_or(folder);
    // Some network drives don't tell; then the copy itself has to find out.
    match fs4::available_space(existing) {
        Ok(free) if free < needed => Err(format!(
            "Not enough space in {}: {} needed, {} free",
            folder.display(),
            gigabytes(needed),
            gigabytes(free)
        )),
        _ => Ok(()),
    }
}

pub fn gigabytes(bytes: u64) -> String {
    let gb = bytes as f64 / 1e9;
    if gb < 10. { format!("{gb:.1} GB") } else { format!("{gb:.0} GB") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ci-copy-{name}-{}", std::process::id()))
    }

    fn read_all(mut reader: DriveReader) -> Vec<u8> {
        let mut all = Vec::new();
        loop {
            let piece = reader.next_piece().unwrap();
            all.extend(piece);
            if piece.len() < PIECE {
                return all;
            }
        }
    }

    #[test]
    fn a_copy_is_read_whole_whatever_its_size() {
        let path = scratch("sizes");
        for size in [0, 1, BLOCK - 1, BLOCK, BLOCK + 1, PIECE - 1, PIECE, PIECE + 1, 2 * PIECE + BLOCK] {
            let bytes: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            fs::write(&path, &bytes).unwrap();
            assert!(read_all(DriveReader::open(&path).unwrap()) == bytes, "{size}");

            // Longer, shorter or different at the very end is not the same.
            let original = scratch("original");
            fs::write(&original, &bytes).unwrap();
            let same = || same_content(&original, &path, &Progress::default()).unwrap();
            assert!(same(), "{size}");
            fs::write(&path, [&bytes[..], b"x"].concat()).unwrap();
            assert!(!same(), "{size} and longer");
            if let Some(shorter) = size.checked_sub(1) {
                fs::write(&path, &bytes[..shorter]).unwrap();
                assert!(!same(), "{size} and shorter");
                fs::write(&path, [&bytes[..shorter], &[!bytes[shorter]]].concat()).unwrap();
                assert!(!same(), "{size} and different");
            }
            fs::remove_file(original).unwrap();
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_drive_that_cannot_be_read_directly_is_read_the_ordinary_way() {
        let path = scratch("fallback");
        fs::write(&path, vec![1; PIECE + 10]).unwrap();
        let mut reader = DriveReader::open(&path).unwrap();
        assert_eq!(reader.next_piece().unwrap().len(), PIECE);
        // The size no longer fits, so reading whole blocks fails halfway.
        OpenOptions::new().append(true).open(&path).unwrap().write_all(&[2; 5]).unwrap();
        assert_eq!(reader.next_piece().unwrap(), [vec![1; 10], vec![2; 5]].concat());
        assert!(!reader.direct);
        fs::remove_file(path).unwrap();
    }
}
