//! Import from a card, backup, and the check before formatting.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use camera_importer::backup::{backup, BackupReport};
use camera_importer::card::check;
use camera_importer::import::import;
use camera_importer::log::{log_path, Run};
use camera_importer::progress::{Progress, STOPPED};
use camera_importer::settings::{Backup, Settings};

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

fn job(from: PathBuf, to: PathBuf) -> Backup {
    Backup { from, to, ..Default::default() }
}

/// How many files each backup copied.
fn copied(report: &BackupReport) -> Vec<usize> {
    report.steps.iter().map(|s| s.copied).collect()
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
            backups: vec![job(base.join("f"), base.join("h")), job(base.join("h"), base.join("nas"))],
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
    fn run(&self) -> BackupReport {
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
    d.put("f/Beside/a.jpg", b"beside the library");
    d.put("h/Private/deep/a.jpg", b"stays on h");
    d.put("h/Beside/Private/a.jpg", b"another folder of that name");
    // Upper and lower case are the same folder on Windows.
    d.settings.backups[1].exclude = vec!["private".into()];

    let r = d.run();
    assert!(r.is_complete());
    assert_eq!(copied(&r), [3, 5]);
    assert_eq!(d.read("nas/Camera/2025_12/20251225/DSCF0001.JPG"), a);
    assert_eq!(d.read("nas/Camera/2020_12/20201225/DSCF0001.JPG"), b"only on h");
    assert_eq!(d.read("nas/Beside/a.jpg"), b"beside the library");
    assert!(d.at("nas/Beside/Private/a.jpg").exists());
    for absent in [
        "nas/Private",
        "h/Camera/2026_12",
        "nas/Camera/2026_12",
        "h/Camera/Import",
        "h/Camera/2025_12/Thumbs.db",
    ] {
        assert!(!d.at(absent).exists(), "{absent}");
    }

    let r = d.run();
    assert_eq!(copied(&r), [0, 0]);

    // An edited selection replaces the older backup, without fuss.
    d.put("f/Camera/2025_12/20251225/selection.json", b"new");
    d.put("h/Camera/2025_12/20251225/selection.json", b"old!");
    d.age("h/Camera/2025_12/20251225/selection.json", 3);
    // Deleting an original never deletes its backup.
    fs::remove_file(d.at("f/Camera/Other/notes.txt")).unwrap();
    d.settings.include_unsorted = true;
    let r = d.run();
    assert!(r.steps[0].set_aside.is_empty());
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
    assert_eq!(r.steps[0].set_aside.len(), 1);
    assert_eq!(fs::read(&r.steps[0].set_aside[0]).unwrap(), half);
    assert_eq!(d.read(&format!("h/{path}")), a);
    assert_eq!(d.read(&format!("nas/{path}")), a);
    assert!(!d.at("nas/_replaced").exists());
    let r = d.run();
    assert_eq!(copied(&r), [0, 0]);
}

#[test]
fn missing_drives_are_never_mistaken_for_success() {
    let mut d = Drives::new("drives");
    d.put("f/Camera/2025_12/20251225/DSCF0001.JPG", &photo("2025:12:25 10:00:00", 1));
    d.settings.backups[1].to = d.at("gone");
    let r = d.run();
    assert!(!r.is_complete() && r.steps[1].problem.is_some());
    assert_eq!(copied(&r), [1, 0]);
    // The first one failing doesn't keep the second from its work.
    d.put("h/older.jpg", b"only on h");
    d.settings.backups = vec![job(d.at("gone"), d.at("h")), job(d.at("h"), d.at("nas"))];
    let r = d.run();
    assert!(!r.is_complete() && r.steps[0].problem.is_some());
    assert_eq!(copied(&r), [0, 2]);
    assert!(!d.at("gone").exists());
    d.settings.backups.clear();
    assert!(backup(&d.settings, &Progress::default()).is_err());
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
    d.settings.backups[1].to = d.at("gone");
    assert!(!look(&d).safe_to_format());
    d.settings.backups[1].to = d.at("nas");

    fs::create_dir_all(d.at("empty")).unwrap();
    let r = check(&d.at("empty"), &d.settings, &Progress::default()).unwrap();
    assert!(!r.safe_to_format());
}

#[test]
fn a_sleeping_nas_is_waited_for() {
    let mut d = Drives::new("asleep");
    d.put("f/Camera/2025_12/20251225/DSCF0001.JPG", &photo("2025:12:25 10:00:00", 1));
    fs::rename(d.at("nas"), d.at("asleep")).unwrap();
    d.settings.backups[1].wait_seconds = Some(20);
    let (from, to) = (d.at("asleep"), d.at("nas"));
    let waking = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(3));
        fs::rename(from, to).unwrap();
    });
    let r = d.run();
    waking.join().unwrap();
    assert!(r.is_complete());
    assert_eq!(copied(&r), [1, 1]);
}

#[test]
fn folders_start_empty_and_are_kept_in_the_file() {
    let d = Drives::new("settings");
    let path = d.at("app/settings.json");
    let fresh = Settings::load(&path).unwrap();
    assert_eq!((&fresh.library, &fresh.card, fresh.backups.len()), (&None, &None, 0));
    assert!(fresh.library().is_err());
    assert!(fresh.check_folders().is_ok());

    d.settings.save(&path).unwrap();
    assert_eq!(Settings::load(&path).unwrap(), d.settings);
    // A misspelled name is an error rather than a folder that silently isn't used.
    fs::write(&path, br#"{"libary": "x"}"#).unwrap();
    assert!(Settings::load(&path).is_err());
}

#[test]
fn every_run_is_logged_from_its_start() {
    let d = Drives::new("log");
    let settings = d.at("app/settings.json");
    let read = || fs::read_to_string(log_path(&settings)).unwrap();
    let first = Run::start(&settings, "Backup");
    assert!(read().ends_with("  Backup: started\n"));
    first.finish("All good.", &[]).unwrap();
    // Closed halfway: it has no end.
    drop(Run::start(&settings, "Import"));
    Run::start(&settings, "Check").finish("Not safe.", &["Missing: a.jpg".into()]).unwrap();

    let log = read();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 6);
    assert!(lines[1].ends_with("  Backup: ended after 0 s. All good."));
    assert!(lines[2].ends_with("  Import: started") && lines[3].ends_with("  Check: started"));
    assert_eq!(lines[5], "    Missing: a.jpg");

    // A log that can't be written is reported at the end, but stops nothing.
    d.put("file", b"not a folder");
    assert!(Run::start(&d.at("file/settings.json"), "Backup").finish("Done.", &[]).is_err());
}

#[test]
fn a_misspelled_exclusion_copies_nothing() {
    let mut d = Drives::new("misspelled");
    d.put("f/Camera/a.jpg", b"a");
    d.put("h/Private/a.jpg", b"stays on h");
    d.settings.backups[1].exclude = vec!["Privat".into()];
    let r = d.run();
    assert_eq!(copied(&r), [1, 0]);
    assert!(!r.is_complete() && r.steps[1].problem.as_ref().unwrap().contains("Privat"));
    assert!(fs::read_dir(d.at("nas")).unwrap().next().is_none());

    // The window takes the full path of the folder.
    d.settings.backups[1].exclude.clear();
    let second = d.settings.backups[1].clone();
    assert!(d.settings.leave_out(&second, &d.base.join("f/Camera")).is_err());
    assert!(d.settings.leave_out(&second, &d.base.join("h")).is_err());
    d.settings.leave_out(&second, &d.base.join("h/Private")).unwrap();
    assert_eq!(d.settings.backups[1].exclude, [PathBuf::from("Private")]);
    assert!(d.run().is_complete());
    assert!(d.at("nas/Camera/a.jpg").exists() && !d.at("nas/Private").exists());
}

#[test]
fn backups_that_could_harm_originals_are_refused() {
    let mut d = Drives::new("overlap");
    let good = d.settings.backups.clone();
    assert!(d.settings.check_folders().is_ok());
    let at = |p: &str| d.base.join(p);
    let bad = [
        vec![job(at("f"), at("f/Backup"))],
        vec![job(at("f/Camera/2025_12"), at("f"))],
        vec![job(at("h"), at("f/Camera"))],                         // into the library
        vec![job(at("f"), at("h")), job(at("h"), at("F"))],         // and back again
        vec![job(at("x"), at("nas")), job(at("nas"), at("x/deep"))],
        vec![job(at("f"), at("h")), job(at("x"), at("h/sub"))],     // two into one
        vec![good[1].clone(), good[0].clone()],                     // in the wrong order
        vec![job("somewhere".into(), at("h"))],
        vec![job(at("x/../f"), at("h"))],
        vec![Backup { exclude: vec!["../x".into()], ..good[0].clone() }],
        vec![Backup { exclude: vec!["".into()], ..good[0].clone() }],
        vec![Backup { exclude: vec![at("f/Camera")], ..good[0].clone() }],
    ];
    for backups in bad {
        let settings = Settings { backups, ..d.settings.clone() };
        assert!(settings.check_folders().is_err(), "{:?}", settings.backups);
        assert!(backup(&settings, &Progress::default()).is_err());
    }

    // Added in any order, they end up in the one that works.
    d.settings.backups.clear();
    d.settings.add_backup(good[1].clone()).unwrap();
    d.settings.add_backup(good[0].clone()).unwrap();
    assert_eq!(d.settings.backups, good);
    assert!(d.settings.add_backup(good[0].clone()).is_err());
    assert_eq!(d.settings.backups, good);
    // Names that only start the same are different folders.
    d.settings.add_backup(job(d.base.join("h"), d.base.join("nas2"))).unwrap();
}

#[test]
fn the_card_check_follows_the_library_through_the_backups() {
    let mut d = Drives::new("follow");
    let places = |s: &Settings| s.library_copies().into_iter().map(|c| c.library).collect::<Vec<_>>();
    assert_eq!(places(&d.settings), [d.at("h/Camera"), d.at("nas/Camera")]);
    d.settings.backups[1].exclude = vec!["CAMERA".into()];
    assert_eq!(places(&d.settings), [d.at("h/Camera")]);
    // Only the library itself, under another name.
    d.settings.backups = vec![job(d.at("f/Camera"), d.at("h/Copy")), job(d.at("h"), d.at("nas"))];
    assert_eq!(places(&d.settings), [d.at("h/Copy"), d.at("nas/Copy")]);
    // Without any backup of the library, no card is safe.
    d.settings.backups = vec![job(d.at("f/Other"), d.at("h"))];
    assert!(places(&d.settings).is_empty());
    assert!(check(&d.at("card"), &d.settings, &Progress::default()).is_err());
}
