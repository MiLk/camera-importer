//! Import from a card, backup, and the check before formatting.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use camera_importer::backup::backup;
use camera_importer::card::check;
use camera_importer::import::import;
use camera_importer::progress::{Progress, STOPPED};
use camera_importer::settings::Settings;

/// The smallest file that has a camera date, padded to look different per `seed`.
fn photo(date: &str, seed: u8) -> Vec<u8> {
    let mut tiff = b"II*\0\x08\0\0\0\x01\0\x32\x01\x02\0\x14\0\0\0\x1a\0\0\0\0\0\0\0".to_vec();
    tiff.extend(date.as_bytes());
    tiff.push(0);
    let mut out = vec![0xff, 0xd8, 0xff, 0xe1];
    out.extend((tiff.len() as u16 + 8).to_be_bytes());
    out.extend(b"Exif\0\0");
    out.extend(tiff);
    out.extend(vec![seed; 9_000_000]);
    out
}

struct Drives {
    base: PathBuf,
    settings: Settings,
}

impl Drives {
    fn new(name: &str) -> Self {
        let base = std::env::temp_dir().join(format!("ci-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for d in ["card/DCIM/133_FUJI", "f/Camera/Import", "h", "nas"] {
            fs::create_dir_all(base.join(d)).unwrap();
        }
        let settings = Settings {
            library: Some(base.join("f/Camera")),
            hard_disk: Some(base.join("h")),
            nas: Some(base.join("nas")),
            nas_wait_seconds: 0,
            unsorted_year: Some(2026),
            ..Default::default()
        };
        Self { base, settings }
    }
    fn at(&self, path: &str) -> PathBuf {
        self.base.join(path)
    }
    fn put(&self, path: &str, bytes: &[u8]) {
        let p = self.at(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, bytes).unwrap();
    }
    fn read(&self, path: &str) -> Vec<u8> {
        fs::read(self.at(path)).unwrap()
    }
    fn age(&self, path: &str, days: u64) {
        let t = SystemTime::now() - Duration::from_secs(days * 86400);
        File::options().write(true).open(self.at(path)).unwrap().set_modified(t).unwrap();
    }
    fn run(&self) -> camera_importer::backup::BackupReport {
        backup(&self.settings, &Progress::default()).unwrap()
    }
}

impl Drop for Drives {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn no_partials(dir: &Path) -> bool {
    camera_importer::collect_files(dir).unwrap().iter().all(|f| !f.to_string_lossy().ends_with(".copying"))
}

#[test]
fn a_card_is_copied_once_and_left_alone() {
    let d = Drives::new("card");
    let a = photo("2025:12:25 10:00:00", 1);
    d.put("card/DCIM/133_FUJI/DSCF0001.JPG", &a);
    d.put("card/DCIM/133_FUJI/DSCF0002.JPG", &photo("2025:12:26 10:00:00", 2));
    d.put("card/DCIM/133_FUJI/DSCF0003.JPG", b"broken");
    d.put("card/System Volume Information/x.JPG", b"system");
    d.age("card/DCIM/133_FUJI/DSCF0001.JPG", 30);
    let (card, root) = (d.at("card"), d.at("f/Camera"));

    let r = import(&card, &root, &Progress::default()).unwrap();
    assert_eq!((r.moved, r.copied, r.already, r.left.len()), (0, 2, 0, 1));
    assert_eq!(d.read("f/Camera/2025_12/20251225/DSCF0001.JPG"), a);
    assert_eq!(d.read("card/DCIM/133_FUJI/DSCF0001.JPG"), a);
    let time = |p: &str| fs::metadata(d.at(p)).unwrap().modified().unwrap();
    assert_eq!(time("card/DCIM/133_FUJI/DSCF0001.JPG"), time("f/Camera/2025_12/20251225/DSCF0001.JPG"));

    let r = import(&card, &root, &Progress::default()).unwrap();
    assert_eq!((r.copied, r.already), (0, 2));

    // A folder of the library, or one around it, is refused.
    for wrong in ["f/Camera/2025_12", "f/Camera", "f"] {
        assert!(import(&d.at(wrong), &root, &Progress::default()).is_err(), "{wrong}");
    }
    assert!(no_partials(&d.base));
}

#[test]
fn stopping_leaves_no_half_files() {
    let d = Drives::new("stop");
    d.put("card/DCIM/133_FUJI/DSCF0001.JPG", &photo("2025:12:25 10:00:00", 1));
    d.put("f/Camera/2025_12/20251226/DSCF0002.JPG", &photo("2025:12:26 10:00:00", 2));
    let stopped = Progress::default();
    stopped.stop();
    assert_eq!(backup(&d.settings, &stopped).unwrap_err(), STOPPED);
    assert!(import(&d.at("card"), &d.at("f/Camera"), &stopped).is_err());
    assert!(!d.at("f/Camera/2025_12/20251225").exists());
    assert!(no_partials(&d.base));
}

#[test]
fn backup_copies_what_is_new_and_skips_what_it_should() {
    let mut d = Drives::new("backup");
    let a = photo("2025:12:25 10:00:00", 1);
    d.put("f/Camera/2025_12/20251225/DSCF0001.JPG", &a);
    d.put("f/Camera/2026_12/20261225/DSCF0009.JPG", &a);
    d.put("f/Camera/Import/DSCF0008.JPG", &a);
    d.put("f/Camera/2025_12/Thumbs.db", b"x");
    d.put("f/Camera/Other/notes.txt", b"notes");
    d.put("h/Camera/2020_12/20201225/DSCF0001.JPG", b"only on h");
    // Beside the library, so none of the app's business.
    d.put("f/Beside/a.jpg", b"stays on f");
    d.put("h/Private/a.jpg", b"stays on h");

    let r = d.run();
    assert!(r.is_complete());
    assert_eq!((r.local.copied, r.nas.unwrap().copied), (2, 3));
    assert_eq!(d.read("nas/Camera/2025_12/20251225/DSCF0001.JPG"), a);
    assert_eq!(d.read("nas/Camera/2020_12/20201225/DSCF0001.JPG"), b"only on h");
    for absent in [
        "h/Beside",
        "nas/Beside",
        "nas/Private",
        "h/Camera/2026_12",
        "nas/Camera/2026_12",
        "h/Camera/Import",
        "h/Camera/2025_12/Thumbs.db",
    ] {
        assert!(!d.at(absent).exists(), "{absent}");
    }

    let r = d.run();
    assert_eq!((r.local.copied, r.nas.unwrap().copied), (0, 0));

    // An edited selection replaces the older backup, without fuss.
    d.put("f/Camera/2025_12/20251225/selection.json", b"new");
    d.put("h/Camera/2025_12/20251225/selection.json", b"old!");
    d.age("h/Camera/2025_12/20251225/selection.json", 3);
    // Deleting an original never deletes its backup.
    fs::remove_file(d.at("f/Camera/Other/notes.txt")).unwrap();
    d.settings.include_unsorted = true;
    let r = d.run();
    assert!(r.local.set_aside.is_empty());
    assert_eq!(d.read("nas/Camera/2025_12/20251225/selection.json"), b"new");
    assert_eq!(d.read("nas/Camera/2026_12/20261225/DSCF0009.JPG"), a);
    assert_eq!(d.read("h/Camera/Other/notes.txt"), b"notes");
}

#[test]
fn an_interrupted_copy_is_repaired_and_kept_aside() {
    let d = Drives::new("repair");
    let a = photo("2025:04:20 10:00:00", 1);
    let path = "Camera/2025_04/20250420/DSCF0104.RAF";
    d.put(&format!("f/{path}"), &a);
    d.age(&format!("f/{path}"), 200);
    // What an interrupted copy leaves behind: full size, blank end, and today's date.
    let mut half = a.clone();
    half[4_000_000..].fill(0);
    d.put(&format!("h/{path}"), &half);
    // A good copy whose date alone is off isn't copied again.
    d.put("f/Camera/2025_04/20250420/DSCF0105.RAF", &a);
    d.age("f/Camera/2025_04/20250420/DSCF0105.RAF", 200);
    d.put("h/Camera/2025_04/20250420/DSCF0105.RAF", &a);

    let r = d.run();
    assert!(r.is_complete());
    assert_eq!(r.local.set_aside.len(), 1);
    assert_eq!(fs::read(&r.local.set_aside[0]).unwrap(), half);
    assert_eq!(d.read(&format!("h/{path}")), a);
    assert_eq!(d.read(&format!("nas/{path}")), a);
    assert!(!d.at("nas/Camera/_replaced").exists());
    let r = d.run();
    assert_eq!((r.local.copied, r.nas.unwrap().copied), (0, 0));
}

#[test]
fn missing_drives_are_never_mistaken_for_success() {
    let mut d = Drives::new("drives");
    d.put("f/Camera/2025_12/20251225/DSCF0001.JPG", &photo("2025:12:25 10:00:00", 1));
    d.settings.nas = Some(d.at("gone"));
    let r = d.run();
    assert!(!r.is_complete() && r.nas.is_none());
    assert_eq!(r.local.copied, 1);
    assert!(!d.at("gone").exists());
    d.settings.hard_disk = Some(d.at("gone"));
    assert!(backup(&d.settings, &Progress::default()).is_err());
    assert!(!d.at("gone").exists());
}

#[test]
fn a_card_is_only_safe_when_every_copy_is_identical() {
    let mut d = Drives::new("check");
    let a = photo("2025:12:25 10:00:00", 1);
    d.put("card/DCIM/133_FUJI/DSCF0001.JPG", &a);
    d.put("card/DCIM/133_FUJI/DSCF0002.JPG", &photo("2026:12:25 11:00:00", 2));
    d.put("card/DCIM/AUTPRINT.MRK", b"other");
    let (card, root) = (d.at("card"), d.at("f/Camera"));
    let look = |d: &Drives| check(&card, &d.settings, &Progress::default()).unwrap();
    let missing = |d: &Drives| look(d).places.iter().map(|p| p.missing.len()).collect::<Vec<_>>();

    assert_eq!(missing(&d), [2, 2, 2]);
    import(&card, &root, &Progress::default()).unwrap();
    d.run(); // leaves 2026 out
    assert_eq!(missing(&d), [0, 1, 1]);
    assert!(!look(&d).safe_to_format());

    d.settings.include_unsorted = true;
    d.run();
    let r = look(&d);
    assert!(r.safe_to_format(), "{r:?}");
    assert_eq!((r.shots, r.others), (2, 1));

    // One wrong byte on the NAS, same size and date.
    let p = "nas/Camera/2025_12/20251225/DSCF0001.JPG";
    let mut bad = a.clone();
    *bad.last_mut().unwrap() ^= 1;
    d.put(p, &bad);
    assert_eq!(missing(&d), [0, 0, 1]);
    d.put(p, &a);
    assert!(look(&d).safe_to_format());

    d.put("card/DCIM/133_FUJI/DSCF0004.JPG", b"no date");
    assert!(!look(&d).safe_to_format());
    fs::remove_file(d.at("card/DCIM/133_FUJI/DSCF0004.JPG")).unwrap();
    d.settings.nas = Some(d.at("gone"));
    assert!(!look(&d).safe_to_format());
    // A backup that isn't set is an error, not one place fewer to check.
    d.settings.nas = None;
    assert!(check(&card, &d.settings, &Progress::default()).is_err());
    assert!(backup(&d.settings, &Progress::default()).is_err());
    d.settings.nas = Some(d.at("nas"));

    fs::create_dir_all(d.at("empty")).unwrap();
    let r = check(&d.at("empty"), &d.settings, &Progress::default()).unwrap();
    assert!(!r.safe_to_format());
}

#[test]
fn a_sleeping_nas_is_waited_for() {
    let mut d = Drives::new("asleep");
    d.put("f/Camera/2025_12/20251225/DSCF0001.JPG", &photo("2025:12:25 10:00:00", 1));
    fs::rename(d.at("nas"), d.at("asleep")).unwrap();
    d.settings.nas_wait_seconds = 20;
    let (from, to) = (d.at("asleep"), d.at("nas"));
    let waking = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(3));
        fs::rename(from, to).unwrap();
    });
    let r = d.run();
    waking.join().unwrap();
    assert!(r.is_complete());
    assert_eq!(r.nas.unwrap().copied, 1);
}

#[test]
fn folders_start_empty_and_are_kept_in_the_file() {
    let d = Drives::new("settings");
    let path = d.at("app/settings.json");
    let fresh = Settings::load(&path).unwrap();
    assert_eq!((&fresh.library, &fresh.card, &fresh.hard_disk, &fresh.nas), (&None, &None, &None, &None));
    assert!(fresh.library().is_err() && fresh.places().is_err());
    assert!(fresh.check_folders().is_ok());

    d.settings.save(&path).unwrap();
    assert_eq!(Settings::load(&path).unwrap(), d.settings);
    // A misspelled name is an error rather than a folder that silently isn't used.
    fs::write(&path, br#"{"libary": "x"}"#).unwrap();
    assert!(Settings::load(&path).is_err());
}

#[test]
fn a_library_and_its_backups_have_to_be_apart() {
    let mut d = Drives::new("overlap");
    assert!(d.settings.places().is_ok());
    for hard_disk in ["f", "f/Camera", "f/Camera/Backup", "nas"] {
        d.settings.hard_disk = Some(d.at(hard_disk));
        assert!(d.settings.places().is_err(), "{hard_disk}");
        assert!(backup(&d.settings, &Progress::default()).is_err(), "{hard_disk}");
    }
    // Names that only start the same are fine.
    d.settings.hard_disk = Some(d.at("nas2"));
    assert!(d.settings.places().is_ok());
    d.settings.hard_disk = Some("somewhere".into());
    assert!(d.settings.places().is_err());
}
