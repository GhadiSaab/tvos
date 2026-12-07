//! Files: the drives plugged into the box, their folders, and what plays
//! from them (with the system player). A system app (decision 0022).
//!
//! Drives come from devd. Only drives devd reports as volumes are browsable,
//! and only below their mount point (`fs`). Where the viewer stopped in a
//! video is kept (`progress`) and shown on Home as Continue watching; Home
//! opens those `file://` URIs here, and they play from where they stopped.

mod fs;
mod progress;

slint::include_modules!();

use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tvos_app::{Action, App, Event, PlayRequest, Tone};
use tvos_ipc::{Connection, DevEvent, DevRequest, Volume, VolumeState};

/// List geometry, matching ui/screen.slint: rows are 88px tall with 8px
/// between them, in a viewport below the folder header.
const PITCH: f32 = 96.0;
const VIEWPORT: f32 = 1080.0 - 54.0 - 34.0 - 150.0;
/// Rows given to the UI beyond what fits, so scrolling never shows a gap.
const SPARE_ROWS: usize = 3;

struct Files {
    app: App,
    ui: slint::Weak<FilesWindow>,
    volumes: Vec<Volume>,
    /// devd's first list has arrived.
    volumes_known: bool,
    /// Focus: drive in the left pane, whether it is in the listing, and
    /// the entry focused there.
    drive: usize,
    in_list: bool,
    row: usize,
    /// Volume whose folder is loaded, path below its root, and entries.
    volume_id: Option<String>,
    path: Vec<String>,
    entries: Vec<fs::Entry>,
    error: Option<String>,
    /// Folder load in flight: generation and start time.
    loading: Option<(u64, Instant)>,
    generation: u64,
    /// Entry to focus once the folder has loaded.
    restore: Option<String>,
    scroll: f32,
    supported_formats: String,
    progress: progress::Progress,
    /// A `file://` URI to play once devd has said which drives there are.
    pending: Option<String>,
    /// What is playing: to keep its position when it stops.
    playing: Option<progress::Entry>,
    m_drives: Rc<VecModel<NavEntry>>,
    m_rows: Rc<VecModel<SettingRow>>,
}

thread_local! {
    static FILES: RefCell<Option<Files>> = const { RefCell::new(None) };
}

fn with(f: impl FnOnce(&mut Files)) {
    FILES.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut() {
            f(s);
            s.sync();
        }
    });
}

/// Run `f` on the app's state from any thread (on the UI thread, later).
fn later(f: impl FnOnce(&mut Files) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with(f));
}

fn update_model<T: Clone + PartialEq + 'static>(model: &VecModel<T>, items: Vec<T>) {
    for (i, item) in items.iter().enumerate() {
        if i < model.row_count() {
            if model.row_data(i).as_ref() != Some(item) {
                model.set_row_data(i, item.clone());
            }
        } else {
            model.push(item.clone());
        }
    }
    while model.row_count() > items.len() {
        model.remove(model.row_count() - 1);
    }
}

fn main() {
    let app = match tvos_app::start() {
        Ok(a) => a,
        Err(e) => {
            log::error!("{e}");
            std::process::exit(2);
        }
    };
    let ui = FilesWindow::new().expect("window");
    ui.set_reduce_motion(app.preferences().reduce_motion);
    let m_drives = Rc::new(VecModel::default());
    let m_rows = Rc::new(VecModel::default());
    ui.set_drives(ModelRc::from(m_drives.clone()));
    ui.set_rows(ModelRc::from(m_rows.clone()));
    let files = Files {
        app: app.clone(),
        ui: ui.as_weak(),
        volumes: Vec::new(),
        volumes_known: false,
        drive: 0,
        in_list: false,
        row: 0,
        volume_id: None,
        path: Vec::new(),
        entries: Vec::new(),
        error: None,
        loading: None,
        generation: 0,
        restore: None,
        scroll: 0.0,
        supported_formats: tvos_policy::StoragePolicy::load()
            .map(|p| {
                p.filesystem
                    .iter()
                    .map(|f| f.name.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default(),
        progress: progress::Progress::open(app.data_dir()),
        pending: None,
        playing: None,
        m_drives,
        m_rows,
    };
    FILES.with(|s| *s.borrow_mut() = Some(files));
    with(|f| {
        // Home shows what is kept, from the start.
        let channel = f.progress.channel();
        f.app.publish(channel);
    });
    app.on_event(|e| with(|f| f.event(e)));
    if tvos_app::headless() {
        // Drives for screenshots: `volume:LABEL=/dir` (mounted there) or
        // `volume:LABEL=!fstype` (a format TV OS doesn't read).
        app.on_script_step(|step| {
            let Some(spec) = step.strip_prefix("volume:") else {
                return false;
            };
            let (label, src) = spec.split_once('=').unwrap_or((spec, ""));
            let state = match src.strip_prefix('!') {
                Some(_) => VolumeState::Unsupported,
                None => VolumeState::Mounted {
                    path: src.into(),
                    read_only: true,
                    free_bytes: 9_300_000_000,
                },
            };
            with(|f| {
                let mut volumes = f.volumes.clone();
                volumes.push(Volume {
                    id: format!("sd{}1", (b'a' + volumes.len() as u8) as char),
                    label: Some(label.replace('_', " ")),
                    fstype: src.strip_prefix('!').unwrap_or("vfat").into(),
                    format: src.strip_prefix('!').unwrap_or("FAT32").into(),
                    size_bytes: 16_000_000_000,
                    state,
                    optical: false,
                });
                f.volumes_changed(volumes);
            });
            true
        });
    } else {
        follow_devd();
    }
    ui.show().expect("show");
    if let Err(e) = app.run() {
        log::error!("{e}");
    }
}

/// devd's volumes, as they change, for as long as the app runs.
fn follow_devd() {
    std::thread::Builder::new()
        .name("devd".into())
        .spawn(|| loop {
            if let Ok(mut c) = Connection::connect_wait("devd", None) {
                if c.send(&DevRequest::Subscribe).is_ok() {
                    while let Ok(Some(ev)) = c.recv::<DevEvent>() {
                        if let DevEvent::Volumes { volumes } = ev {
                            later(move |f| f.volumes_changed(volumes));
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        })
        .expect("spawn");
}

impl Files {
    fn event(&mut self, e: Event) {
        match e {
            Event::Open(None) => {}
            Event::Open(Some(uri)) => {
                self.pending = Some(uri);
                self.open_pending();
            }
            Event::Action { action, .. } => self.action(action),
            Event::Preferences(p) => {
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_reduce_motion(p.reduce_motion);
                }
            }
            Event::PlaybackEnded(r) => {
                if let Some(mut entry) = self.playing.take().filter(|p| p.uri == r.url) {
                    entry.position_ms = r.position_ms;
                    entry.duration_ms = r.duration_ms;
                    if self.progress.stopped(entry, r.finished) {
                        let channel = self.progress.channel();
                        self.app.publish(channel);
                    }
                }
                // A failure was already shown by the system player.
            }
            Event::Visible(_)
            | Event::PlaybackProgress(_)
            | Event::TextEntered { .. }
            | Event::System(_)
            | Event::Audio(_)
            | Event::Stop
            | Event::ResolveChannel { .. }
            | Event::RefreshLineup { .. } => {}
        }
    }

    fn action(&mut self, action: Action) {
        if !self.in_list {
            match action {
                Action::Up | Action::Down => {
                    let d = if action == Action::Up { -1 } else { 1 };
                    if let Some(i) = tvos_app::step(self.drive, self.volumes.len(), d) {
                        self.drive = i;
                        self.row = 0;
                    }
                }
                Action::Right | Action::Ok
                    if !self.volumes.is_empty()
                        && (!self.entries.is_empty() || !self.path.is_empty()) =>
                {
                    self.in_list = true;
                }
                Action::Back => self.app.close(),
                _ => {}
            }
        } else {
            match action {
                Action::Up | Action::Down => {
                    let d = if action == Action::Up { -1 } else { 1 };
                    if let Some(i) = tvos_app::step(self.row, self.entries.len(), d) {
                        self.row = i;
                    }
                }
                Action::Ok if !self.entries.is_empty() => self.open(self.row),
                Action::Back if !self.path.is_empty() => {
                    // Back to the parent, focus on the folder we came out of.
                    self.restore = self.path.pop();
                    self.row = 0;
                    self.load();
                }
                Action::Left | Action::Back => self.in_list = false,
                _ => {}
            }
        }
        self.reconcile();
        self.clamp();
    }

    /// Keep focus valid after the lists change.
    fn clamp(&mut self) {
        self.drive = self.drive.min(self.volumes.len().saturating_sub(1));
        self.row = self.row.min(self.entries.len().saturating_sub(1));
        // An empty sub-folder keeps focus in the listing so Back reaches the
        // parent; an empty drive root (or no drive) hands it to the drives.
        if self.in_list
            && (self.volumes.is_empty() || (self.entries.is_empty() && self.path.is_empty()))
        {
            self.in_list = false;
        }
    }

    fn volume(&self) -> Option<&Volume> {
        self.volumes.get(self.drive)
    }

    fn open(&mut self, i: usize) {
        let Some(e) = self.entries.get(i).cloned() else {
            return;
        };
        match e.kind {
            fs::Kind::Folder => {
                self.path.push(e.name);
                self.restore = None;
                self.row = 0;
                self.load();
            }
            fs::Kind::Video | fs::Kind::Audio => {
                let Some(Volume {
                    state: VolumeState::Mounted { path, .. },
                    ..
                }) = self.volume().cloned()
                else {
                    return;
                };
                let mut file = PathBuf::from(path);
                file.extend(&self.path);
                file.push(&e.name);
                self.play(&file);
            }
            fs::Kind::Image => self
                .app
                .flash("Viewing photos isn't in this build", Tone::Info),
            fs::Kind::Subtitle | fs::Kind::Other => self
                .app
                .flash("TV OS can't open this kind of file", Tone::Info),
        }
    }

    /// Play `file` (on the focused drive) with the system player, from
    /// where the viewer stopped last time.
    fn play(&mut self, file: &std::path::Path) {
        let uri = tvos_app::uri::file_uri(file);
        let name = file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let title = file
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or(name);
        let drive = self.volume().map(fs::volume_name).unwrap_or_default();
        let subtitle = match file
            .parent()
            .and_then(|p| p.file_name())
            .filter(|_| !self.path.is_empty())
        {
            Some(folder) => format!("{drive} · {}", folder.to_string_lossy()),
            None => drive,
        };
        let start_ms = self.progress.resume_at(&uri);
        self.playing = Some(progress::Entry {
            uri: uri.clone(),
            title: title.clone(),
            subtitle: subtitle.clone(),
            position_ms: start_ms,
            duration_ms: 0,
        });
        self.app.play(PlayRequest {
            url: uri,
            title,
            subtitle,
            start_ms,
            ..Default::default()
        });
    }

    /// Show and play the `file://` URI Home asked for, once the drives are
    /// known: its drive, its folder, focus on it.
    fn open_pending(&mut self) {
        if !self.volumes_known && !tvos_app::headless() {
            return;
        }
        let Some(uri) = self.pending.take() else {
            return;
        };
        let Some(file) = tvos_app::uri::file_path(&uri) else {
            self.app.flash("Files can't open this link", Tone::Warning);
            return;
        };
        let found = self
            .volumes
            .iter()
            .enumerate()
            .find_map(|(i, v)| match &v.state {
                VolumeState::Mounted { path, .. } => file
                    .strip_prefix(path)
                    .ok()
                    .map(|rest| (i, rest.to_path_buf())),
                _ => None,
            });
        let Some((drive, rest)) = found else {
            self.app
                .flash("The drive with this video isn't plugged in", Tone::Info);
            return;
        };
        if !file.is_file() {
            self.app
                .flash("This video isn't on the drive any more", Tone::Info);
            return;
        }
        let mut folders: Vec<String> = rest
            .iter()
            .map(|c| c.to_string_lossy().into_owned())
            .collect();
        let name = folders.pop();
        self.drive = drive;
        self.volume_id = self.volume().map(|v| v.id.clone());
        self.path = folders;
        self.restore = name;
        self.in_list = true;
        self.load();
        self.play(&file);
    }

    /// Keep the loaded folder in step with the focused drive.
    fn reconcile(&mut self) {
        let want = self.volume().map(|v| v.id.clone());
        if want != self.volume_id {
            self.volume_id = want;
            self.path.clear();
            self.restore = None;
            self.row = 0;
            self.load();
        }
    }

    /// (Re)load the current folder of the current drive.
    fn load(&mut self) {
        self.generation += 1;
        let generation = self.generation;
        self.entries.clear();
        self.error = None;
        self.scroll = 0.0;
        let dir = match self.volume().map(|v| &v.state) {
            Some(VolumeState::Mounted { path, .. }) => {
                let mut p = PathBuf::from(path);
                p.extend(&self.path);
                p
            }
            _ => {
                self.loading = None;
                return;
            }
        };
        self.loading = Some((generation, Instant::now()));
        if tvos_app::headless() {
            // Screenshots don't wait for a thread.
            let r = fs::list_dir(&dir).map_err(|e| e.to_string());
            return self.loaded(generation, r);
        }
        std::thread::Builder::new()
            .name("list".into())
            .spawn(move || {
                let r = fs::list_dir(&dir).map_err(|e| e.to_string());
                later(move |f| f.loaded(generation, r));
            })
            .expect("spawn");
        // Most folders load in a few ms: "Loading…" only if it takes longer.
        let _ = slint::Timer::single_shot(Duration::from_millis(250), || with(|_| {}));
    }

    fn loaded(&mut self, generation: u64, r: Result<Vec<fs::Entry>, String>) {
        if generation != self.generation {
            return; // a newer folder was opened meanwhile
        }
        self.loading = None;
        match r {
            Ok(entries) => self.entries = entries,
            Err(e) => {
                log::warn!("{e}");
                self.error = Some(e);
            }
        }
        if let Some(name) = self.restore.take() {
            if let Some(i) = self.entries.iter().position(|e| e.name == name) {
                self.row = i;
            }
        }
        self.clamp();
    }

    fn volumes_changed(&mut self, volumes: Vec<Volume>) {
        // Keep focus on the same drive when others come and go.
        let focused = self.volume().map(|v| v.id.clone());
        self.volumes = volumes;
        self.volumes_known = true;
        if let Some(id) = focused {
            match self.volumes.iter().position(|v| v.id == id) {
                Some(i) => self.drive = i,
                None => {
                    self.in_list = false;
                    self.drive = 0;
                }
            }
        }
        self.reconcile();
        self.clamp();
        self.open_pending();
    }

    /// Scroll the listing so the focused row keeps one row of context.
    fn update_scroll(&mut self) -> f32 {
        let n = self.entries.len();
        let content = n as f32 * PITCH - 8.0 + 32.0;
        let max = (content - VIEWPORT).max(0.0);
        let top = self.row as f32 * PITCH;
        let mut s = self.scroll;
        if top + 88.0 + PITCH > s + VIEWPORT {
            s = top + 88.0 + PITCH - VIEWPORT;
        }
        if top - PITCH < s {
            s = top - PITCH;
        }
        self.scroll = s.clamp(0.0, max);
        self.scroll
    }

    /// Push the state to the window.
    fn sync(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let icons = ui.global::<Icons>();
        let drives: Vec<NavEntry> = self
            .volumes
            .iter()
            .map(|v| NavEntry {
                label: fs::volume_name(v).into(),
                icon: icons.get_drive(),
            })
            .collect();
        update_model(&self.m_drives, drives);
        ui.set_drive(self.drive as i32);
        ui.set_in_list(self.in_list);
        ui.set_row_index(self.row as i32);

        let (title, info, empty) = match self.volume() {
            None => (
                "No drives".to_string(),
                String::new(),
                "Plug in a USB drive to see its files here. Files only shows drives you add, never the box's own storage."
                    .to_string(),
            ),
            Some(v) => {
                let empty = if let Some(reason) = fs::unavailable_reason(v, &self.supported_formats) {
                    reason
                } else if let Some(e) = &self.error {
                    format!("This folder couldn't be read: {e}.")
                } else if let Some((_, since)) = self.loading {
                    if since.elapsed() > Duration::from_millis(200) { "Loading…".into() } else { String::new() }
                } else if self.path.is_empty() {
                    "This drive is empty.".into()
                } else {
                    "This folder is empty.".into()
                };
                (fs::volume_name(v), fs::volume_info(v), empty)
            }
        };
        let count = match self.entries.len() {
            0 => String::new(),
            1 => "1 item".into(),
            n => format!("{n} items"),
        };
        let path = if self.path.is_empty() {
            count
        } else if count.is_empty() {
            self.path.join("  ›  ")
        } else {
            format!("{}  ·  {count}", self.path.join("  ›  "))
        };
        ui.set_heading(title.into());
        ui.set_info(info.into());
        ui.set_path(path.into());
        ui.set_empty_text(empty.into());

        // Only the rows near the viewport go to the UI: folders can hold
        // thousands of entries.
        let scroll = self.update_scroll();
        let first = ((scroll / PITCH) as usize).saturating_sub(1);
        let count = (VIEWPORT / PITCH).ceil() as usize + SPARE_ROWS;
        let rows: Vec<SettingRow> = self
            .entries
            .iter()
            .skip(first)
            .take(count)
            .map(|e| {
                let (icon, kind, value) = match e.kind {
                    fs::Kind::Folder => (icons.get_folder(), 0, String::new()),
                    fs::Kind::Video => (icons.get_film(), 2, fs::fmt_size(e.size)),
                    fs::Kind::Audio => (icons.get_music(), 2, fs::fmt_size(e.size)),
                    fs::Kind::Image => (icons.get_photos(), 2, fs::fmt_size(e.size)),
                    fs::Kind::Subtitle | fs::Kind::Other => {
                        (icons.get_file(), 2, fs::fmt_size(e.size))
                    }
                };
                SettingRow {
                    label: e.name.as_str().into(),
                    value: value.into(),
                    icon,
                    kind,
                    ..Default::default()
                }
            })
            .collect();
        update_model(&self.m_rows, rows);
        ui.set_first(first as i32);
        ui.set_scroll(scroll);
    }
}
