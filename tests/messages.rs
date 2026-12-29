//! What the app says about a job. A problem must never be hidden or look like success.

use camera_importer::backup::{BackupReport, StepReport};
use camera_importer::card::{CardReport, Place};
use camera_importer::describe::{describe_backup, describe_card, describe_import, import_failed};
use camera_importer::import::ImportReport;

fn left(names: &[&str]) -> ImportReport {
    let left = names.iter().map(|n| (n.into(), "why".to_string())).collect();
    ImportReport { left, ..Default::default() }
}

#[test]
fn a_photo_that_failed_comes_before_other_files() {
    let r = left(&["card/AUTPRINT.MRK", "card/DSCF0001.JPG", "card/DSCF0002.RAF"]);
    let text = describe_import(&r);
    assert!(text.starts_with("Nothing was imported. 2 photos or videos NOT imported. First one: DSCF0001.JPG"), "{text}");
    assert!(text.contains("1 file of another kind left there, such as AUTPRINT.MRK."), "{text}");
    assert!(import_failed(&r));

    let r = left(&["card/AUTPRINT.MRK"]);
    assert!(describe_import(&r).starts_with("Nothing new to import. 1 file of another kind"));
    assert!(!import_failed(&r));
}

#[test]
fn a_backup_says_how_far_it_got() {
    let step = |copied, problem: Option<&str>| StepReport {
        to: "nas".into(),
        copied,
        problem: problem.map(String::from),
        ..Default::default()
    };
    let say = |r: &BackupReport| describe_backup(r, None);
    let mut r = BackupReport { steps: vec![step(2, None)], ..Default::default() };
    assert_eq!(say(&r), "Backup complete. 2 files to nas.");
    r.steps[0].redated = 1;
    assert_eq!(say(&r), "Backup complete. 2 files to nas. 1 file there already had the wrong date, now corrected.");
    r.without_library = true;
    assert!(say(&r).starts_with("Backup complete. The photo library isn't in any of the backups."));

    let r = BackupReport { steps: vec![step(0, Some("gone")), step(3, Some("gone"))], ..Default::default() };
    assert_eq!(say(&r), "Backup NOT complete. Nothing to nas (gone). Only 3 files to nas (gone).");
    let r = BackupReport { steps: vec![step(1, None)], stopped: true, ..Default::default() };
    assert_eq!(say(&r), "Backup stopped. 1 file to nas.");
}

#[test]
fn a_card_is_only_called_safe_when_it_is() {
    let place = |reachable, missing: &[&str]| Place {
        name: "nas".into(),
        reachable,
        missing: missing.iter().map(|m| m.to_string()).collect(),
    };
    let card = |shots, places, undated: &[&str]| {
        describe_card(&CardReport { shots, places, undated: undated.iter().map(|u| u.to_string()).collect(), others: 0 })
    };
    assert_eq!(card(2, vec![place(true, &[])], &[]), "Safe to format. All 2 photos and videos are identical in nas.");
    for text in [
        card(2, vec![place(true, &["a.JPG"])], &[]),
        card(2, vec![place(false, &[])], &[]),
        card(2, vec![place(true, &[])], &["a.JPG"]),
        card(0, vec![place(true, &[])], &[]),
    ] {
        assert!(!text.contains("Safe"), "{text}");
    }
}
