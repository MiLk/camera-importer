use std::path::Path;
use std::process::ExitCode;

use camera_importer::awake::StayAwake;
use camera_importer::progress::Progress;
use camera_importer::settings::Settings;
use camera_importer::{backup, card, import};

mod ui;

const USAGE: &str = "\
camera-importer                  open the window
camera-importer import [FOLDER]  import from FOLDER, or from the library's Import folder
camera-importer backup           copy what is new to the hard disk and the NAS
camera-importer check FOLDER     check that a card can be formatted

  --settings FILE  another settings file

The folders are chosen in the window, with the Folders... button.";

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
    let report = import::import(source, root, &Progress::default())?;
    println!("{}", ui::describe_import(&report));
    for (path, why) in &report.left {
        println!("Not imported: {} ({why})", path.display());
    }
    Ok(report.left.is_empty())
}

fn run_backup(settings_path: &Path) -> Result<bool, String> {
    let _awake = StayAwake::new();
    let settings = Settings::load(settings_path)?;
    println!("Backing up...");
    let report = backup::backup(&settings, &Progress::default())?;
    println!("{}", ui::describe_backup(&report, settings.left_out_year()));
    let nas_errors = report.nas.iter().flat_map(|n| &n.errors);
    for e in report.local.errors.iter().chain(nas_errors) {
        println!("Not copied: {e}");
    }
    Ok(report.is_complete())
}

fn run_check(folder: &Path, settings_path: &Path) -> Result<bool, String> {
    let _awake = StayAwake::new();
    println!("Comparing every file. This can take a while...");
    let report = card::check(folder, &Settings::load(settings_path)?, &Progress::default())?;
    println!("{}", ui::describe_card(&report));
    Ok(report.safe_to_format())
}
