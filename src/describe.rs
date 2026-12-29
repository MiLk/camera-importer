//! What the window, the terminal and the log say about each job.

use std::path::Path;

use crate::backup::BackupReport;
use crate::card::CardReport;
use crate::import::ImportReport;
use crate::is_shot;

pub fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

pub const BACKUP_NAME: &str = "Backup";

pub fn import_name(source: &Path) -> String {
    format!("Import from {}", source.display())
}

pub fn check_name(card: &Path) -> String {
    format!("Check of {}", card.display())
}

pub fn import_details(report: &ImportReport) -> Vec<String> {
    report.left.iter().map(|(path, why)| format!("Not imported: {} ({why})", path.display())).collect()
}

pub fn backup_details(report: &BackupReport) -> Vec<String> {
    let mut lines = Vec::new();
    for step in &report.steps {
        let to = step.to.display();
        lines.extend(step.errors.iter().map(|e| format!("Not copied to {to}: {e}")));
        lines.extend(step.set_aside.iter().map(|p| format!("Different version set aside: {}", p.display())));
    }
    lines
}

pub fn card_details(report: &CardReport) -> Vec<String> {
    let mut lines = Vec::new();
    for place in &report.places {
        lines.extend(place.missing.iter().map(|f| format!("Missing or different in {}: {f}", place.name)));
    }
    lines.extend(report.undated.iter().map(|f| format!("No readable date: {f}")));
    lines
}

/// Whether an import left photos or videos behind, rather than only other files.
pub fn import_failed(report: &ImportReport) -> bool {
    report.left.iter().any(|(path, _)| is_shot(path))
}

pub fn describe_import(report: &ImportReport) -> String {
    let (failed, others): (Vec<_>, Vec<_>) = report.left.iter().partition(|(path, _)| is_shot(path));
    let name = |path: &Path| path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut text = if report.stopped { "Stopped. " } else { "" }.to_string();
    text += &match (report.moved, report.copied) {
        (0, 0) if failed.is_empty() => "Nothing new to import.".to_string(),
        (0, 0) => "Nothing was imported.".to_string(),
        (n, 0) => format!("Imported {}.", plural(n, "file")),
        (_, n) => format!("Copied and checked {}. The originals are untouched.", plural(n, "file")),
    };
    if report.already > 0 {
        text += &format!(" {} already imported before.", report.already);
    }
    if let Some((path, why)) = failed.first() {
        let what = if failed.len() == 1 { "photo or video" } else { "photos or videos" };
        text += &format!(" {} {what} NOT imported. First one: {} ({why}).", failed.len(), name(path));
    }
    if let Some((path, _)) = others.first() {
        text += &format!(" {} of another kind left there, such as {}.", plural(others.len(), "file"), name(path));
    }
    text
}

pub fn describe_backup(report: &BackupReport, left_out: Option<i32>) -> String {
    let mut text = match report {
        r if r.stopped => "Backup stopped.",
        r if r.is_complete() => "Backup complete.",
        _ => "Backup NOT complete.",
    }
    .to_string();
    if report.without_library {
        text += " The photo library isn't in any of the backups.";
    }
    for step in &report.steps {
        let to = step.to.display();
        text += &match (&step.problem, step.copied) {
            (None, n) => format!(" {} to {to}.", plural(n, "file")),
            (Some(why), 0) => format!(" Nothing to {to} ({why})."),
            (Some(why), n) => format!(" Only {} to {to} ({why}).", plural(n, "file")),
        };
        if step.redated > 0 {
            text += &format!(" {} there already had the wrong date, now corrected.", plural(step.redated, "file"));
        }
    }
    let aside: usize = report.steps.iter().map(|s| s.set_aside.len()).sum();
    if aside > 0 {
        text += &format!(
            " {} in the backup didn't match and moved to its _replaced folder.",
            plural(aside, "file")
        );
    }
    let errors: Vec<&String> = report.steps.iter().flat_map(|s| &s.errors).collect();
    if let Some(first) = errors.first() {
        text += &format!(" {} not copied. First one: {first}", plural(errors.len(), "file"));
    }
    if let Some(year) = left_out {
        text += &format!(" Photos from {year} were left out.");
    }
    text
}

pub fn describe_card(report: &CardReport) -> String {
    let mut text = if report.safe_to_format() {
        let places: Vec<&str> = report.places.iter().map(|p| p.name.as_str()).collect();
        format!(
            "Safe to format. All {} are identical in {}.",
            plural(report.shots, "photo or video").replace("photo or videos", "photos and videos"),
            places.join(", ")
        )
    } else if report.shots == 0 {
        "No photos or videos found in this folder.".to_string()
    } else {
        format!("Don't format it yet. Checked {} files.", report.shots)
    };
    for place in &report.places {
        if !place.reachable {
            text += &format!(" Couldn't reach {}.", place.name);
        } else if let Some(first) = place.missing.first() {
            text += &format!(" {} missing or different in {}, such as {first}.", place.missing.len(), place.name);
        }
    }
    if let Some(first) = report.undated.first() {
        text += &format!(" {} without a readable date, such as {first}.", plural(report.undated.len(), "file"));
    }
    if report.others > 0 {
        text += &format!(" {} of another kind not checked.", plural(report.others, "file"));
    }
    text
}
