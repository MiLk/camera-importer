# camera-importer

A small Windows app for photos from a **Fujifilm X-T30**. It files them by date,
helps pick the good ones, exports small copies to share, and backs everything up.

```
D:/Photos/Camera/
├── Import/                 photos waiting to be filed
└── 2024_05/
    └── 20240515/
        ├── DSCF1234.JPG
        ├── DSCF1234.RAF
        ├── selection.json  what was picked, and exposure changes
        └── exports/        small copies of the picks
```

## Installation

You need a [Rust toolchain](https://rustup.rs/), the Microsoft C++ build tools and
a Windows SDK. Then:

```bash
cargo build --release
```

The app is `target\release\camera-importer.exe`. Copy it wherever you like. Use the
release build: the debug build is slow with photos.

## The window

Start the app without arguments to open it. The first time, it asks for the folders
to use:

- **Photo library:** where photos are filed by date. Its `Import` folder holds the
  photos waiting to be filed.
- **Memory card** (optional): adds buttons to import from it and to check it.
- **Backups:** see below.

**Folders...** changes them later.

- **Import these** moves what is in the `Import` folder to the date folders.
- **Import from the card** and **Import from folder...** copy from a memory card, or
  any other folder. The originals stay there.
- **Export** writes a copy of each picked photo, 2048 pixels on its long edge, to
  the day's `exports` folder.
- **Back up now** runs the backups, one after the other.
- **Check the card** and **Check a card...** compare every photo and video on a card with the copies in
  the library and in every backup of it. Only format the card if it says
  "Safe to format".

### Backups

A backup copies what is new or changed in one folder to another. There can be several,
and one can carry on from where another ends:

1. `D:/Photos` to `G:/Backup`
2. `G:/Backup` to `//nas/photos`, leaving out `Private`

The second also copies what was only in `G:/Backup`. A folder that is left out isn't
copied, but a copy made earlier isn't deleted either.

If one backup can't run, for example because a drive is missing, the others still do,
and the app says that it isn't complete. If a folder to leave out can't be found, its
backup copies nothing, in case the name is misspelled. The `Import` folder is never
backed up, and neither are the Recycle Bin and the other folders that Windows keeps on a
drive. A link to another folder isn't followed: the backup reports it and isn't complete,
unless the link is left out.

A network folder gets 90 seconds to wake up. For a NAS that has a drive letter, choose
**Wait for it** next to the backup.

### Picking photos

Choose a day on the left to go through its JPEGs:

| Key                 | What it does                                      |
| ------------------- | ------------------------------------------------- |
| Arrows, Home, End   | Go to another photo                               |
| P / X / U           | Pick, reject, or clear the mark                   |
| E / D (or + / -)    | Brighter or darker, by 1/4 stop, up to 2 stops    |
| R                   | Reset the exposure                                |
| Z or Space          | Zoom to 100% and back                             |
| 1 / 2 / 3 / 4       | Show all, undecided, picked or rejected photos    |
| Ctrl+Z              | Undo                                              |

Exposure changes only apply on screen and to exports, never to the original.

## In a terminal

The same jobs work without the window:

```bash
camera-importer import            # from the Import folder
camera-importer import "E:/DCIM"  # from a card
camera-importer backup
camera-importer check "E:/DCIM"
camera-importer --help
```

They use the folders chosen in the window. `--settings FILE` uses another settings
file, to work with another library. It also works in a desktop shortcut: right-click
it, choose **Properties**, and add it to the end of **Target**:

```
"D:\Tools\camera-importer.exe" --settings "D:\Tools\other-library.json"
```

## Settings

All of this is kept in `%APPDATA%\camera-importer\settings.json`. Close the app
before editing it:

```json
{
  "library": "D:/Photos/Camera",
  "card": "E:/DCIM",
  "backups": [
    { "from": "D:/Photos", "to": "G:/Backup" },
    { "from": "G:/Backup", "to": "//nas/photos", "exclude": ["Private"], "wait_seconds": 120 }
  ],
  "unsorted_year": 2024
}
```

With `unsorted_year`, that year of the library is left out of the backups until you tick
its box in the window. `wait_seconds` is how long to wait for a drive that is asleep: 90
by default for a network folder, 0 for others.

## Log

Every import, export, backup and card check is written to `settings.log`, next to the
settings file, with the files that couldn't be copied. **Log** in the window opens it. A
run that has a start but no end was interrupted, for example because the app was closed.

## What it handles

- `.JPG`, `.RAF` and `.MOV` files, in upper or lower case. Other files stay where
  they are and are reported.
- The date comes from the photo's EXIF data. For a RAF it is read from the JPEG
  inside, and for a video from the data the camera adds to it. A file without a
  readable date is reported and left in place, and the rest continue.
- A JPG and RAF of the same name, in the same folder, are always filed together.
- An original is never changed or replaced. If a different photo of the same name
  is already there, the new one is reported and left in place.
- A backup never deletes anything.

## Development

```bash
cargo run --release     # build and open the window
cargo test --release    # tests for everything except the window
cargo clippy            # lints
```

See `CLAUDE.md` for a tour of the source and the rules to keep.
