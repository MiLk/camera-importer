//! Copying a file so that a finished copy is always a complete and correct one.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use crate::progress::Progress;

/// Added to the name while a copy is being written.
pub const PARTIAL: &str = ".copying";
const PIECE: usize = 4 << 20;

/// Fill as much of `buf` as the file still has.
pub(crate) fn read_piece(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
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

/// Compare two files byte for byte. Adds the bytes compared to the progress.
pub fn same_content(a: &Path, b: &Path, progress: &Progress) -> Result<bool, String> {
    let open = |p: &Path| File::open(p).map_err(|e| format!("{}: {e}", p.display()));
    let (mut fa, mut fb) = (open(a)?, open(b)?);
    let (mut from_a, mut from_b) = (vec![0; PIECE], vec![0; PIECE]);
    loop {
        progress.check()?;
        let na = read_piece(&mut fa, &mut from_a).map_err(|e| format!("{}: {e}", a.display()))?;
        let nb = read_piece(&mut fb, &mut from_b).map_err(|e| format!("{}: {e}", b.display()))?;
        if from_a[..na] != from_b[..nb] {
            return Ok(false);
        }
        progress.add(na as u64);
        if na < PIECE {
            return Ok(true);
        }
    }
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
