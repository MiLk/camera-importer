use std::fs;
use std::path::{Path, PathBuf};

use camera_importer::import::{import, waiting, Waiting};
use camera_importer::jpeg;
use camera_importer::progress::Progress;
use camera_importer::library::{export, list_days, Choice, Day, Mark};
use camera_importer::taken_at;
use image::{ImageEncoder, RgbImage};

/// A camera-like JPEG: left half red, right half blue as stored, tagged with `orientation`.
fn photo(orientation: u16, date: &str, seed: u8) -> Vec<u8> {
    let mut tiff = Vec::new();
    tiff.extend(b"II*\0");
    tiff.extend(8u32.to_le_bytes());
    let entry = |tag: u16, kind: u16, count: u32, value: u32| {
        let mut e = Vec::new();
        e.extend(tag.to_le_bytes());
        e.extend(kind.to_le_bytes());
        e.extend(count.to_le_bytes());
        e.extend(value.to_le_bytes());
        e
    };
    tiff.extend(2u16.to_le_bytes());
    tiff.extend(entry(0x0112, 3, 1, orientation as u32));
    tiff.extend(entry(0x0132, 2, 20, 38));
    tiff.extend(0u32.to_le_bytes());
    tiff.extend(date.as_bytes());
    tiff.push(0);

    let img = RgbImage::from_fn(3000, 2000, |x, _| {
        image::Rgb(if x < 1500 { [200, seed, 0] } else { [0, seed, 200] })
    });
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85);
    enc.set_exif_metadata(tiff).unwrap();
    enc.write_image(&img, 3000, 2000, image::ExtendedColorType::Rgb8).unwrap();
    out
}

fn choice(mark: Option<Mark>, exposure: f32) -> Choice {
    Choice { mark, exposure }
}

/// The start of an X-T30 video: only the boxes that lead to its local date.
fn video(date: &str) -> Vec<u8> {
    let atom = |kind: &[u8], body: &[u8]| {
        let mut b = (body.len() as u32 + 8).to_be_bytes().to_vec();
        b.extend(kind);
        b.extend(body);
        b
    };
    let mut table = vec![0; 16];
    table.extend(1u16.to_le_bytes());
    table.extend(0x0132u16.to_le_bytes());
    table.extend(2u16.to_le_bytes());
    table.extend(20u32.to_le_bytes());
    table.extend(18u32.to_le_bytes());
    table.extend([0; 4]);
    table.extend(date.as_bytes());
    table.push(0);
    let udta = atom(b"udta", &[atom(b"FFMV", b"x"), atom(b"MVTG", &table)].concat());
    let moov = atom(b"moov", &[atom(b"mvhd", &[0; 100]), udta].concat());
    [atom(b"ftyp", b"qt  "), moov, atom(b"mdat", &[7; 5000])].concat()
}

/// A Fujifilm RAF: a header that says where the preview is, the preview, then the
/// sensor data.
fn raf(preview: &[u8]) -> Vec<u8> {
    let mut out = b"FUJIFILMCCD-RAW".to_vec();
    out.resize(84, 0);
    out.extend(128u32.to_be_bytes());
    out.extend((preview.len() as u32).to_be_bytes());
    out.resize(128, 0);
    out.extend(preview);
    out.extend([7; 5000]);
    out
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("camera-importer-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("Import")).unwrap();
    dir
}

fn put(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

#[test]
fn shrink_turns_the_photo_upright_and_keeps_its_date() {
    let small = jpeg::shrink(&photo(6, "2026:12:25 10:00:00", 0), 2048, 90, 0.).unwrap();
    let img = image::load_from_memory(&small).unwrap().into_rgb8();
    assert_eq!(img.dimensions(), (1365, 2048));
    // Orientation 6: the stored left side ends up at the top.
    assert!(img.get_pixel(600, 100)[0] > 150);
    assert!(img.get_pixel(600, 1900)[2] > 150);

    let exif = rexif::parse_buffer(&small).unwrap();
    let text = |tag| exif.entries.iter().find(|e| e.tag == tag).unwrap().value.to_string();
    assert_eq!(text(rexif::ExifTag::DateTime).trim_matches('\0'), "2026:12:25 10:00:00");
    assert_eq!(text(rexif::ExifTag::Orientation), "1");
}

#[test]
fn small_photos_are_not_enlarged_and_junk_is_an_error() {
    let same = jpeg::decode(&photo(1, "2026:12:25 10:00:00", 0), Some(9000)).unwrap();
    assert_eq!(same.dimensions(), (3000, 2000));
    assert!(jpeg::shrink(b"not a jpeg", 2048, 90, 0.).is_err());
    let whole = photo(1, "2026:12:25 10:00:00", 0);
    for cut in [3, 20, 60, 100] {
        assert!(jpeg::shrink(&whole[..cut], 2048, 90, 0.).is_err());
        assert!(jpeg::thumbnail(&whole[..cut]).is_none());
    }
}

#[test]
fn import_files_by_date_and_never_replaces_a_different_photo() {
    let root = scratch("import");
    let source = root.join("Import");
    let day = root.join("2026_12/20261225");
    let a = photo(1, "2026:12:25 10:00:00", 1);
    put(&source.join("100_FUJI/DSCF0001.JPG"), &a);
    put(&source.join("101_FUJI/DSCF0002.JPG"), &photo(1, "2026:12:25 11:00:00", 2));
    put(&source.join("DSCF0003.JPG"), &photo(1, "2026:12:25 11:30:00", 3));
    put(&source.join("DSCF0004.MOV"), b"video");
    put(&source.join("DSCF0006.MOV"), &video("2026:12:25 08:30:00"));
    put(&source.join("notes.txt"), b"hello");
    put(&source.join("DSCF0005.JPG"), b"broken");
    put(&day.join("DSCF0001.JPG"), &a); // imported before
    put(&day.join("DSCF0003.JPG"), b"someone else");

    assert_eq!(waiting(&root), Waiting { photos: 4, videos: 2, others: 1 });
    let report = import(&source, &root, &Progress::default()).unwrap();
    assert_eq!(report.moved, 3);
    let mut left: Vec<_> =
        report.left.iter().map(|(p, _)| p.file_name().unwrap().to_str().unwrap()).collect();
    left.sort();
    assert_eq!(left, ["DSCF0003.JPG", "DSCF0004.MOV", "DSCF0005.JPG", "notes.txt"]);
    assert!(day.join("DSCF0006.MOV").exists());
    assert_eq!(fs::read(day.join("DSCF0003.JPG")).unwrap(), b"someone else");
    assert!(source.join("DSCF0003.JPG").exists());
    assert!(day.join("DSCF0002.JPG").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_raf_is_dated_by_its_preview_and_a_damaged_one_is_an_error() {
    let root = scratch("raf");
    let taken = |name: &str, bytes: &[u8]| {
        put(&root.join(name), bytes);
        taken_at(&root.join(name)).map(|at| at.to_string())
    };
    let good = raf(&photo(1, "2024:05:15 10:30:00", 1));
    assert_eq!(taken("DSCF0001.RAF", &good).unwrap(), "2024-05-15 10:30:00");
    assert_eq!(taken("dscf0002.raf", &good).unwrap(), "2024-05-15 10:30:00");
    assert!(taken("DSCF0003.RAF", b"not a fuji raw").is_err());
    assert!(taken("DSCF0004.RAF", &[0; 5000]).is_err());
    // A header that points past the end of the file.
    let mut bad = good.clone();
    bad[84..92].fill(0xff);
    assert!(taken("DSCF0005.RAF", &bad).is_err());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn upper_and_lower_case_names_are_the_same_shot() {
    let root = scratch("case");
    let source = root.join("Import");
    // Midnight falls between the two: only a pair ends up in one folder.
    put(&source.join("DSCF0001.JPG"), &photo(1, "2026:12:25 23:59:59", 1));
    put(&source.join("dscf0001.raf"), &raf(&photo(1, "2026:12:26 00:00:00", 1)));
    put(&source.join("dscf0002.jpg"), &photo(1, "2026:12:25 10:00:00", 2));
    put(&source.join("dscf0003.mov"), &video("2026:12:25 11:00:00"));

    assert_eq!(waiting(&root), Waiting { photos: 3, videos: 1, others: 0 });
    let report = import(&source, &root, &Progress::default()).unwrap();
    assert_eq!((report.moved, report.left.len()), (4, 0));
    let day = root.join("2026_12/20261225");
    for name in ["DSCF0001.JPG", "dscf0001.raf", "dscf0002.jpg", "dscf0003.mov"] {
        assert!(day.join(name).exists(), "{name}");
    }
    assert!(!root.join("2026_12/20261226").exists());
    assert_eq!(list_days(&root)[0].photos, 2);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn picks_are_remembered_and_exported_without_touching_anything_else() {
    let root = scratch("export");
    let day = root.join("2026_12/20261225");
    let original = photo(6, "2026:12:25 10:00:00", 1);
    for n in 1..=4 {
        put(&day.join(format!("DSCF000{n}.JPG")), &original);
    }
    put(&root.join("2026_05/20260524/DSCF0001.RAF"), b"raw only");
    put(&root.join("Other/20260101/DSCF0001.JPG"), &original);
    put(&day.join("exports/DSCF0002.jpg"), b"edited by hand");
    put(&day.join("exports/DSCF0009_01.jpg"), b"from capture one");

    let days = list_days(&root);
    assert_eq!(days.len(), 1);
    assert_eq!((days[0].photos, days[0].exports), (4, 2));

    let mut open = Day::open(&days[0]).unwrap();
    open.set_choice("DSCF0001.JPG", choice(Some(Mark::Pick), 0.)).unwrap();
    open.set_choice("DSCF0002.JPG", choice(Some(Mark::Pick), 0.)).unwrap();
    open.set_choice("DSCF0003.JPG", choice(Some(Mark::Reject), 0.)).unwrap();
    open.set_choice("DSCF0004.JPG", choice(Some(Mark::Pick), 0.)).unwrap();
    open.set_choice("DSCF0004.JPG", choice(None, 0.)).unwrap();
    let again = Day::open(&list_days(&root)[0]).unwrap();
    assert_eq!(again.picks(), [("DSCF0001.JPG".to_string(), 0.), ("DSCF0002.JPG".to_string(), 0.)]);
    assert_eq!(again.count(Mark::Reject), 1);

    let report = export(&again.path, &again.picks(), &Progress::default()).unwrap();
    assert_eq!((report.written, report.skipped, report.others), (1, 1, 1));
    assert!(report.errors.is_empty());
    assert_eq!(fs::read(day.join("exports/DSCF0002.jpg")).unwrap(), b"edited by hand");
    assert_eq!(fs::read(day.join("DSCF0001.JPG")).unwrap(), original);
    assert!(!fs::read_dir(day.join("exports")).unwrap().flatten().any(|e| e.path().extension().unwrap() == "tmp"));

    // A damaged selection file is reported, not replaced.
    fs::write(day.join("selection.json"), b"{oops").unwrap();
    assert!(Day::open(&days[0]).is_err());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn counter_rollover_keeps_shooting_order() {
    let root = scratch("rollover");
    for n in ["DSCF9998", "DSCF9999", "DSCF0001", "DSCF0002"] {
        put(&root.join(format!("2026_12/20261225/{n}.JPG")), b"x");
    }
    let day = Day::open(&list_days(&root)[0]).unwrap();
    assert_eq!(day.photos, ["DSCF9998.JPG", "DSCF9999.JPG", "DSCF0001.JPG", "DSCF0002.JPG"]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn exposure_curve_is_well_behaved() {
    assert!(jpeg::exposure_curve(0.).iter().enumerate().all(|(i, v)| i == *v as usize));
    for step in -8..=8 {
        let ev = step as f32 / 4.;
        let c = jpeg::exposure_curve(ev);
        assert!(c.windows(2).all(|w| w[0] <= w[1]), "{ev} never swaps tones");
        assert_eq!(c[0], 0);
        assert!(ev < 0. || c[255] == 255);
        let brighter = |i: usize| c[i] as i32 - i as i32;
        assert!((1..255).all(|i| brighter(i) as f32 * ev >= 0.));
    }
    // Middle grey, one stop up: 0.18 to 0.36 in linear light.
    let grey = jpeg::exposure_curve(1.)[118];
    assert!((158..=162).contains(&grey), "{grey}");
}

#[test]
fn a_new_exposure_replaces_only_our_own_export() {
    let root = scratch("exposure");
    let day = root.join("2026_12/20261225");
    let original = photo(1, "2026:12:25 10:00:00", 90);
    for n in 1..=3 {
        put(&day.join(format!("DSCF000{n}.JPG")), &original);
    }
    // One export from the first version of the app, which kept no record.
    let plain = jpeg::shrink(&original, 2048, 90, 0.).unwrap();
    put(&day.join("exports/DSCF0002.jpg"), &plain);
    put(&day.join("exports/DSCF0003.jpg"), b"edited by hand");
    // A selection file from that version, too.
    fs::write(day.join("selection.json"), br#"{"DSCF0001.JPG":"pick","DSCF0002.JPG":"pick","DSCF0003.JPG":"pick"}"#).unwrap();

    let run = |d: &Day| export(&d.path, &d.picks(), &Progress::default()).unwrap();
    let mut open = Day::open(&list_days(&root)[0]).unwrap();
    let r = run(&open);
    assert_eq!((r.written, r.updated, r.skipped, r.protected.len()), (1, 0, 2, 0));

    for n in 1..=3 {
        open.set_choice(&format!("DSCF000{n}.JPG"), choice(Some(Mark::Pick), 0.75)).unwrap();
    }
    open = Day::open(&list_days(&root)[0]).unwrap();
    assert_eq!(open.choice("DSCF0001.JPG").exposure, 0.75);
    let r = run(&open);
    assert_eq!((r.written, r.updated, r.skipped), (0, 2, 0));
    assert_eq!(r.protected, ["DSCF0003.JPG"]);
    assert_eq!(fs::read(day.join("exports/DSCF0003.jpg")).unwrap(), b"edited by hand");
    let bright = image::open(day.join("exports/DSCF0001.jpg")).unwrap().into_rgb8();
    let before = image::load_from_memory(&plain).unwrap().into_rgb8();
    assert!(bright.get_pixel(100, 100)[1] > before.get_pixel(100, 100)[1] + 15);
    assert_eq!(run(&open).skipped, 2);

    // Back to no change: the exports follow.
    open.set_choice("DSCF0001.JPG", choice(Some(Mark::Pick), 0.)).unwrap();
    assert_eq!(run(&open).updated, 1);
    assert_eq!(fs::read(day.join("exports/DSCF0001.jpg")).unwrap(), plain);
    assert_eq!(fs::read(day.join("DSCF0001.JPG")).unwrap(), original);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_export_records_each_photo_as_it_goes() {
    let root = scratch("record");
    let day = root.join("2026_12/20261225");
    let original = photo(1, "2026:12:25 10:00:00", 90);
    let picks: Vec<(String, f32)> = (0..150).map(|n| (format!("DSCF{n:04}.JPG"), 1.)).collect();
    for (name, _) in &picks {
        put(&day.join(name), &original);
    }
    // Closing the app halfway leaves what is on the drive at that moment.
    let progress = Progress::default();
    std::thread::scope(|s| {
        let exporting = s.spawn(|| export(&day, &picks, &progress).unwrap());
        while !day.join("exported.json").exists() && !exporting.is_finished() {
            std::thread::yield_now();
        }
        assert!(progress.done() < 150, "the record only came at the end");
        assert_eq!(exporting.join().unwrap().written, 150);
    });
    let again = export(&day, &picks, &Progress::default()).unwrap();
    assert_eq!((again.skipped, again.protected.len()), (150, 0));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn photos_added_to_a_day_keep_what_was_decided() {
    let root = scratch("reload");
    let day = root.join("2026_12/20261225");
    put(&day.join("DSCF0002.JPG"), b"x");
    let mut open = Day::open(&list_days(&root)[0]).unwrap();
    open.set_choice("DSCF0002.JPG", choice(Some(Mark::Pick), 0.5)).unwrap();
    put(&day.join("DSCF0001.JPG"), b"x");
    open.reload_photos();
    assert_eq!(open.photos, ["DSCF0001.JPG", "DSCF0002.JPG"]);
    assert_eq!(open.choice("DSCF0002.JPG"), choice(Some(Mark::Pick), 0.5));
    fs::remove_dir_all(root).unwrap();
}
