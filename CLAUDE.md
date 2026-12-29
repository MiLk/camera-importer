# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Overview

`camera-importer` is a personal Rust app for photos from a Fujifilm X-T30. Its
window (built with [gpui](https://gpui.rs/docs/)) does five things:

1. **Import:** bring JPG, RAF and MOV files into a date-partitioned tree
   (`YYYY_MM/YYYYMMDD/`), by capture date. Files in the library's own `Import`
   folder are moved; from any other folder (a card) they are copied.
2. **Select:** go through a day's JPEGs and mark each one picked or rejected,
   with an optional exposure change (-2 to +2 stops).
3. **Export:** write a small copy of the picks (2048 px, quality 90) to the
   day's `exports` folder, for Google Photos.
4. **Back up:** run a list of backups in order, each copying what is new in one folder
   to another. They can be chained: library to hard disk, then hard disk to NAS.
5. **Check a card:** compare every shot on it, byte for byte, with the library and
   every backup of it, to know that it can be formatted.

## Commands

```bash
cargo run --release              # open the window
cargo run --release -- import [FOLDER]   # the same jobs without a window
cargo run --release -- backup
cargo run --release -- check FOLDER
cargo run --release -- --settings FILE   # use other folders, such as for testing
cargo test --release             # tests for everything except the window
```

On Windows, gpui needs the MSVC C++ build tools and a Windows SDK. A release
build also needs `fxc.exe`, which comes with the SDK.

## Folders

No folder is built in. They are chosen in the window (**Folders...**) and kept in
`%APPDATA%/camera-importer/settings.json`, described by `Settings` in
`src/settings.rs`:

- `library`: import files photos here. Photos waiting to be filed are in its `Import`
  folder.
- `card` (optional): where a memory card shows up.
- `backups`: each has `from`, `to`, and optionally `exclude` (folders inside `from`)
  and `wait_seconds` (90 by default for a network folder, 0 for others).
- `unsorted_year` (optional): a year of the library to leave out of the backups.

**This repository is public.** Keep real folder, drive, computer and people's names
out of code, tests, documentation and commit messages. Use made-up ones.

## Architecture

- `src/main.rs`: arguments, and importing in the terminal.
- `src/ui.rs`: the window. One view, `ImporterView`, holds all state. Photos are
  decoded on background tasks: the current photo and its neighbours at 2560 px,
  the full size only while zoomed. Images that leave that set are released with
  `cx.drop_image`, otherwise they stay in GPU memory.
- `src/library.rs`: listing days, `selection.json`, exporting.
- `src/import.rs`: moving files into date folders. For a card, `is_imported` compares
  samples of files that are there already, as reading them all would take too long.
- `src/jpeg.rs`: decoding, resizing, orientation, the exposure curve, and copying
  EXIF to exports.
- `src/mov.rs`: the recording date of a video, from the EXIF-style table Fujifilm
  puts in `moov/udta/MVTG`. Don't use `mvhd`: it can be local time or UTC.
- `src/copy.rs`: `copy_checked`, the only way files are copied. It writes to
  `NAME.copying`, reads that back to compare it, then renames it. `DriveReader` reads
  copies past Windows' own memory, and the ordinary way where a drive can't do that.
- `src/settings.rs`: the folders, and checking that they make sense.
- `src/backup.rs`: running the backups. `src/card.rs`: the card check.
- `src/log.rs`: every job's start and end, in a `.log` file next to the settings file.
- `src/describe.rs`: what the window, the terminal and the log say about each job.
- `src/progress.rs`: progress and stop flag, shared with the window.
- `src/awake.rs`: stops Windows from sleeping during a job.
- `src/lib.rs`, `src/raf.rs`: file walking and capture dates, reading only the
  start of each file. A RAF's date is in its embedded JPEG (offset/length are
  big-endian u32s at 84/88). `shot_dates` gives a JPG and RAF with the same stem
  (ignoring case) in the same folder one date, for the import and the card check alike.

## Rules to keep

- Never modify, delete or overwrite an original. Import refuses to replace a
  file that has different content. Export only replaces files it wrote itself,
  when their exposure changed; `exported.json` in the day's folder records them,
  after each photo, so that an interrupted export still knows its own.
- Marks and exposure are saved to `selection.json` in the day's folder on every
  key press. A file that can't be parsed is an error, never replaced with an
  empty one. An entry is `"pick"`, `"reject"` or `{"mark": ..., "exposure": ...}`.
- Backup never deletes. A backup file that is older than the original is replaced;
  one that is newer but different (usually an interrupted copy by another
  program) goes to `_replaced/DATE/` first. Don't skip files just because the
  backup is newer: an interrupted copy has the full size and a recent date.
- Excluded folders may be private. An `exclude` that matches nothing is probably
  misspelled, so that backup stops before it copies anything.
- `Settings::check_folders` refuses backups that could harm originals: into the
  library or the card, into a folder an earlier backup reads, or two into one folder.
- One backup failing doesn't stop the next, but then the whole isn't complete.
- A backup that fails or is stopped halfway still reports what it did. If a drive is
  gone it gives up, rather than trying every other file.
- Backup never follows links. They are errors, unless they are left out.
- The card check finds the copies with `Settings::library_copies`, which follows the
  library through the backups. Without any, a card is never safe. It refuses the library
  and its copies, which would be compared with themselves.
- A NAS may be asleep: `settings::reach` keeps trying before giving up.
- A missing drive is an error or an incomplete backup, never a success.
- `unsorted_year`, if set, is left out of the backups unless its box is ticked.
- A settings file that can't be read is an error, and is never saved over.
- In the window, how a job went (`result`) stays until it's closed or another job
  starts. Only a `notice` goes away with the next action.
- Exposure is only applied on screen and to exports.
- Only `.JPG`, `.RAF` and `.MOV` are imported, in upper or lower case. Other
  files, and files without a readable date, stay where they are and are reported.
- Videos are only imported: the window doesn't list or play them.
- Days with only RAF files are not listed for selection.
