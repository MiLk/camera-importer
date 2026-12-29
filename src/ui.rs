//! The window: import, look through a day, pick and brighten photos, export the picks.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use camera_importer::awake::StayAwake;
use camera_importer::backup::{self, BackupReport};
use camera_importer::card::{self, CardReport};
use camera_importer::import::{self, ImportReport, Waiting};
use camera_importer::jpeg;
use camera_importer::library::{self, Choice, Day, DaySummary, ExportReport, Mark};
use camera_importer::log::{log_path, Run};
use camera_importer::progress::{Progress, STOPPED};
use camera_importer::settings::{Backup, LastBackup, Settings};
use camera_importer::PHOTO_START;
use gpui::{
    div, img, point, prelude::*, px, rgb, size, App, Bounds, Context, Div, ElementId, FocusHandle,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, PathPromptOptions, Pixels,
    Point, RenderImage, Rgba, SharedString, Size, Stateful, Task, Window, WindowBounds,
    WindowOptions,
};
use image::{Frame, RgbImage, RgbaImage};
use rayon::prelude::*;

const SIDEBAR: f32 = 232.;
const HEADER: f32 = 52.;
const STRIP: f32 = 96.;
/// Long side of the version shown to fit the window. Full size is only loaded to zoom.
const FIT_EDGE: u32 = 2560;
/// Long side of an X-T30 photo, to size the preview while the full photo loads.
const FULL_EDGE: f32 = 6240.;
const MAX_LOADING: usize = 3;
const EXPOSURE_STEP: f32 = 0.25;
const EXPOSURE_LIMIT: f32 = 2.;

const BG: u32 = 0x161616;
const PANEL: u32 = 0x1f1f1f;
const RAISED: u32 = 0x2e2e2e;
const LINE: u32 = 0x333333;
const TEXT: u32 = 0xe6e6e6;
const MUTED: u32 = 0x9c9c9c;
const PICK: u32 = 0x5fbf77;
const REJECT: u32 = 0xe0705f;

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Undecided,
    Picked,
    Rejected,
}

impl Filter {
    fn shows(self, mark: Option<Mark>) -> bool {
        match self {
            Filter::All => true,
            Filter::Undecided => mark.is_none(),
            Filter::Picked => mark == Some(Mark::Pick),
            Filter::Rejected => mark == Some(Mark::Reject),
        }
    }
}

/// A decoded photo, and what is drawn: the same with its exposure change.
struct Shown {
    pixels: RgbImage,
    exposure: f32,
    image: Arc<RenderImage>,
}

impl Shown {
    fn new(pixels: RgbImage, exposure: f32) -> Self {
        let image = to_render_image(&pixels, exposure);
        Self { pixels, exposure, image }
    }

    fn set_exposure(&mut self, exposure: f32, cx: &mut App) {
        if self.exposure != exposure {
            self.exposure = exposure;
            let old = std::mem::replace(&mut self.image, to_render_image(&self.pixels, exposure));
            cx.drop_image(old, None);
        }
    }
}

/// The folders that can be chosen in the window.
#[derive(Clone, Copy, PartialEq)]
enum Folder {
    Library,
    Card,
}

impl Folder {
    const ALL: [Folder; 2] = [Folder::Library, Folder::Card];

    fn of(self, settings: &mut Settings) -> &mut Option<PathBuf> {
        match self {
            Folder::Library => &mut settings.library,
            Folder::Card => &mut settings.card,
        }
    }

    fn get(self, settings: &Settings) -> Option<&PathBuf> {
        match self {
            Folder::Library => settings.library.as_ref(),
            Folder::Card => settings.card.as_ref(),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Folder::Library => "Photo library",
            Folder::Card => "Memory card (optional)",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Folder::Library => "Photos are filed here by date. Those in its Import folder are waiting for it.",
            Folder::Card => "Adds buttons to import from the card and to check it.",
        }
    }
}

struct Undo {
    name: String,
    before: Choice,
    /// Exposure steps in a row on one photo are undone together.
    exposure: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Files,
    /// Shown as a percentage.
    Bytes,
}

struct Job {
    unit: Unit,
    progress: Arc<Progress>,
}

struct Notice {
    text: String,
    /// More for the log than fits the window.
    details: Vec<String>,
    error: bool,
    /// Offer to open this folder.
    folder: Option<PathBuf>,
}

impl Notice {
    fn new(text: impl Into<String>, error: bool) -> Self {
        Self { text: text.into(), details: Vec::new(), error, folder: None }
    }
}

struct Drag {
    start: Point<Pixels>,
    last: Point<Pixels>,
    moved: bool,
}

struct ImporterView {
    settings: Settings,
    settings_path: PathBuf,
    /// Why the settings file can't be read. Nothing is saved over such a file.
    settings_problem: Option<String>,
    choosing_folders: bool,
    focus: FocusHandle,
    days: Vec<DaySummary>,
    listing: bool,
    waiting: Waiting,
    day: Option<Day>,
    filter: Filter,
    /// Photos of the day that pass the filter, and the position in that list.
    visible: Vec<String>,
    index: usize,
    history: Vec<Undo>,
    fit: HashMap<String, Result<Shown, String>>,
    loading: HashSet<String>,
    full: Option<(String, Shown)>,
    full_loading: Option<String>,
    thumbs: HashMap<String, Shown>,
    thumbs_task: Option<Task<()>>,
    /// Centre of the view as a fraction of the photo, while zoomed to 100%.
    zoom: Option<(f32, f32)>,
    drag: Option<Drag>,
    job: Option<Job>,
    notice: Option<Notice>,
}

fn to_render_image(rgb: &RgbImage, exposure: f32) -> Arc<RenderImage> {
    let (w, h) = rgb.dimensions();
    // gpui draws BGRA.
    let mut bgra = vec![255; w as usize * h as usize * 4];
    let curve = jpeg::exposure_curve(exposure);
    // Row by row on every core, to keep up with the exposure keys at full size.
    bgra.par_chunks_mut(w as usize * 4).zip(rgb.as_raw().par_chunks(w as usize * 3)).for_each(
        |(to, from)| {
            for (to, from) in to.chunks_exact_mut(4).zip(from.chunks_exact(3)) {
                to[0] = curve[from[2] as usize];
                to[1] = curve[from[1] as usize];
                to[2] = curve[from[0] as usize];
            }
        },
    );
    let buffer = RgbaImage::from_raw(w, h, bgra).expect("buffer matches its dimensions");
    Arc::new(RenderImage::new(vec![Frame::new(buffer)]))
}

fn load_photo(path: &Path, max_edge: Option<u32>, exposure: f32) -> Result<Shown, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    Ok(Shown::new(jpeg::decode(&bytes, max_edge)?, exposure))
}

fn load_thumb(path: &Path, exposure: f32) -> Option<Shown> {
    let mut start = Vec::new();
    File::open(path).ok()?.take(PHOTO_START).read_to_end(&mut start).ok()?;
    Some(Shown::new(jpeg::thumbnail(&start)?, exposure))
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

impl ImporterView {
    fn new(settings_path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let (settings, settings_problem) = match Settings::load(&settings_path) {
            Ok(settings) => (settings, None),
            Err(e) => (Settings::default(), Some(e)),
        };
        let mut view = Self {
            choosing_folders: settings.library.is_none() && settings_problem.is_none(),
            notice: settings_problem.clone().map(|e| Notice::new(e, true)),
            settings,
            settings_path,
            settings_problem,
            focus,
            days: Vec::new(),
            listing: true,
            waiting: Waiting::default(),
            day: None,
            filter: Filter::All,
            visible: Vec::new(),
            index: 0,
            history: Vec::new(),
            fit: HashMap::new(),
            loading: HashSet::new(),
            full: None,
            full_loading: None,
            thumbs: HashMap::new(),
            thumbs_task: None,
            zoom: None,
            drag: None,
            job: None,
        };
        view.refresh_days(cx);
        view
    }

    fn refresh_days(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.settings.library.clone() else {
            self.listing = false;
            return;
        };
        self.listing = true;
        cx.spawn(async move |this, cx| {
            let (root, days, waiting) = cx
                .background_spawn(async move {
                    let (days, waiting) = (library::list_days(&root), import::waiting(&root));
                    (root, days, waiting)
                })
                .await;
            this.update(cx, |this, cx| {
                if this.settings.library.as_ref() != Some(&root) {
                    return; // another library was chosen meanwhile
                }
                this.days = days;
                this.waiting = waiting;
                this.listing = false;
                // An import can add photos to the day that is open.
                if let Some(open) = this.day.as_ref().map(|d| d.date) {
                    let fresh = this.days.iter().find(|d| d.date == open).cloned();
                    if let Some(fresh) = fresh.filter(|f| {
                        this.day.as_ref().is_some_and(|d| d.photos.len() != f.photos)
                    }) {
                        this.open_day(&fresh, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn close_day(&mut self, cx: &mut Context<Self>) {
        let fit = self.fit.drain().filter_map(|(_, s)| s.ok());
        for shown in fit.chain(self.thumbs.drain().map(|(_, s)| s)) {
            cx.drop_image(shown.image, None);
        }
        self.drop_full(cx);
        self.loading.clear();
        self.history.clear();
        self.zoom = None;
        self.filter = Filter::All;
        self.visible.clear();
        self.index = 0;
        self.thumbs_task = None;
        self.day = None;
    }

    fn open_day(&mut self, summary: &DaySummary, cx: &mut Context<Self>) {
        let day = match Day::open(summary) {
            Ok(day) => day,
            Err(e) => return self.fail(e, cx),
        };
        self.close_day(cx);
        self.notice = None;
        self.visible = day.photos.clone();
        // Carry on where the last session stopped.
        self.index = day.photos.iter().position(|p| day.mark(p).is_none()).unwrap_or(0);

        let photos: Vec<(String, PathBuf, f32)> = day
            .photos
            .iter()
            .map(|n| (n.clone(), day.path.join(n), day.choice(n).exposure))
            .collect();
        self.day = Some(day);
        self.thumbs_task = Some(cx.spawn(async move |this, cx| {
            for batch in photos.chunks(24) {
                let batch = batch.to_vec();
                let loaded = cx
                    .background_spawn(async move {
                        batch
                            .into_iter()
                            .filter_map(|(name, path, ev)| Some((name, load_thumb(&path, ev)?)))
                            .collect::<Vec<_>>()
                    })
                    .await;
                let alive = this.update(cx, |this, cx| {
                    for (name, mut thumb) in loaded {
                        thumb.set_exposure(this.exposure_of(&name), cx);
                        this.thumbs.insert(name, thumb);
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
        }));
        self.load_nearby(cx);
        cx.notify();
    }

    fn fail(&mut self, text: String, cx: &mut Context<Self>) {
        self.notice = Some(Notice::new(text, true));
        cx.notify();
    }

    fn current(&self) -> Option<&String> {
        self.visible.get(self.index)
    }

    /// The photo on screen, then the ones most likely to come next.
    fn wanted(&self) -> Vec<String> {
        [0isize, 1, 2, 3, -1]
            .iter()
            .filter_map(|d| self.visible.get(self.index.checked_add_signed(*d)?).cloned())
            .collect()
    }

    fn load_nearby(&mut self, cx: &mut Context<Self>) {
        let Some(day) = &self.day else { return };
        let dir = day.path.clone();
        let wanted = self.wanted();

        let old: Vec<String> = self.fit.keys().filter(|k| !wanted.contains(k)).cloned().collect();
        for name in old {
            if let Some(Ok(shown)) = self.fit.remove(&name) {
                cx.drop_image(shown.image, None);
            }
        }
        for name in wanted {
            if self.loading.len() >= MAX_LOADING {
                break;
            }
            if self.fit.contains_key(&name) || !self.loading.insert(name.clone()) {
                continue;
            }
            let (path, ev) = (dir.join(&name), self.exposure_of(&name));
            let dir = dir.clone();
            cx.spawn(async move |this, cx| {
                let mut shown =
                    cx.background_spawn(async move { load_photo(&path, Some(FIT_EDGE), ev) }).await;
                this.update(cx, |this, cx| {
                    if this.day.as_ref().is_none_or(|d| d.path != dir) {
                        return;
                    }
                    this.loading.remove(&name);
                    // It may have changed while the photo was loading.
                    if let Ok(shown) = &mut shown {
                        shown.set_exposure(this.exposure_of(&name), cx);
                    }
                    this.fit.insert(name, shown);
                    this.load_nearby(cx); // drops it again if it's no longer wanted
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }

        if self.zoom.is_some() {
            self.load_full(cx);
        }
    }

    fn drop_full(&mut self, cx: &mut Context<Self>) {
        self.full_loading = None;
        if let Some((_, shown)) = self.full.take() {
            cx.drop_image(shown.image, None);
        }
    }

    fn load_full(&mut self, cx: &mut Context<Self>) {
        let (Some(day), Some(name)) = (&self.day, self.current().cloned()) else { return };
        if self.full_loading.as_ref() == Some(&name) || self.full.as_ref().is_some_and(|f| f.0 == name) {
            return;
        }
        let (path, ev) = (day.path.join(&name), day.choice(&name).exposure);
        self.drop_full(cx);
        self.full_loading = Some(name.clone());
        cx.spawn(async move |this, cx| {
            // Skip the photos passed over while an arrow key is held down.
            cx.background_executor().timer(Duration::from_millis(60)).await;
            let wanted = this.read_with(cx, |this, _| this.full_loading.as_ref() == Some(&name));
            if !wanted.unwrap_or(false) {
                return;
            }
            let shown = cx.background_spawn(async move { load_photo(&path, None, ev) }).await;
            this.update(cx, |this, cx| {
                if this.full_loading.as_ref() == Some(&name) {
                    this.full_loading = None;
                    this.full = shown.ok().map(|mut shown| {
                        shown.set_exposure(this.exposure_of(&name), cx);
                        (name, shown)
                    });
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn exposure_of(&self, name: &str) -> f32 {
        self.day.as_ref().map_or(0., |d| d.choice(name).exposure)
    }

    /// Redraw one photo with its current exposure, wherever it is shown.
    fn update_exposure(&mut self, name: &str, cx: &mut Context<Self>) {
        let ev = self.exposure_of(name);
        if let Some(Ok(shown)) = self.fit.get_mut(name) {
            shown.set_exposure(ev, cx);
        }
        if let Some(shown) = self.thumbs.get_mut(name) {
            shown.set_exposure(ev, cx);
        }
        if let Some((_, shown)) = self.full.as_mut().filter(|f| f.0 == name) {
            shown.set_exposure(ev, cx);
        }
        cx.notify();
    }

    fn go_to(&mut self, index: usize, cx: &mut Context<Self>) {
        self.index = index.min(self.visible.len().saturating_sub(1));
        self.load_nearby(cx);
        cx.notify();
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        let Some(day) = &self.day else { return };
        let keep = self.current().cloned();
        self.filter = filter;
        self.visible = day.photos.iter().filter(|p| filter.shows(day.mark(p))).cloned().collect();
        let index = keep.and_then(|k| self.visible.iter().position(|p| *p == k)).unwrap_or(0);
        self.go_to(index, cx);
    }

    fn mark(&mut self, mark: Option<Mark>, cx: &mut Context<Self>) {
        let Some(name) = self.current().cloned() else { return };
        let Some(day) = &mut self.day else { return };
        let before = day.choice(&name);
        if before.mark != mark {
            if let Err(e) = day.set_choice(&name, Choice { mark, ..before }) {
                return self.fail(e, cx);
            }
            self.history.push(Undo { name, before, exposure: false });
            self.update_summary();
        }
        self.notice = None;
        if self.filter.shows(mark) {
            self.go_to(self.index + 1, cx);
        } else {
            // It leaves the list, so the next photo takes its place.
            self.visible.remove(self.index);
            self.go_to(self.index, cx);
        }
    }

    fn set_exposure(&mut self, exposure: f32, cx: &mut Context<Self>) {
        let Some(name) = self.current().cloned() else { return };
        let Some(day) = &mut self.day else { return };
        let before = day.choice(&name);
        let exposure = exposure.clamp(-EXPOSURE_LIMIT, EXPOSURE_LIMIT);
        if exposure == before.exposure {
            return;
        }
        if let Err(e) = day.set_choice(&name, Choice { exposure, ..before }) {
            return self.fail(e, cx);
        }
        if !self.history.last().is_some_and(|u| u.exposure && u.name == name) {
            self.history.push(Undo { name: name.clone(), before, exposure: true });
        }
        self.notice = None;
        self.update_exposure(&name, cx);
    }

    fn step_exposure(&mut self, steps: f32, cx: &mut Context<Self>) {
        if let Some(ev) = self.current().map(|name| self.exposure_of(name)) {
            self.set_exposure(ev + steps * EXPOSURE_STEP, cx);
        }
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        let Some(Undo { name, before, .. }) = self.history.pop() else { return };
        let Some(day) = &mut self.day else { return };
        if let Err(e) = day.set_choice(&name, before) {
            return self.fail(e, cx);
        }
        self.update_exposure(&name, cx);
        if !self.filter.shows(before.mark) {
            self.filter = Filter::All;
        }
        self.update_summary();
        self.set_filter(self.filter, cx);
        if let Some(i) = self.visible.iter().position(|p| *p == name) {
            self.go_to(i, cx);
        }
    }

    fn update_summary(&mut self) {
        let Some(day) = &self.day else { return };
        if let Some(s) = self.days.iter_mut().find(|d| d.date == day.date) {
            (s.picks, s.rejects) = (day.count(Mark::Pick), day.count(Mark::Reject));
        }
    }

    /// Run `work` off the UI thread, showing its progress, then hand over its result.
    /// Its start and end go in the log under `name`.
    fn start_job<T: Send + 'static>(
        &mut self,
        name: String,
        unit: Unit,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Progress) -> Result<T, String> + Send + 'static,
        finish: impl FnOnce(&mut Self, T) -> Notice + 'static,
    ) {
        if self.job.is_some() {
            return;
        }
        let progress = Arc::new(Progress::default());
        self.job = Some(Job { unit, progress: progress.clone() });
        self.notice = None;
        let run = Run::start(&self.settings_path, name);
        // Its own thread: a backup can take hours, and keeps the computer awake.
        let (send, receive) = futures_channel::oneshot::channel();
        std::thread::spawn(move || {
            let _awake = StayAwake::new();
            let _ = send.send(work(&progress));
        });
        cx.spawn(async move |this, cx| {
            let result = receive.await.unwrap_or_else(|_| {
                Err("Something went wrong in the app, so this didn't finish.".into())
            });
            this.update(cx, |this, cx| {
                this.job = None;
                let mut notice = match result {
                    Ok(value) => finish(this, value),
                    Err(e) if e == STOPPED => Notice::new("Stopped. Files already copied stay.", false),
                    Err(e) => Notice::new(e, true),
                };
                if let Err(e) = run.finish(&notice.text, &notice.details) {
                    notice.text += &format!(" {e}");
                }
                this.notice = Some(notice);
                this.refresh_days(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(200)).await;
            let running = this.update(cx, |this, cx| {
                cx.notify();
                this.job.is_some()
            });
            if !running.unwrap_or(false) {
                break;
            }
        })
        .detach();
        cx.notify();
    }

    /// Ask for a folder, then do something with it.
    fn choose_folder(
        &mut self,
        prompt: &'static str,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, PathBuf, &mut Context<Self>) + 'static,
    ) {
        let answer = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| match answer {
                Ok(Ok(Some(mut folders))) => {
                    if let Some(folder) = folders.pop() {
                        then(this, folder, cx);
                    }
                }
                Ok(Err(e)) => this.fail(format!("Can't open the folder window: {e}"), cx),
                _ => {} // cancelled
            })
            .ok();
        })
        .detach();
    }

    /// Change the settings, in the file as well. If that fails, nothing changes.
    fn change_settings(
        &mut self,
        change: impl FnOnce(&mut Settings) -> Result<(), String>,
    ) -> Result<(), String> {
        if let Some(e) = &self.settings_problem {
            return Err(e.clone());
        }
        let mut settings = self.settings.clone();
        change(&mut settings)?;
        settings.check_folders()?;
        settings.save(&self.settings_path)?;
        self.settings = settings;
        Ok(())
    }

    fn set_folder(&mut self, which: Folder, folder: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.job.is_some() || which.get(&self.settings) == folder.as_ref() {
            return;
        }
        let changed = self.change_settings(|settings| {
            *which.of(settings) = folder;
            Ok(())
        });
        if let Err(e) = changed {
            return self.fail(e, cx);
        }
        self.notice = None;
        if which == Folder::Library {
            self.close_day(cx);
            self.days.clear();
            self.waiting = Waiting::default();
            self.refresh_days(cx);
        }
        cx.notify();
    }

    fn change_backups(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Settings) -> Result<(), String>,
    ) {
        if self.job.is_some() {
            return;
        }
        let changed = self.change_settings(|settings| {
            // The last backup wasn't of these folders.
            settings.last_backup = None;
            change(settings)
        });
        match changed {
            Ok(()) => self.notice = None,
            Err(e) => self.notice = Some(Notice::new(e, true)),
        }
        cx.notify();
    }

    /// Ask what to back up, then where to.
    fn add_backup(&mut self, cx: &mut Context<Self>) {
        self.choose_folder("Back up this folder", cx, |this, from, cx| {
            this.choose_folder("Back up to this folder", cx, |this, to, cx| {
                this.change_backups(cx, |s| s.add_backup(Backup { from, to, ..Default::default() }))
            })
        })
    }

    fn leave_out(&mut self, backup: Backup, cx: &mut Context<Self>) {
        self.choose_folder("Leave out", cx, move |this, folder, cx| {
            this.change_backups(cx, |settings| settings.leave_out(&backup, &folder))
        })
    }

    fn start_import(&mut self, source: Option<PathBuf>, cx: &mut Context<Self>) {
        let root = match self.settings.library() {
            Ok(root) => root.to_path_buf(),
            Err(e) => return self.fail(e, cx),
        };
        let source = source.unwrap_or_else(|| import::import_folder(&root));
        let folder = source.clone();
        self.start_job(
            import_name(&source),
            Unit::Bytes,
            cx,
            move |progress| import::import(&source, &root, progress),
            move |_, report| Notice {
                text: describe_import(&report),
                details: import_details(&report),
                error: false,
                folder: (!report.left.is_empty()).then_some(folder),
            },
        );
    }

    fn start_card_check(&mut self, card: PathBuf, cx: &mut Context<Self>) {
        let settings = self.settings.clone();
        self.start_job(
            check_name(&card),
            Unit::Bytes,
            cx,
            move |progress| card::check(&card, &settings, progress),
            |_, report| Notice {
                details: card_details(&report),
                ..Notice::new(describe_card(&report), !report.safe_to_format())
            },
        );
    }

    fn start_backup(&mut self, cx: &mut Context<Self>) {
        let settings = self.settings.clone();
        let left_out = settings.left_out_year();
        self.start_job(
            BACKUP_NAME.into(),
            Unit::Bytes,
            cx,
            move |progress| backup::backup(&settings, progress),
            move |this, report| {
                let mut notice =
                    Notice::new(describe_backup(&report, left_out), !report.is_complete());
                notice.details = backup_details(&report);
                if report.is_complete() {
                    let when = chrono::Local::now().format("%-d %b %Y, %H:%M").to_string();
                    let last = LastBackup { when, without_year: left_out };
                    if let Err(e) = this.change_settings(|s| {
                        s.last_backup = Some(last);
                        Ok(())
                    }) {
                        notice.text += &format!(" {e}");
                    }
                }
                notice
            },
        );
    }

    fn toggle_unsorted(&mut self, cx: &mut Context<Self>) {
        if let Err(e) = self.change_settings(|s| {
            s.include_unsorted ^= true;
            Ok(())
        }) {
            return self.fail(e, cx);
        }
        cx.notify();
    }

    fn start_export(&mut self, cx: &mut Context<Self>) {
        let Some(day) = &self.day else { return };
        let picks = day.picks();
        if picks.is_empty() {
            return;
        }
        let (path, folder) = (day.path.clone(), day.export_dir());
        self.start_job(
            format!("Export of {}", day.date),
            Unit::Files,
            cx,
            move |progress| library::export(&path, &picks, progress),
            move |_, report: ExportReport| {
                let written = report.written + report.updated;
                let mut text = format!("Exported {}.", plural(written, "photo"));
                if report.updated > 0 {
                    text += &format!(" {} replaced an earlier export with another exposure.", report.updated);
                }
                if let Some(first) = report.protected.first() {
                    text += &format!(
                        " {} with a new exposure not exported, because the file there wasn't made \
                         by this app: {first}. Move it away to export again.",
                        plural(report.protected.len(), "photo")
                    );
                }
                if report.skipped > 0 {
                    text += &format!(" {} already there.", report.skipped);
                }
                if report.others > 0 {
                    text += &format!(
                        " The folder also has {} outside this selection.",
                        plural(report.others, "photo")
                    );
                }
                if let Some(first) = report.errors.first() {
                    text += &format!(" {} failed. First one: {first}", report.errors.len());
                }
                Notice { text, error: !report.errors.is_empty(), folder: Some(folder), details: report.errors }
            },
        );
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.choosing_folders {
            return; // the photo isn't on screen
        }
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if (modifiers.control || modifiers.platform) && key == "z" {
            return self.undo(cx);
        }
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        match key {
            "right" | "down" => self.go_to(self.index + 1, cx),
            "left" | "up" => self.go_to(self.index.saturating_sub(1), cx),
            "home" => self.go_to(0, cx),
            "end" => self.go_to(usize::MAX, cx),
            "e" | "+" | "=" => self.step_exposure(1., cx),
            "d" | "-" => self.step_exposure(-1., cx),
            // Holding a key down must not mark a whole series.
            _ if event.is_held => {}
            "p" => self.mark(Some(Mark::Pick), cx),
            "x" => self.mark(Some(Mark::Reject), cx),
            "u" => self.mark(None, cx),
            "r" => self.set_exposure(0., cx),
            "z" | "space" => self.toggle_zoom((0.5, 0.5), window, cx),
            "escape" if self.zoom.is_some() => self.toggle_zoom((0.5, 0.5), window, cx),
            "1" => self.set_filter(Filter::All, cx),
            "2" => self.set_filter(Filter::Undecided, cx),
            "3" => self.set_filter(Filter::Picked, cx),
            "4" => self.set_filter(Filter::Rejected, cx),
            _ => {}
        }
    }

    fn toggle_zoom(&mut self, at: (f32, f32), _: &mut Window, cx: &mut Context<Self>) {
        self.zoom = match self.zoom {
            Some(_) => None,
            None => Some(at),
        };
        if self.zoom.is_some() {
            self.load_full(cx);
        } else {
            self.drop_full(cx);
        }
        cx.notify();
    }

    fn stage(window: &Window) -> Bounds<Pixels> {
        let v = window.viewport_size();
        Bounds {
            origin: point(px(SIDEBAR), px(HEADER)),
            size: size(
                (v.width - px(SIDEBAR)).max(px(1.)),
                (v.height - px(HEADER + STRIP)).max(px(1.)),
            ),
        }
    }

    /// The image to draw for the current photo, and where, relative to the stage.
    fn placement(&self, stage: Size<Pixels>, scale: f32) -> Option<(Arc<RenderImage>, Bounds<Pixels>)> {
        let name = self.current()?;
        let fit = self.fit.get(name).and_then(|s| s.as_ref().ok()).map(|s| &s.image);
        let full = self.full.as_ref().filter(|f| f.0 == *name).map(|f| &f.1.image);
        let image = self.zoom.and(full).or(fit)?;
        let (sw, sh) = (f32::from(stage.width), f32::from(stage.height));
        let s = image.size(0);
        let (iw, ih) = (s.width.0 as f32, s.height.0 as f32);

        let (w, h, left, top) = if let Some((cx, cy)) = self.zoom {
            // Until the full photo is loaded, show the small one at the same place and size.
            let enlarge = if full.is_some() { 1. } else { FULL_EDGE / FIT_EDGE as f32 };
            let (w, h) = (iw * enlarge / scale, ih * enlarge / scale);
            let offset = |view: f32, len: f32, c: f32| {
                if len <= view { (view - len) / 2. } else { (view / 2. - c * len).clamp(view - len, 0.) }
            };
            (w, h, offset(sw, w, cx), offset(sh, h, cy))
        } else {
            let f = ((sw - 24.) / iw).min((sh - 24.) / ih).min(1. / scale).max(0.);
            let (w, h) = (iw * f, ih * f);
            (w, h, (sw - w) / 2., (sh - h) / 2.)
        };
        let bounds = Bounds { origin: point(px(left), px(top)), size: size(px(w), px(h)) };
        Some((image.clone(), bounds))
    }

    fn on_stage_down(&mut self, e: &MouseDownEvent, _: &mut Window, _: &mut Context<Self>) {
        self.drag = Some(Drag { start: e.position, last: e.position, moved: false });
    }

    fn on_stage_move(&mut self, e: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if e.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let Some(b) = self.placement(Self::stage(window).size, window.scale_factor()).map(|p| p.1) else { return };
        let (Some(drag), Some((zx, zy))) = (&mut self.drag, &mut self.zoom) else { return };
        let far = |d: Pixels| f32::from(d).abs() > 4.;
        drag.moved |= far(e.position.x - drag.start.x) || far(e.position.y - drag.start.y);
        if drag.moved {
            let view = Self::stage(window).size;
            let pan = |c: &mut f32, moved: Pixels, len: Pixels, view: Pixels| {
                // Keep the centre where the photo still fills the view, so panning
                // back from an edge responds at once.
                let half = (f32::from(view) / f32::from(len) / 2.).min(0.5);
                *c = (*c - f32::from(moved) / f32::from(len)).clamp(half, 1. - half);
            };
            pan(zx, e.position.x - drag.last.x, b.size.width, view.width);
            pan(zy, e.position.y - drag.last.y, b.size.height, view.height);
            drag.last = e.position;
            cx.notify();
        }
    }

    fn on_stage_up(&mut self, e: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else { return };
        if drag.moved {
            return;
        }
        let stage = Self::stage(window);
        let Some((_, b)) = self.placement(stage.size, window.scale_factor()) else { return };
        let p = e.position - stage.origin - b.origin;
        let at = (
            (f32::from(p.x) / f32::from(b.size.width)).clamp(0., 1.),
            (f32::from(p.y) / f32::from(b.size.height)).clamp(0., 1.),
        );
        self.toggle_zoom(at, window, cx);
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Waiting { photos, videos, others } = self.waiting;
        let idle = self.job.is_none();
        let import = div()
            .flex()
            .flex_col()
            .flex_none()
            .items_start()
            .gap_2()
            .p_3()
            .border_b_1()
            .border_color(rgb(LINE))
            .children(self.settings.card.clone().map(|card| {
                button("import-card", "Import from the card", idle)
                    .on_click(cx.listener(move |this, _, _, cx| this.start_import(Some(card.clone()), cx)))
            }))
            .children(self.settings.card.clone().map(|card| {
                button("check-this-card", "Check the card", idle)
                    .on_click(cx.listener(move |this, _, _, cx| this.start_card_check(card.clone(), cx)))
            }))
            .child(button("import-from", "Import from folder...", idle).on_click(cx.listener(
                |this, _, _, cx| {
                    if this.job.is_none() {
                        this.choose_folder("Import", cx, |this, folder, cx| this.start_import(Some(folder), cx))
                    }
                },
            )))
            .child(button("check-card", if self.settings.card.is_some() { "Check another card..." } else { "Check a card..." }, idle).on_click(cx.listener(
                |this, _, _, cx| {
                    if this.job.is_none() {
                        this.choose_folder("Check", cx, |this, folder, cx| this.start_card_check(folder, cx))
                    }
                },
            )))
            .when(photos + videos + others > 0, |d| {
                let mut parts = Vec::new();
                for (n, what) in [(photos, "photo"), (videos, "video"), (others, "other file")] {
                    if n > 0 {
                        parts.push(plural(n, what));
                    }
                }
                d.child(muted(format!("In the Import folder: {}", parts.join(", "))).pt_1())
            })
            .when(photos + videos > 0, |d| {
                d.child(button("import", "Import these", idle).on_click(cx.listener(
                    |this, _, _, cx| this.start_import(None, cx),
                )))
            });

        let included = self.settings.include_unsorted;
        let last = match &self.settings.last_backup {
            None => "Not run from this app yet".to_string(),
            Some(LastBackup { when, without_year: None }) => format!("Last: {when}"),
            Some(LastBackup { when, without_year: Some(y) }) => format!("Last: {when}, without {y}"),
        };
        let backup = div()
            .flex()
            .flex_col()
            .flex_none()
            .items_start()
            .gap_2()
            .p_3()
            .border_t_1()
            .border_color(rgb(LINE))
            .child("Backup")
            .child(muted(last))
            .children(self.settings.unsorted_year.map(|year| {
                div()
                    .id("include-year")
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .text_sm()
                    .child(
                        div()
                            .size(px(16.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_sm()
                            .border_1()
                            .border_color(rgb(MUTED))
                            .when(included, |d| d.bg(rgb(PICK)).border_color(rgb(PICK)))
                            .text_xs()
                            .text_color(rgb(BG))
                            .children(included.then_some("\u{2713}")),
                    )
                    .child(format!("Include {year}"))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_unsorted(cx)))
            }))
            .child(
                button("backup", "Back up now", idle)
                    .on_click(cx.listener(|this, _, _, cx| this.start_backup(cx))),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(button("folders", "Folders...", idle).on_click(cx.listener(|this, _, _, cx| {
                        this.choosing_folders = this.job.is_none();
                        cx.notify();
                    })))
                    .children(Some(log_path(&self.settings_path)).filter(|log| log.exists()).map(|log| {
                        button("log", "Log", true).on_click(move |_, _, cx| cx.open_with_system(&log))
                    })),
            );

        let mut list = div().id("days").flex_1().min_h_0().overflow_y_scroll().pb_3();
        if self.days.is_empty() {
            let text = if self.listing {
                "Reading folders...".to_string()
            } else {
                match &self.settings.library {
                    Some(library) => format!("No photos found in {}", library.display()),
                    None => "No photo library chosen yet".to_string(),
                }
            };
            list = list.child(div().p_3().child(muted(text)));
        }
        let mut month = String::new();
        for (i, day) in self.days.iter().enumerate() {
            let this_month = day.date.format("%B %Y").to_string();
            if this_month != month {
                list = list.child(
                    div().px_3().pt_4().pb_1().text_xs().text_color(rgb(MUTED)).child(this_month.clone()),
                );
                month = this_month;
            }
            let open = self.day.as_ref().is_some_and(|d| d.date == day.date);
            let (status, color) = if day.picks > 0 {
                (format!("{} of {}", day.picks, day.photos), PICK)
            } else {
                (day.photos.to_string(), MUTED)
            };
            list = list.child(
                div()
                    .id(("day", i))
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .px_3()
                    .py_1()
                    .cursor_pointer()
                    .when(open, |d| d.bg(rgb(RAISED)))
                    .hover(|d| d.bg(rgb(RAISED)))
                    .child(day.date.format("%a %-d").to_string())
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .when(day.exports > 0, |d| d.child(muted("exported")))
                            .child(div().text_color(rgb(color)).child(status)),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&this.focus, cx);
                        this.choosing_folders = false;
                        if let Some(day) = this.days.get(i).cloned() {
                            this.open_day(&day, cx);
                        }
                    })),
            );
        }

        div()
            .w(px(SIDEBAR))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(PANEL))
            .border_r_1()
            .border_color(rgb(LINE))
            .child(import)
            .child(list)
            .child(backup)
    }

    fn render_folders(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let idle = self.job.is_none();
        let rows = Folder::ALL.into_iter().enumerate().map(|(i, which)| {
            let folder = which.get(&self.settings);
            let path = folder.map_or("Not chosen".to_string(), |f| f.display().to_string());
            div()
                .flex()
                .items_center()
                .gap_3()
                .py_3()
                .border_b_1()
                .border_color(rgb(LINE))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(which.name())
                        .child(div().text_sm().text_color(rgb(if folder.is_some() { PICK } else { MUTED })).child(path))
                        .child(muted(which.hint())),
                )
                .children((which == Folder::Card && folder.is_some()).then(|| {
                    button("no-card", "Clear", idle)
                        .on_click(cx.listener(move |this, _, _, cx| this.set_folder(which, None, cx)))
                }))
                .child(button(("choose", i), "Choose...", idle).on_click(cx.listener(move |this, _, _, cx| {
                    if this.job.is_none() {
                        this.choose_folder("Choose", cx, move |this, folder, cx| {
                            this.set_folder(which, Some(folder), cx)
                        })
                    }
                })))
        });
        let backups = self.settings.backups.iter().enumerate().map(|(i, backup)| {
            let excluded = backup.exclude.iter().enumerate().map(|(j, folder)| {
                let (this_backup, this_folder) = (backup.clone(), folder.clone());
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(muted(format!("Leaves out {}", folder.display())))
                    .child(button(ElementId::Name(format!("include-{i}-{j}").into()), "Include again", idle).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.change_backups(cx, |settings| {
                                for b in settings.backups.iter_mut().filter(|b| **b == this_backup) {
                                    b.exclude.retain(|f| *f != this_folder);
                                }
                                Ok(())
                            })
                        }),
                    ))
            });
            let (to_change, to_remove) = (backup.clone(), backup.clone());
            div()
                .flex()
                .items_center()
                .gap_3()
                .py_3()
                .border_b_1()
                .border_color(rgb(LINE))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(format!("{}. {}  \u{2192}  {}", i + 1, backup.from.display(), backup.to.display()))
                        .children(excluded),
                )
                .child(button(("leave-out", i), "Leave out a folder...", idle).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if this.job.is_none() {
                            this.leave_out(to_change.clone(), cx)
                        }
                    },
                )))
                .child(button(("remove", i), "Remove", idle).on_click(cx.listener(move |this, _, _, cx| {
                    this.change_backups(cx, |settings| {
                        settings.backups.retain(|b| *b != to_remove);
                        Ok(())
                    })
                })))
        });
        div().id("folders-screen").size_full().overflow_y_scroll().flex().justify_center().p_6().child(
            div()
                .w_full()
                .max_w(px(820.))
                .flex()
                .flex_col()
                .items_start()
                .gap_3()
                .child(div().text_lg().child("Folders"))
                .child(div().w_full().flex().flex_col().children(rows))
                .child(div().text_lg().pt_4().child("Backups"))
                .child(muted("Run in this order. They copy what is new or changed, and never delete anything."))
                .child(div().w_full().flex().flex_col().children(backups))
                .child(button("add-backup", "Add a backup...", idle).on_click(cx.listener(|this, _, _, cx| {
                    if this.job.is_none() {
                        this.add_backup(cx)
                    }
                })))
                .child(muted(format!("Saved in {}", self.settings_path.display())))
                .child(button("folders-done", "Done", true).on_click(cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus, cx);
                    this.choosing_folders = false;
                    cx.notify();
                }))),
        )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let header = div()
            .h(px(HEADER))
            .flex_none()
            .flex()
            .items_center()
            .gap_4()
            .px_4()
            .border_b_1()
            .border_color(rgb(LINE));
        let Some(day) = &self.day else { return header };

        let (picks, rejects) = (day.count(Mark::Pick), day.count(Mark::Reject));
        let filters = [
            (Filter::All, "All", day.photos.len()),
            (Filter::Undecided, "Undecided", day.photos.len() - picks - rejects),
            (Filter::Picked, "Picked", picks),
            (Filter::Rejected, "Rejected", rejects),
        ];
        header
            .child(div().flex_none().child(day.date.format("%-d %B %Y").to_string()))
            .child(div().flex().flex_none().gap_1().children(filters.into_iter().enumerate().map(
                |(i, (filter, label, n))| {
                    div()
                        .id(("filter", i))
                        .flex()
                        .items_baseline()
                        .gap_1p5()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .when(self.filter == filter, |d| d.bg(rgb(RAISED)))
                        .hover(|d| d.bg(rgb(RAISED)))
                        .child(label)
                        .child(muted(n.to_string()))
                        .on_click(cx.listener(move |this, _, _, cx| this.set_filter(filter, cx)))
                },
            )))
            .child(
                // Gives way first when the window is narrow.
                div().flex_1().min_w_0().h(px(20.)).overflow_hidden().flex().flex_wrap().justify_end().child(
                    muted("P pick   X reject   U clear   Z zoom   E/D exposure").flex_none(),
                ),
            )
            .child(
                button(
                    "export",
                    if picks > 0 { format!("Export {}", plural(picks, "photo")) } else { "Export".into() },
                    picks > 0 && self.job.is_none(),
                )
                .on_click(cx.listener(|this, _, _, cx| this.start_export(cx))),
            )
    }

    fn render_stage(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bounds = Self::stage(window);
        let stage = div()
            .id("stage")
            .relative()
            .h(bounds.size.height)
            .w_full()
            .flex_none()
            .overflow_hidden();
        let centered = |text: String| {
            div().size_full().flex().items_center().justify_center().child(muted(text))
        };
        let Some(day) = &self.day else {
            return stage.child(centered("Choose a day on the left.".into()));
        };
        let Some(name) = self.current() else {
            return stage.child(centered("No photos here.".into()));
        };

        let photo = match self.placement(bounds.size, window.scale_factor()) {
            Some((image, b)) => img(image)
                .absolute()
                .left(b.origin.x)
                .top(b.origin.y)
                .w(b.size.width)
                .h(b.size.height)
                .object_fit(ObjectFit::Fill)
                .into_any_element(),
            None => match self.fit.get(name) {
                Some(Err(e)) => centered(format!("Can't open {name}: {e}")).into_any_element(),
                _ => centered("Loading...".into()).into_any_element(),
            },
        };
        let label = |text: SharedString, color: u32| {
            div().px_2().py_0p5().rounded_md().bg(gpui::black().opacity(0.65)).text_color(rgb(color)).child(text)
        };
        let mark = match day.mark(name) {
            Some(Mark::Pick) => Some(("Picked", PICK)),
            Some(Mark::Reject) => Some(("Rejected", REJECT)),
            None => None,
        };
        let ev = day.choice(name).exposure;
        // Its own mouse handling, so that a click here doesn't zoom.
        let exposure = div()
            .id("exposure")
            .occlude()
            .absolute()
            .top_3()
            .right_3()
            .flex()
            .items_center()
            .gap_1()
            .p_1()
            .rounded_md()
            .bg(rgb(PANEL))
            .child(muted("Exposure").px_2())
            .child(
                button("darker", "\u{2212}", ev > -EXPOSURE_LIMIT)
                    .on_click(cx.listener(|this, _, _, cx| this.step_exposure(-1., cx))),
            )
            .child(div().w(px(48.)).text_center().text_sm().child(if ev == 0. {
                "0".to_string()
            } else {
                format!("{ev:+.2}").replace('-', "\u{2212}")
            }))
            .child(
                button("brighter", "+", ev < EXPOSURE_LIMIT)
                    .on_click(cx.listener(|this, _, _, cx| this.step_exposure(1., cx))),
            )
            .child(
                button("reset", "Reset", ev != 0.)
                    .on_click(cx.listener(|this, _, _, cx| this.set_exposure(0., cx))),
            );
        stage
            .child(photo)
            .child(exposure)
            .child(
                div()
                    .absolute()
                    .left_3()
                    .bottom_3()
                    .flex()
                    .gap_2()
                    .text_sm()
                    .child(label(format!("{}  {} / {}", name, self.index + 1, self.visible.len()).into(), TEXT))
                    .children(mark.map(|(text, color)| label(text.into(), color)))
                    .when(self.zoom.is_some(), |d| {
                        d.child(label(if self.full.is_some() { "100%" } else { "Loading 100%..." }.into(), TEXT))
                    }),
            )
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_stage_down))
            .on_mouse_move(cx.listener(Self::on_stage_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_stage_up))
    }

    /// Thumbnails around the current photo, which stays in the middle.
    fn render_strip(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        const CELL: f32 = 104.;
        let width = f32::from(Self::stage(window).size.width);
        let each_side = (width / CELL / 2.).ceil() as usize + 1;
        let from = self.index.saturating_sub(each_side);
        let to = (self.index + each_side + 1).min(self.visible.len());
        let middle = (width - CELL) / 2.;

        div()
            .relative()
            .h(px(STRIP))
            .w_full()
            .flex_none()
            .overflow_hidden()
            .bg(rgb(PANEL))
            .border_t_1()
            .border_color(rgb(LINE))
            .children((from..to).map(|i| {
                let name = &self.visible[i];
                let mark = self.day.as_ref().and_then(|d| d.mark(name));
                let current = i == self.index;
                div()
                    .id(("thumb", i))
                    .absolute()
                    .left(px(middle + (i as f32 - self.index as f32) * CELL))
                    .top(px(6.))
                    .w(px(CELL - 6.))
                    .h(px(STRIP - 14.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .rounded_md()
                    .cursor_pointer()
                    .when(current, |d| d.bg(rgb(0x4a4a4a)))
                    .when(!current, |d| d.hover(|d| d.bg(rgb(RAISED))))
                    .child(
                        div()
                            .h(px(62.))
                            .w(px(CELL - 12.))
                            .when(mark == Some(Mark::Reject), |d| d.opacity(0.35))
                            .flex()
                            .items_center()
                            .justify_center()
                            .children(self.thumbs.get(name).map(|t| {
                                let s = t.image.size(0);
                                let (w, h) = (s.width.0 as f32, s.height.0 as f32);
                                let f = ((CELL - 12.) / w).min(62. / h);
                                img(t.image.clone()).flex_none().w(px(w * f)).h(px(h * f))
                            })),
                    )
                    // Never colour alone: a full bar for picked, a short one for rejected.
                    .child(div().h(px(4.)).rounded_full().map(|d| match mark {
                        Some(Mark::Pick) => d.w(px(CELL - 20.)).bg(rgb(PICK)),
                        Some(Mark::Reject) => d.w(px(16.)).bg(rgb(REJECT)),
                        None => d.w_0(),
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| this.go_to(i, cx)))
            }))
    }

    /// Progress and results, over the bottom right of the photo.
    fn render_status(&self, cx: &mut Context<Self>) -> Option<Div> {
        let panel = || {
            div()
                .absolute()
                .right_3()
                .bottom(px(STRIP + 12.))
                .max_w(px(460.))
                .px_3()
                .py_2()
                .rounded_md()
                .text_sm()
                .bg(rgb(RAISED))
                .border_1()
                .border_color(rgb(0x4a4a4a))
        };
        if let Some(job) = &self.job {
            let (done, total) = (job.progress.done(), job.progress.total());
            let step = job.progress.step();
            let text = match job.unit {
                _ if job.progress.is_stopped() => "Stopping...".to_string(),
                _ if total == 0 => step,
                Unit::Files => format!("{step} {done} of {total}"),
                Unit::Bytes => format!("{step} ({}%)", done.min(total) * 100 / total),
            };
            let stop = (job.unit == Unit::Bytes && !job.progress.is_stopped()).then(|| {
                let progress = job.progress.clone();
                button("stop", "Stop", true).on_click(move |_, _, _| progress.stop())
            });
            return Some(panel().flex().items_center().gap_3().child(text).children(stop));
        }
        if let Some(notice) = &self.notice {
            let folder = notice.folder.clone();
            return Some(
                panel()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when(notice.error, |d| d.border_color(rgb(REJECT)))
                    .child(notice.text.clone())
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .children(folder.map(|folder| {
                                button("open-folder", "Open folder", true)
                                    .on_click(move |_, _, cx| cx.open_with_system(&folder))
                            }))
                            .child(button("dismiss", "Close", true).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.notice = None;
                                    cx.notify();
                                },
                            ))),
                    ),
            );
        }
        None
    }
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

pub fn describe_import(report: &ImportReport) -> String {
    let mut text = if report.stopped { "Stopped. " } else { "" }.to_string();
    text += &match (report.moved, report.copied) {
        (0, 0) => "Nothing new to import.".to_string(),
        (n, 0) => format!("Imported {}.", plural(n, "file")),
        (_, n) => format!("Copied and checked {}. The originals are untouched.", plural(n, "file")),
    };
    if report.already > 0 {
        text += &format!(" {} already imported before.", report.already);
    }
    if let Some((path, why)) = report.left.first() {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        text += &format!(
            " {} not imported. First one: {name} ({why}).",
            plural(report.left.len(), "file")
        );
    }
    text
}

pub fn describe_backup(report: &BackupReport, left_out: Option<i32>) -> String {
    let mut text = if report.is_complete() { "Backup complete." } else { "Backup NOT complete." }.to_string();
    for step in &report.steps {
        let to = step.to.display();
        text += &match &step.problem {
            None => format!(" {} to {to}.", plural(step.copied, "file")),
            Some(why) => format!(" Nothing to {to} ({why})."),
        };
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

fn muted(text: impl Into<SharedString>) -> Div {
    div().text_color(rgb(MUTED)).text_sm().child(text.into())
}

fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, enabled: bool) -> Stateful<Div> {
    let hover: Rgba = rgb(0x4a4a4a);
    div()
        .id(id)
        .flex_none()
        .px_3()
        .py_1()
        .rounded_md()
        .text_sm()
        .bg(rgb(0x3a3a3a))
        .when(enabled, |d| d.cursor_pointer().hover(move |d| d.bg(hover)))
        .when(!enabled, |d| d.opacity(0.45))
        .child(label.into())
}

impl Render for ImporterView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .relative()
            .size_full()
            .flex()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .child(self.render_sidebar(cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .map(|d| {
                        if self.choosing_folders {
                            return d.child(self.render_folders(cx));
                        }
                        d.child(self.render_header(cx))
                            .child(self.render_stage(window, cx))
                            .child(self.render_strip(window, cx))
                    }),
            )
            .children(self.render_status(cx))
    }
}

pub fn run(settings_path: PathBuf) {
    gpui_platform::application().run(move |cx: &mut App| {
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        let bounds = Bounds::centered(None, size(px(1400.), px(900.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(900.), px(560.))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("Camera importer".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let opened = cx.open_window(options, |window, cx| {
            cx.new(|cx| ImporterView::new(settings_path, window, cx))
        });
        cx.spawn(async move |cx| {
            if let Err(e) = opened.await {
                eprintln!("Can't open the window: {e}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });
}
