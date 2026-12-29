use std::path::Path;
use std::process::ExitCode;

use camera_importer::awake::StayAwake;
use camera_importer::log::Run;
use camera_importer::progress::Progress;
use camera_importer::settings::Settings;
use camera_importer::{backup, card, describe, import};

mod ui;

const USAGE: &str = "\
camera-importer                  open the window
camera-importer import [FOLDER]  import from FOLDER, or from the library's Import folder
camera-importer backup           run the backups, one after the other
camera-importer check FOLDER     check that a card can be formatted

  --settings FILE  another settings file

The folders and backups are set up in the window, with the Folders... button.";

fn main() -> ExitCode {
    let mut settings_path = Settings::default_path();
    let mut words = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--settings" => match args.next() {
                Some(file) => settings_path = file.into(),
                None => return usage(),
            },
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            _ if arg.starts_with("--") => return usage(),
            _ => words.push(arg),
        }
    }
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let result = match words[..] {
        [] => {
            ui::run(settings_path);
            return ExitCode::SUCCESS;
        }
        ["import"] => run_import(None, &settings_path),
        ["import", folder] => run_import(Some(Path::new(folder)), &settings_path),
        ["backup"] => run_backup(&settings_path),
        ["check", folder] => run_check(Path::new(folder), &settings_path),
        _ => return usage(),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::FAILURE
}

fn run_import(folder: Option<&Path>, settings_path: &Path) -> Result<bool, String> {
    let _awake = StayAwake::new();
    let settings = Settings::load(settings_path)?;
    let root = settings.library()?;
    let source = &folder.map_or_else(|| import::import_folder(root), Path::to_path_buf);
    println!("Importing from {}...", source.display());
    let run = Run::start(settings_path, describe::import_name(source));
    let result = import::import(source, root, &Progress::default());
    finish(run, result, |report| {
        (describe::describe_import(report), describe::import_details(report), report.left.is_empty())
    })
}

fn run_backup(settings_path: &Path) -> Result<bool, String> {
    let _awake = StayAwake::new();
    let settings = Settings::load(settings_path)?;
    println!("Backing up...");
    let run = Run::start(settings_path, describe::BACKUP_NAME);
    let result = backup::backup(&settings, &Progress::default());
    finish(run, result, |report| {
        let text = describe::describe_backup(report, settings.left_out_year());
        (text, describe::backup_details(report), report.is_complete())
    })
}

fn run_check(folder: &Path, settings_path: &Path) -> Result<bool, String> {
    let _awake = StayAwake::new();
    println!("Comparing every file. This can take a while...");
    let settings = Settings::load(settings_path)?;
    let run = Run::start(settings_path, describe::check_name(folder));
    let result = card::check(folder, &settings, &Progress::default());
    finish(run, result, |report| {
        (describe::describe_card(report), describe::card_details(report), report.safe_to_format())
    })
}

/// Print and log how a job went. `describe` gives a summary, the details, and whether
/// all is well.
fn finish<T>(
    run: Run,
    result: Result<T, String>,
    describe: impl FnOnce(&T) -> (String, Vec<String>, bool),
) -> Result<bool, String> {
    let (text, details, good) = match &result {
        Ok(report) => describe(report),
        Err(e) => (e.clone(), Vec::new(), false),
    };
    if let Err(e) = run.finish(&text, &details) {
        eprintln!("{e}");
    }
    result?;
    println!("{text}");
    for line in details {
        println!("{line}");
    }
    Ok(good)
}
