//! DVD/Blu-ray: plays DVD-Video and Blu-ray discs with the system player. A
//! system app (decisions 0022 and 0033).
//!
//! Discs come from devd, which mounts them like any drive: a disc in an
//! optical drive, or a copy of one (a `BDMV` or `VIDEO_TS` folder at the
//! root) on a USB drive. What is on a disc is read with `tvos_disc`
//! (libbluray, libdvdread). No menus: Play plays the main title (the
//! film), the other titles are listed below it, and the player's Chapters
//! button has the disc's chapters. Where the viewer stopped in a title is
//! kept, per disc, and Play resumes there.

slint::include_modules!();

use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use tvos_app::{Action, App, Chapter, Event, PlayRequest, Tone};
use tvos_disc::{Disc, Kind, Location, Title};
use tvos_ipc::{Connection, DevEvent, DevRequest, Volume, VolumeState};

/// Titles shorter than this aren't listed (warnings, logos, menus' loops),
/// the main one aside.
const MIN_TITLE_MS: u64 = 10_000;
/// Resuming closer to either end than this starts over.
const RESUME_MARGIN_MS: u64 = 30_000;

/// What a volume holds, as far as this app is concerned.
#[derive(Debug, Clone)]
enum Content {
    /// Being looked at (a drive spins up first).
    Reading,
    Video(Disc),
    /// A data disc: no film on it.
    NotVideo,
    Failed(String),
}

#[derive(Debug, Clone)]
struct Entry {
    volume: Volume,
    /// Where it is mounted.
    root: PathBuf,
    content: Content,
}

/// What a row does.
#[derive(Debug, Clone, Copy, PartialEq)]
enum RowAction {
    Resume,
    PlayMain,
    /// A title, by its index in the disc's list.
    Play(usize),
    Eject,
}

struct Discs {
    app: App,
    ui: slint::Weak<DiscsWindow>,
    entries: Vec<Entry>,
    /// devd's first list has arrived.
    volumes_known: bool,
    /// Focus: the disc on the left, whether it is in its rows, which row.
    disc: usize,
    in_list: bool,
    row: usize,
    actions: Vec<RowAction>,
    /// What is playing: its URI and where its position is kept.
    playing: Option<(String, String)>,
    m_discs: Rc<VecModel<NavEntry>>,
    m_rows: Rc<VecModel<SettingRow>>,
}

thread_local! {
    static DISCS: RefCell<Option<Discs>> = const { RefCell::new(None) };
}

fn with(f: impl FnOnce(&mut Discs)) {
    DISCS.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut() {
            f(s);
            s.sync();
        }
    });
}

/// Run `f` on the app's state from any thread (on the UI thread, later).
fn later(f: impl FnOnce(&mut Discs) + Send + 'static) {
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
    let ui = DiscsWindow::new().expect("window");
    ui.set_reduce_motion(app.preferences().reduce_motion);
    let m_discs = Rc::new(VecModel::default());
    let m_rows = Rc::new(VecModel::default());
    ui.set_discs(ModelRc::from(m_discs.clone()));
    ui.set_rows(ModelRc::from(m_rows.clone()));
    let discs = Discs {
        app: app.clone(),
        ui: ui.as_weak(),
        entries: Vec::new(),
        volumes_known: false,
        disc: 0,
        in_list: false,
        row: 0,
        actions: Vec::new(),
        playing: None,
        m_discs,
        m_rows,
    };
    DISCS.with(|s| *s.borrow_mut() = Some(discs));
    with(|_| {});
    app.on_event(|e| with(|d| d.event(e)));
    if tvos_app::headless() {
        // For screenshots and tests: `volume:LABEL=/dir`, a disc mounted
        // there (read as on the box); `disc-demo`, a Blu-ray without
        // reading one.
        app.on_script_step(|step| {
            if step == "disc-demo" {
                with(|d| d.demo());
                return true;
            }
            let Some(spec) = step.strip_prefix("volume:") else {
                return false;
            };
            let (label, dir) = spec.split_once('=').unwrap_or((spec, ""));
            with(|d| {
                let mut volumes: Vec<Volume> = d.entries.iter().map(|e| e.volume.clone()).collect();
                volumes.push(Volume {
                    id: format!("sr{}", volumes.len()),
                    label: Some(label.into()),
                    fstype: "udf".into(),
                    format: "UDF".into(),
                    size_bytes: 25_000_000_000,
                    state: VolumeState::Mounted {
                        path: dir.into(),
                        read_only: true,
                        free_bytes: 0,
                    },
                    optical: true,
                });
                d.volumes_changed(volumes);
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
                            later(move |d| d.volumes_changed(volumes));
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        })
        .expect("spawn");
}

/// What the volume at `root` holds: whether it is a video disc, and what
/// is on it. Slow on a real drive: off the UI thread.
fn read(root: &std::path::Path) -> Content {
    let Some(kind) = tvos_disc::detect(root) else {
        return Content::NotVideo;
    };
    match Disc::open(root, kind) {
        Ok(disc) => Content::Video(disc),
        Err(e) => {
            log::warn!("{}: {e}", root.display());
            Content::Failed(e)
        }
    }
}

/// "1 h 04 min", "42 min", "8 s".
fn duration(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{} min", s / 60),
        _ => format!("{} h {:02} min", s / 3600, s / 60 % 60),
    }
}

/// "0:32", "1:02:05".
fn clock(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// A disc's label as a name: "COPPER_COAST" -> "Copper Coast".
fn pretty_label(label: &str) -> String {
    let spaced = label.replace('_', " ");
    if spaced.chars().any(|c| c.is_lowercase()) {
        return spaced.trim().to_string();
    }
    spaced
        .split_whitespace()
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f
                    .to_uppercase()
                    .chain(c.flat_map(|c| c.to_lowercase()))
                    .collect(),
                None => String::new(),
            }
        })
        .collect::<Vec<String>>()
        .join(" ")
}

impl Entry {
    fn name(&self) -> String {
        if let Content::Video(Disc { name: Some(n), .. }) = &self.content {
            return n.clone();
        }
        match &self.volume.label {
            Some(l) => pretty_label(l),
            None if self.volume.optical => "Disc".into(),
            None => "Drive".into(),
        }
    }

    /// Where the position in `title` is kept: the disc (its label, kind,
    /// the title and its length) rather than the drive it is in.
    fn resume_key(&self, kind: Kind, title: &Title) -> String {
        format!(
            "resume:{}:{}:{}:{}",
            kind.scheme(),
            self.volume.label.as_deref().unwrap_or(""),
            title.id,
            title.duration_ms
        )
    }
}

impl Discs {
    fn event(&mut self, e: Event) {
        match e {
            Event::Action { action, .. } => self.action(action),
            Event::Preferences(p) => {
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_reduce_motion(p.reduce_motion);
                }
            }
            Event::PlaybackEnded(r) => {
                let Some((uri, key)) = self.playing.take().filter(|(u, _)| *u == r.url) else {
                    return;
                };
                let store = self.app.local_storage();
                let near_end =
                    r.duration_ms > 0 && r.position_ms + RESUME_MARGIN_MS >= r.duration_ms;
                let saved = if r.finished || near_end || r.position_ms < RESUME_MARGIN_MS {
                    store.remove(&key).map(|_| ())
                } else {
                    store.set(&key, r.position_ms.to_string())
                };
                if let Err(e) = saved {
                    log::warn!("{uri}: position not kept: {e}");
                }
                // A failure was already shown by the system player.
            }
            Event::Open(_)
            | Event::Visible(_)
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
                    if let Some(i) = tvos_app::step(self.disc, self.entries.len(), d) {
                        self.disc = i;
                        self.row = 0;
                    }
                }
                Action::Right | Action::Ok if !self.actions.is_empty() => self.in_list = true,
                Action::Back => self.app.close(),
                _ => {}
            }
        } else {
            match action {
                Action::Up | Action::Down => {
                    let d = if action == Action::Up { -1 } else { 1 };
                    if let Some(i) = tvos_app::step(self.row, self.actions.len(), d) {
                        self.row = i;
                    }
                }
                Action::Ok => {
                    if let Some(&a) = self.actions.get(self.row) {
                        self.run(a);
                    }
                }
                Action::Left | Action::Back => self.in_list = false,
                _ => {}
            }
        }
    }

    fn entry(&self) -> Option<&Entry> {
        self.entries.get(self.disc)
    }

    fn run(&mut self, a: RowAction) {
        let Some(entry) = self.entry().cloned() else {
            return;
        };
        match a {
            RowAction::Eject => eject(entry.volume.id.clone()),
            RowAction::Resume | RowAction::PlayMain | RowAction::Play(_) => {
                let Content::Video(disc) = &entry.content else {
                    return;
                };
                let index = match a {
                    RowAction::Play(i) => Some(i),
                    _ => disc.main,
                };
                let Some(title) = index.and_then(|i| disc.titles.get(i)) else {
                    return;
                };
                self.play(&entry, disc, title, a == RowAction::Resume);
            }
        }
    }

    fn play(&mut self, entry: &Entry, disc: &Disc, title: &Title, resume: bool) {
        if disc.encrypted {
            self.app.flash(
                "This disc is copy-protected: TV OS can't play it",
                Tone::Warning,
            );
            return;
        }
        let uri = Location {
            kind: disc.kind,
            root: entry.root.clone(),
            title: title.id,
        }
        .uri();
        let key = entry.resume_key(disc.kind, title);
        let start_ms = if resume { self.resume_at(&key) } else { 0 };
        let main = disc.main_title().map(|m| m.id) == Some(title.id);
        let subtitle = if main {
            disc.kind.name().to_string()
        } else {
            let n = disc
                .titles
                .iter()
                .position(|t| t.id == title.id)
                .unwrap_or(0)
                + 1;
            format!("{} · Title {n}", disc.kind.name())
        };
        // One chapter is no chapters: the player then shows none.
        let chapters = if title.chapters_ms.len() > 1 {
            title
                .chapters_ms
                .iter()
                .map(|&start_ms| Chapter {
                    title: String::new(),
                    start_ms,
                })
                .collect()
        } else {
            Vec::new()
        };
        self.playing = Some((uri.clone(), key));
        self.app.play(PlayRequest {
            url: uri,
            title: entry.name(),
            subtitle,
            start_ms,
            chapters,
            ..Default::default()
        });
    }

    fn resume_at(&self, key: &str) -> u64 {
        self.app
            .local_storage()
            .get_string(key)
            .ok()
            .flatten()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0)
    }

    fn volumes_changed(&mut self, volumes: Vec<Volume>) {
        self.volumes_known = true;
        let focused = self.entry().map(|e| e.volume.id.clone());
        let mut entries = Vec::new();
        for v in volumes {
            let VolumeState::Mounted { path, .. } = &v.state else {
                // A disc devd couldn't mount: said in Files.
                continue;
            };
            let root = PathBuf::from(path);
            // The same disc as before keeps what was read of it.
            if let Some(old) = self
                .entries
                .iter()
                .find(|e| e.volume.id == v.id && e.root == root && e.volume.label == v.label)
            {
                entries.push(Entry {
                    volume: v,
                    ..old.clone()
                });
                continue;
            }
            if tvos_app::headless() {
                // Screenshots don't wait for a thread.
                let content = read(&root);
                if v.optical || !matches!(content, Content::NotVideo) {
                    entries.push(Entry {
                        volume: v,
                        root,
                        content,
                    });
                }
                continue;
            }
            entries.push(Entry {
                volume: v.clone(),
                root: root.clone(),
                content: Content::Reading,
            });
            let id = v.id;
            std::thread::Builder::new()
                .name("disc".into())
                .spawn(move || {
                    let content = read(&root);
                    later(move |d| d.read_done(&id, &root, content));
                })
                .expect("spawn");
        }
        self.entries = entries;
        // Keep focus on the same disc when others come and go.
        match focused.and_then(|id| self.entries.iter().position(|e| e.volume.id == id)) {
            Some(i) => self.disc = i,
            None => {
                self.disc = 0;
                self.in_list = false;
                self.row = 0;
            }
        }
        self.clamp();
    }

    /// What is on volume `id` (mounted at `root`) has been read.
    fn read_done(&mut self, id: &str, root: &std::path::Path, content: Content) {
        let Some(i) = self
            .entries
            .iter()
            .position(|e| e.volume.id == id && e.root == root)
        else {
            return; // gone meanwhile
        };
        // A USB drive is listed only if it holds a copy of a disc.
        if matches!(content, Content::NotVideo) && !self.entries[i].volume.optical {
            self.entries.remove(i);
            if self.disc > i {
                self.disc -= 1;
            }
        } else {
            self.entries[i].content = content;
        }
        self.clamp();
    }

    /// A Blu-ray, without reading one: for screenshots and tests.
    fn demo(&mut self) {
        let t = |id, minutes: u64, chapters: u64| Title {
            id,
            duration_ms: minutes * 60_000,
            chapters_ms: (0..chapters)
                .map(|c| c * minutes * 60_000 / chapters)
                .collect(),
            angles: 1,
            streams: Vec::new(),
            palette: None,
        };
        self.entries.push(Entry {
            volume: Volume {
                id: "sr0".into(),
                label: Some("COPPER_COAST".into()),
                fstype: "udf".into(),
                format: "UDF".into(),
                size_bytes: 25_000_000_000,
                state: VolumeState::Mounted {
                    path: "/run/media/sr0".into(),
                    read_only: true,
                    free_bytes: 0,
                },
                optical: true,
            },
            root: "/run/media/sr0".into(),
            content: Content::Video(Disc {
                kind: Kind::Bluray,
                name: Some("Copper Coast".into()),
                encrypted: false,
                titles: vec![t(800, 112, 24), t(1, 3, 1), t(2, 24, 4)],
                main: Some(0),
            }),
        });
        self.clamp();
    }

    /// The rows of the focused disc, and what each does.
    fn rows(&self) -> (Vec<SettingRow>, Vec<RowAction>) {
        let mut rows = Vec::new();
        let mut actions = Vec::new();
        let Some(entry) = self.entry() else {
            return (rows, actions);
        };
        let Some(ui) = self.ui.upgrade() else {
            return (rows, actions);
        };
        let icons = ui.global::<Icons>();
        let row = |label: String, value: String, icon: slint::SharedString| SettingRow {
            label: label.into(),
            value: value.into(),
            icon,
            kind: 3,
            ..Default::default()
        };
        if let Content::Video(disc) = &entry.content {
            if !disc.encrypted {
                if let Some(main) = disc.main_title() {
                    let at = self.resume_at(&entry.resume_key(disc.kind, main));
                    if at > 0 {
                        rows.push(row(
                            "Resume".into(),
                            format!("from {}", clock(at)),
                            icons.get_play(),
                        ));
                        actions.push(RowAction::Resume);
                        rows.push(row(
                            "Play from the beginning".into(),
                            duration(main.duration_ms),
                            icons.get_restart(),
                        ));
                    } else {
                        rows.push(row(
                            "Play".into(),
                            duration(main.duration_ms),
                            icons.get_play(),
                        ));
                    }
                    actions.push(RowAction::PlayMain);
                }
                let mut header = "OTHER TITLES";
                for (i, t) in disc.titles.iter().enumerate() {
                    if Some(i) == disc.main || t.duration_ms < MIN_TITLE_MS {
                        continue;
                    }
                    let mut r = row(
                        format!("Title {}", i + 1),
                        duration(t.duration_ms),
                        icons.get_film(),
                    );
                    r.header = header.into();
                    header = "";
                    rows.push(r);
                    actions.push(RowAction::Play(i));
                }
            }
        }
        if entry.volume.optical {
            rows.push(row("Eject".into(), String::new(), icons.get_eject()));
            actions.push(RowAction::Eject);
        }
        (rows, actions)
    }

    /// Keep focus valid after the lists change.
    fn clamp(&mut self) {
        self.disc = self.disc.min(self.entries.len().saturating_sub(1));
        let (_, actions) = self.rows();
        self.row = self.row.min(actions.len().saturating_sub(1));
        if self.in_list && actions.is_empty() {
            self.in_list = false;
        }
    }

    /// Push the state to the window.
    fn sync(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let icons = ui.global::<Icons>();
        let discs: Vec<NavEntry> = self
            .entries
            .iter()
            .map(|e| NavEntry {
                label: e.name().into(),
                icon: if e.volume.optical {
                    icons.get_disc()
                } else {
                    icons.get_drive()
                },
            })
            .collect();
        update_model(&self.m_discs, discs);
        let (rows, actions) = self.rows();
        self.actions = actions;
        self.row = self.row.min(self.actions.len().saturating_sub(1));
        if self.actions.is_empty() {
            self.in_list = false;
        }
        update_model(&self.m_rows, rows);
        ui.set_disc(self.disc as i32);
        ui.set_in_list(self.in_list);
        ui.set_row_index(self.row as i32);

        let (heading, info, empty) = match self.entry() {
            None if !self.volumes_known && !tvos_app::headless() => {
                (String::new(), String::new(), String::new())
            }
            None => (
                "No disc".into(),
                String::new(),
                "Put a DVD or a Blu-ray in a drive connected to the box. A copy of a disc on a USB drive (its BDMV or VIDEO_TS folder) shows here too."
                    .into(),
            ),
            Some(e) => {
                let info = match &e.content {
                    Content::Reading => "Reading the disc…".into(),
                    Content::NotVideo => "No film on this disc: its files are in Files.".into(),
                    Content::Failed(why) => format!("This disc can't be read: {why}."),
                    Content::Video(d) if d.encrypted => format!(
                        "{} · Copy-protected: TV OS can't play protected discs yet.",
                        d.kind.name()
                    ),
                    Content::Video(d) => match d.main_title() {
                        Some(m) => {
                            let mut parts = vec![d.kind.name().to_string(), duration(m.duration_ms)];
                            let langs: Vec<String> = m
                                .streams
                                .iter()
                                .filter(|s| s.audio)
                                .filter_map(|s| s.language.as_deref())
                                .map(|l| tvos_media::lang::name(l).unwrap_or_else(|| l.to_string()))
                                .fold(Vec::new(), |mut v, l| {
                                    if !v.contains(&l) {
                                        v.push(l);
                                    }
                                    v
                                });
                            if !langs.is_empty() {
                                parts.push(langs.join(", "));
                            }
                            if m.chapters_ms.len() > 1 {
                                parts.push(format!("{} chapters", m.chapters_ms.len()));
                            }
                            parts.join("  ·  ")
                        }
                        None => format!("{} · No titles to play", d.kind.name()),
                    },
                };
                (e.name(), info, String::new())
            }
        };
        ui.set_heading(heading.into());
        ui.set_info(info.into());
        ui.set_empty_text(empty.into());
    }
}

/// Ask devd to eject the disc in volume `id`. The volume list follows; the
/// shell says if it can't.
fn eject(id: String) {
    if tvos_app::headless() {
        return;
    }
    std::thread::Builder::new()
        .name("eject".into())
        .spawn(move || {
            let r = Connection::connect("devd").and_then(|mut c| {
                c.send(&DevRequest::Eject { id: id.clone() })?;
                c.recv::<DevEvent>()
            });
            match r {
                Ok(Some(DevEvent::Ejected { error: None, .. })) => log::info!("{id} ejected"),
                Ok(Some(DevEvent::Ejected { error: Some(e), .. })) => log::warn!("{id}: {e}"),
                Ok(_) => {}
                Err(e) => {
                    log::warn!("devd: {e}");
                    later(|d| d.app.flash("The disc can't be ejected now", Tone::Warning));
                }
            }
        })
        .expect("spawn");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_read_as_names() {
        assert_eq!(pretty_label("COPPER_COAST"), "Copper Coast");
        assert_eq!(pretty_label("Holidays 2024"), "Holidays 2024");
        assert_eq!(pretty_label("TVOS_TEST_FILM"), "Tvos Test Film");
    }

    #[test]
    fn lengths_read_as_words() {
        assert_eq!(duration(8_000), "8 s");
        assert_eq!(duration(42 * 60_000), "42 min");
        assert_eq!(duration(64 * 60_000 + 5_000), "1 h 04 min");
        assert_eq!(clock(32_000), "0:32");
        assert_eq!(clock(3_725_000), "1:02:05");
    }
}
