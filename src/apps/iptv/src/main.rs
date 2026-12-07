//! IPTV: the system app that makes channels of M3U playlists, with their
//! XMLTV guide, for Live TV. A channel provider (decision 0034): it
//! publishes its lineup and guide to the shell, which keeps them; the TV
//! app shows and plays them.
//!
//! A playlist is an address (an IPTV service's, a tuner's: HDHomeRun,
//! tvheadend) or a file on a USB drive, copied in. Its guide is the one it
//! names (`url-tvg`), an address typed, or a file next to it on the drive.
//! They are fetched again when the shell asks (the TV app is open and they
//! are half a day old), when the app opens and they are, and on Update
//! now.

slint::include_modules!();

mod m3u;
mod sources;
mod xmltv;

use slint::{ComponentHandle, Model, ModelRc, VecModel};
use sources::Source;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use tvos_app::{Action, App, Event, TextLayout, TextRequest, Tone};
use tvos_ipc::{Connection, DevEvent, DevRequest, Volume, VolumeState};
use tvos_live::time;

/// Where the playlists are kept (local storage).
const KEY: &str = "playlists";

#[derive(Debug, Clone, PartialEq)]
enum RowAction {
    Update,
    Guide,
    Rename,
    Remove,
    AddAddress,
    /// A playlist found on a drive, by its index in `found`.
    AddFile(usize),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Ask {
    Address,
    Guide(usize),
    Rename(usize),
}

struct Iptv {
    app: App,
    ui: slint::Weak<IptvWindow>,
    sources: Vec<Source>,
    /// Focus on the left: a playlist, or Add (after them).
    sel: usize,
    in_list: bool,
    row: usize,
    actions: Vec<RowAction>,
    /// Playlists on the drives mounted: (path, the drive's name).
    found: Vec<(PathBuf, String)>,
    /// A refresh runs; the shell's calls waiting for it.
    refreshing: bool,
    waiting: Vec<u32>,
    /// Another refresh is wanted once this one ends.
    again: bool,
    /// Remove was pressed once: OK again removes.
    confirm_remove: bool,
    asking: Option<(u32, Ask)>,
    m_nav: Rc<VecModel<NavEntry>>,
    m_rows: Rc<VecModel<SettingRow>>,
}

thread_local! {
    static IPTV: RefCell<Option<Iptv>> = const { RefCell::new(None) };
}

fn with(f: impl FnOnce(&mut Iptv)) {
    IPTV.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut() {
            f(s);
            s.sync();
        }
    });
}

fn later(f: impl FnOnce(&mut Iptv) + Send + 'static) {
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
    let ui = IptvWindow::new().expect("window");
    ui.set_reduce_motion(app.preferences().reduce_motion);
    let sources: Vec<Source> = app
        .local_storage()
        .get_json(KEY)
        .map_err(|e| log::warn!("playlists: {e}"))
        .ok()
        .flatten()
        .unwrap_or_default();
    let iptv = Iptv {
        app: app.clone(),
        ui: ui.as_weak(),
        sources,
        sel: 0,
        in_list: false,
        row: 0,
        actions: Vec::new(),
        found: Vec::new(),
        refreshing: false,
        waiting: Vec::new(),
        again: false,
        confirm_remove: false,
        asking: None,
        m_nav: Rc::new(VecModel::default()),
        m_rows: Rc::new(VecModel::default()),
    };
    ui.set_entries(ModelRc::from(iptv.m_nav.clone()));
    ui.set_rows(ModelRc::from(iptv.m_rows.clone()));
    IPTV.with(|s| *s.borrow_mut() = Some(iptv));
    with(|_| {});
    app.on_event(|e| with(|s| s.event(e)));
    if tvos_app::headless() {
        // For screenshots and tests: `volume:LABEL=/dir`, a drive mounted
        // there; `add:<address>`, a playlist added as if typed.
        app.on_script_step(|step| {
            if let Some(spec) = step.strip_prefix("volume:") {
                let (label, dir) = spec.split_once('=').unwrap_or((spec, ""));
                let v = Volume {
                    id: "sda1".into(),
                    label: Some(label.into()),
                    fstype: "vfat".into(),
                    format: "FAT32".into(),
                    size_bytes: 0,
                    state: VolumeState::Mounted {
                        path: dir.into(),
                        read_only: true,
                        free_bytes: 0,
                    },
                    optical: false,
                };
                with(|s| s.volumes_changed(vec![v]));
                return true;
            }
            if let Some(url) = step.strip_prefix("add:") {
                let url = url.to_string();
                with(|s| s.add_address(url));
                return true;
            }
            false
        });
    } else {
        follow_devd();
    }
    ui.show().expect("show");
    if let Err(e) = app.run() {
        log::error!("{e}");
    }
}

/// devd's drives, as they come and go.
fn follow_devd() {
    std::thread::Builder::new()
        .name("devd".into())
        .spawn(|| loop {
            if let Ok(mut c) = Connection::connect_wait("devd", None) {
                if c.send(&DevRequest::Subscribe).is_ok() {
                    while let Ok(Some(ev)) = c.recv::<DevEvent>() {
                        if let DevEvent::Volumes { volumes } = ev {
                            later(move |s| s.volumes_changed(volumes));
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        })
        .expect("spawn");
}

impl Iptv {
    fn event(&mut self, e: Event) {
        match e {
            Event::Open(_) => {
                // Old: fetched again (the shell asks too, when Live TV opens).
                let now = time::now();
                if self
                    .sources
                    .iter()
                    .any(|s| now - s.updated_at >= tvos_live::STALE_SECS)
                {
                    self.refresh();
                }
            }
            Event::RefreshLineup { id } => {
                self.waiting.push(id);
                self.refresh();
            }
            // Every channel of a playlist has its stream: nothing to ask.
            Event::ResolveChannel { id, .. } => self
                .app
                .channel_resolved(id, Err("This channel's address is in its playlist".into())),
            Event::Action { action, .. } => self.action(action),
            Event::TextEntered { id, text } => self.text_entered(id, text),
            Event::Preferences(p) => {
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_reduce_motion(p.reduce_motion);
                }
            }
            Event::Visible(_)
            | Event::PlaybackProgress(_)
            | Event::PlaybackEnded(_)
            | Event::System(_)
            | Event::Audio(_)
            | Event::Stop => {}
        }
    }

    fn save(&self) {
        if let Err(e) = self.app.local_storage().set_json(KEY, &self.sources) {
            log::error!("playlists: {e}");
            self.app
                .notify("The playlists couldn't be saved", Tone::Warning);
        }
    }

    /// Fetch every playlist and guide, then publish them all (a refresh
    /// asked for while one runs follows it).
    fn refresh(&mut self) {
        if self.refreshing {
            self.again = true;
            return;
        }
        self.refreshing = true;
        let sources = self.sources.clone();
        let dir = self.app.data_dir().to_path_buf();
        let work = move || sources::refresh(&sources, &dir, time::now());
        if tvos_app::headless() {
            let r = work();
            self.refreshed(r);
            return;
        }
        std::thread::Builder::new()
            .name("refresh".into())
            .spawn(move || {
                let r = work();
                later(move |s| s.refreshed(r));
            })
            .expect("spawn");
    }

    fn refreshed(&mut self, r: sources::Refreshed) {
        self.refreshing = false;
        // How each went, for the playlists still there (one may have been
        // removed, or renamed, meanwhile).
        for done in r.sources {
            if let Some(s) = self.sources.iter_mut().find(|s| s.id == done.id) {
                s.updated_at = done.updated_at;
                s.channels = done.channels;
                s.with_guide = done.with_guide;
                s.skipped = done.skipped;
                s.error = done.error;
                s.guide_error = done.guide_error;
            }
        }
        self.save();
        let ids: Vec<String> = self.sources.iter().map(|s| s.id.clone()).collect();
        let mine = |id: &str| ids.iter().any(|s| id.split('/').next() == Some(s));
        let channels: Vec<_> = r.channels.into_iter().filter(|c| mine(&c.id)).collect();
        self.app.publish_lineup(channels);
        for (id, programmes) in r.guides.into_iter().filter(|(id, _)| mine(id)) {
            self.app.publish_guide(id, programmes);
        }
        for id in std::mem::take(&mut self.waiting) {
            self.app.lineup_refreshed(id, Ok(()));
        }
        if std::mem::take(&mut self.again) {
            self.refresh();
        }
    }

    fn volumes_changed(&mut self, volumes: Vec<Volume>) {
        let roots: Vec<(PathBuf, String)> = volumes
            .into_iter()
            .filter_map(|v| match v.state {
                VolumeState::Mounted { path, .. } => Some((
                    PathBuf::from(path),
                    v.label.unwrap_or_else(|| "USB drive".into()),
                )),
                _ => None,
            })
            .collect();
        let scan = move || {
            roots
                .iter()
                .flat_map(|(root, label)| {
                    sources::find_playlists(root)
                        .into_iter()
                        .map(move |p| (p, label.clone()))
                })
                .collect::<Vec<_>>()
        };
        if tvos_app::headless() {
            self.found = scan();
            return;
        }
        std::thread::Builder::new()
            .name("drives".into())
            .spawn(move || {
                let found = scan();
                later(move |s| s.found = found);
            })
            .expect("spawn");
    }

    fn next_id(&self) -> String {
        let n = self
            .sources
            .iter()
            .filter_map(|s| s.id.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        (n + 1).to_string()
    }

    fn add_address(&mut self, url: String) {
        let url = url.trim().to_string();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            self.app.flash(
                "A playlist's address starts with http:// or https://",
                Tone::Warning,
            );
            return;
        }
        let s = Source {
            id: self.next_id(),
            name: sources::name_of(&url),
            url: Some(url),
            ..Default::default()
        };
        self.added(s);
    }

    fn add_file(&mut self, i: usize) {
        let Some((path, _)) = self.found.get(i).cloned() else {
            return;
        };
        let id = self.next_id();
        let dir = self.app.data_dir().to_path_buf();
        let file = match sources::keep_copy(&path, &dir, &format!("{id}.m3u")) {
            Ok(f) => f,
            Err(e) => {
                self.app
                    .flash(format!("The playlist can't be copied: {e}"), Tone::Warning);
                return;
            }
        };
        let guide_file = sources::guide_beside(&path).and_then(|g| {
            let x = if g.to_string_lossy().ends_with(".gz") {
                "xml.gz"
            } else {
                "xml"
            };
            sources::keep_copy(&g, &dir, &format!("{id}.{x}")).ok()
        });
        let s = Source {
            id,
            name: sources::name_of(&path.to_string_lossy()),
            file: Some(file),
            guide_file,
            ..Default::default()
        };
        self.added(s);
    }

    fn added(&mut self, s: Source) {
        self.app.flash(
            format!("{} added: its channels are coming", s.name),
            Tone::Success,
        );
        self.sources.push(s);
        self.sel = self.sources.len() - 1;
        self.in_list = false;
        self.row = 0;
        self.save();
        self.refresh();
    }

    fn remove(&mut self, i: usize) {
        if i >= self.sources.len() {
            return;
        }
        let s = self.sources.remove(i);
        sources::forget(self.app.data_dir(), &s.id);
        self.app.flash(format!("{} removed", s.name), Tone::Info);
        self.save();
        self.in_list = false;
        self.row = 0;
        self.sel = self.sel.min(self.sources.len());
        // Its channels go: the others are published again.
        self.refresh();
    }

    fn ask(&mut self, what: Ask) {
        let request = match what {
            Ask::Address => TextRequest {
                title: "Playlist address".into(),
                subtitle: "An M3U playlist of channels: http://… or https://…".into(),
                done_label: "Add".into(),
                layout: TextLayout::Address,
                ..Default::default()
            },
            Ask::Guide(i) => TextRequest {
                title: "Guide address".into(),
                subtitle: "An XMLTV file: what is on each channel. Empty: the playlist's own."
                    .into(),
                initial: self.sources[i].guide_url.clone().unwrap_or_default(),
                done_label: "Save".into(),
                empty_hint: "Empty: the playlist's own guide".into(),
                layout: TextLayout::Address,
                ..Default::default()
            },
            Ask::Rename(i) => TextRequest {
                title: "Name".into(),
                initial: self.sources[i].name.clone(),
                min_len: 1,
                max_len: 60,
                done_label: "Save".into(),
                ..Default::default()
            },
        };
        let id = self.app.text_input(request);
        self.asking = Some((id, what));
    }

    fn text_entered(&mut self, id: u32, text: Option<String>) {
        let Some((_, what)) = self.asking.filter(|(a, _)| *a == id) else {
            return;
        };
        self.asking = None;
        let Some(text) = text else { return };
        match what {
            Ask::Address => self.add_address(text),
            Ask::Guide(i) if i < self.sources.len() => {
                let t = text.trim();
                if !t.is_empty() && !(t.starts_with("http://") || t.starts_with("https://")) {
                    self.app.flash(
                        "A guide's address starts with http:// or https://",
                        Tone::Warning,
                    );
                    return;
                }
                self.sources[i].guide_url = (!t.is_empty()).then(|| t.to_string());
                self.save();
                self.refresh();
            }
            Ask::Rename(i) if i < self.sources.len() => {
                self.sources[i].name = text.trim().to_string();
                self.save();
            }
            _ => {}
        }
    }

    fn action(&mut self, action: Action) {
        let entries = self.sources.len() + 1;
        if !self.in_list {
            match action {
                Action::Up | Action::Down => {
                    let d = if action == Action::Up { -1 } else { 1 };
                    if let Some(i) = tvos_app::step(self.sel, entries, d) {
                        self.sel = i;
                        self.row = 0;
                        self.confirm_remove = false;
                    }
                }
                Action::Right | Action::Ok if !self.actions.is_empty() => self.in_list = true,
                Action::Back => self.app.close(),
                _ => {}
            }
            return;
        }
        match action {
            Action::Up | Action::Down => {
                let d = if action == Action::Up { -1 } else { 1 };
                if let Some(i) = tvos_app::step(self.row, self.actions.len(), d) {
                    self.row = i;
                    self.confirm_remove = false;
                }
            }
            Action::Ok => {
                if let Some(a) = self.actions.get(self.row).cloned() {
                    self.run(a);
                }
            }
            Action::Left | Action::Back => {
                self.in_list = false;
                self.confirm_remove = false;
            }
            _ => {}
        }
    }

    fn run(&mut self, a: RowAction) {
        let i = self.sel;
        match a {
            RowAction::Update => {
                self.refresh();
                self.app.flash("Updating the channels", Tone::Info);
            }
            RowAction::Guide => self.ask(Ask::Guide(i)),
            RowAction::Rename => self.ask(Ask::Rename(i)),
            RowAction::Remove if self.confirm_remove => {
                self.confirm_remove = false;
                self.remove(i);
            }
            RowAction::Remove => self.confirm_remove = true,
            RowAction::AddAddress => self.ask(Ask::Address),
            RowAction::AddFile(k) => self.add_file(k),
        }
    }

    /// The rows of what is focused on the left, and what each does.
    fn rows(&self, ui: &IptvWindow) -> (Vec<SettingRow>, Vec<RowAction>) {
        let icons = ui.global::<Icons>();
        let mut rows = Vec::new();
        let mut actions = Vec::new();
        let row = |label: String, value: String, icon, kind| SettingRow {
            label: label.into(),
            value: value.into(),
            icon,
            kind,
            ..Default::default()
        };
        let now = time::now();
        match self.sources.get(self.sel) {
            Some(s) => {
                let mut status = row(String::new(), String::new(), icons.get_tv(), 4);
                if s.updated_at == 0 {
                    status.label = if self.refreshing {
                        "Getting its channels…"
                    } else {
                        "Not read yet"
                    }
                    .into();
                } else {
                    status.label = match s.channels {
                        1 => "1 channel".to_string(),
                        n => format!("{n} channels"),
                    }
                    .into();
                    let mut parts = vec![format!(
                        "Updated {} {}",
                        time::day(s.updated_at, now).to_lowercase(),
                        time::hm(s.updated_at)
                    )];
                    if s.channels > 0 {
                        parts.push(format!("{} with a guide", s.with_guide));
                    }
                    if s.skipped > 0 {
                        parts.push(format!("{} that can't play here", s.skipped));
                    }
                    status.value = parts.join(" · ").into();
                    status.tone = 1;
                }
                if let Some(e) = s.error.as_ref().or(s.guide_error.as_ref()) {
                    status.value = e.as_str().into();
                    status.tone = 2;
                }
                // A card: not focusable.
                rows.push(status);
                actions.push(None);
                let mut update = row("Update now".into(), String::new(), icons.get_restart(), 3);
                if self.refreshing {
                    update.value = "Updating…".into();
                }
                rows.push(update);
                actions.push(Some(RowAction::Update));
                let guide = match (&s.guide_url, &s.guide_file) {
                    (Some(u), _) => sources::name_of(u),
                    (None, Some(_)) => "From the drive".into(),
                    (None, None) => "The playlist's own".into(),
                };
                let mut g = row("Guide".into(), guide, icons.get_chapters(), 0);
                g.description = "An XMLTV address: what is on each channel".into();
                rows.push(g);
                actions.push(Some(RowAction::Guide));
                rows.push(row("Name".into(), s.name.clone(), icons.get_info(), 0));
                actions.push(Some(RowAction::Rename));
                let mut r = row(
                    if self.confirm_remove {
                        "Remove: OK again to remove it".into()
                    } else {
                        "Remove".into()
                    },
                    String::new(),
                    icons.get_alert(),
                    3,
                );
                r.tone = 3;
                rows.push(r);
                actions.push(Some(RowAction::Remove));
            }
            None => {
                let mut a = row(
                    "Playlist address".into(),
                    String::new(),
                    icons.get_link(),
                    3,
                );
                a.description = "An M3U playlist from an IPTV service or a tuner".into();
                rows.push(a);
                actions.push(Some(RowAction::AddAddress));
                let mut header = "ON A USB DRIVE";
                for (k, (path, label)) in self.found.iter().enumerate() {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let mut r = row(name, label.clone(), icons.get_file(), 3);
                    r.header = header.into();
                    header = "";
                    rows.push(r);
                    actions.push(Some(RowAction::AddFile(k)));
                }
            }
        }
        // Only rows that do something take focus: the status card is
        // before them.
        let skip = actions.iter().take_while(|a| a.is_none()).count();
        (rows, actions.into_iter().skip(skip).flatten().collect())
    }

    fn sync(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let icons = ui.global::<Icons>();
        let mut nav: Vec<NavEntry> = self
            .sources
            .iter()
            .map(|s| NavEntry {
                label: s.name.as_str().into(),
                icon: if s.error.is_some() {
                    icons.get_alert()
                } else {
                    icons.get_tv()
                },
            })
            .collect();
        nav.push(NavEntry {
            label: "Add a playlist".into(),
            icon: icons.get_plus(),
        });
        update_model(&self.m_nav, nav);
        self.sel = self.sel.min(self.sources.len());
        let (rows, actions) = self.rows(&ui);
        // The status card is above the focusable rows.
        let offset = rows.len() - actions.len();
        self.actions = actions;
        self.row = self.row.min(self.actions.len().saturating_sub(1));
        if self.actions.is_empty() {
            self.in_list = false;
        }
        update_model(&self.m_rows, rows);
        ui.set_entry(self.sel as i32);
        ui.set_in_list(self.in_list);
        ui.set_row_index((self.row + offset) as i32);
        let (heading, info) = match self.sources.get(self.sel) {
            Some(s) => (
                s.name.clone(),
                s.url
                    .clone()
                    .map(|u| sources::name_of(&u))
                    .map(|h| format!("Playlist from {h}"))
                    .unwrap_or_else(|| "Playlist copied from a USB drive".into()),
            ),
            None => (
                "Add a playlist".into(),
                if self.found.is_empty() {
                    "Type its address, or plug in a USB drive with an .m3u file.".into()
                } else {
                    "Type its address, or pick a file on a USB drive.".into()
                },
            ),
        };
        ui.set_heading(heading.into());
        ui.set_info(info.into());
    }
}
