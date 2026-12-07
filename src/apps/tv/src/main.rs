//! Live TV: the system app that shows what is on the channels every
//! channel provider publishes, and plays them (decision 0034).
//!
//! Providers (an IPTV playlist, a tuner, a service's app) publish their
//! channels and guide to the shell, which keeps them (`tvos_live::Store`);
//! this app reads them, and asks the shell to play a channel
//! (`SystemRequest::Watch`): the shell asks the provider where it plays if
//! it must, and zaps through the list the viewer tuned from.
//!
//! One screen, as Google TV's Live tab: the focused programme at the top,
//! filters (all channels, favourites, each provider, each kind of
//! channel), what is on now, and the guide, channels down and time across.

slint::include_modules!();

mod guide;

use guide::Focus;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;
use tvos_app::{
    Action, App, ChannelRef, Event, LiveChannel, Programme, SystemEvent, SystemRequest, Tone,
};
use tvos_live::time;

/// Guide rows built at a time: what fits under the time line.
const ROWS: usize = 7;
/// Cards in the On now row.
const ON_NOW: usize = 15;
/// Channel logos, fitted in their plate at this size (the hero's).
const LOGO: (f32, f32) = (128.0, 72.0);
/// On now cards' pictures, 16:9.
const CARD: (f32, f32) = (360.0, 203.0);
/// The IPTV app: where to go when there are no channels yet.
const IPTV: &str = "tvos.iptv";
/// The preview: where on the stage (screen.slint's), and how long focus
/// rests on a channel before it plays (scrolling past opens no stream).
const PREVIEW: tvos_app::Rect = tvos_app::Rect {
    x: 1344,
    y: 96,
    w: 480,
    h: 270,
};
const PREVIEW_AFTER: Duration = Duration::from_millis(700);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Zone {
    Chips,
    OnNow,
    Guide,
}

/// A filter above the guide.
#[derive(Debug, Clone, PartialEq)]
enum Filter {
    All,
    Favourites,
    Provider(String),
    Group(String),
}

struct Chan {
    r: ChannelRef,
    ch: LiveChannel,
}

struct Tv {
    app: App,
    ui: slint::Weak<TvWindow>,
    store: tvos_live::Store,
    /// Channel providers, by id, with their names (the shell's Apps news).
    providers: Vec<(String, String)>,
    /// The shell's news has come (else the providers are those on disk).
    apps_known: bool,
    revision: u64,
    refreshing: Vec<String>,
    /// Asked the providers to publish again (once a run).
    refresh_asked: bool,
    /// Every channel, provider after provider, each in its order.
    channels: Vec<Chan>,
    favourites: Vec<ChannelRef>,
    recent: Vec<ChannelRef>,
    filters: Vec<(Filter, String)>,
    filter: usize,
    /// The channels the filter keeps (indices in `channels`).
    list: Vec<usize>,
    /// The On now row's channels (indices in `channels`).
    on_now: Vec<usize>,
    zone: Zone,
    card: usize,
    /// The guide: the focused row (in `list`), the first shown, focus on
    /// it, and the window's start.
    row: usize,
    top: usize,
    focus: Focus,
    window: i64,
    guides: HashMap<ChannelRef, Rc<Vec<Programme>>>,
    /// Pictures, decoded (None: loading, or it didn't).
    logos: HashMap<String, Option<slint::Image>>,
    pictures: HashMap<String, Option<slint::Image>>,
    /// Scripted runs: the time it is.
    fixed_now: Option<i64>,
    /// The channel the shell was last asked to preview, and the timer
    /// that asks for the one focused once focus rests.
    preview_sent: Option<ChannelRef>,
    preview_timer: slint::Timer,
    m_filters: Rc<VecModel<FilterChip>>,
    m_cards: Rc<VecModel<NowCard>>,
    m_rows: Rc<VecModel<GuideRow>>,
    m_ticks: Rc<VecModel<Tick>>,
}

thread_local! {
    static TV: RefCell<Option<Tv>> = const { RefCell::new(None) };
}

fn with(f: impl FnOnce(&mut Tv)) {
    TV.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut() {
            f(s);
            s.sync();
        }
    });
}

/// Run `f` on the app's state from any thread (on the UI thread, later).
fn later(f: impl FnOnce(&mut Tv) + Send + 'static) {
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
    let ui = TvWindow::new().expect("window");
    ui.set_reduce_motion(app.preferences().reduce_motion);
    let tv = Tv {
        app: app.clone(),
        ui: ui.as_weak(),
        store: tvos_live::Store::open_default(),
        providers: Vec::new(),
        apps_known: false,
        revision: 0,
        refreshing: Vec::new(),
        refresh_asked: false,
        channels: Vec::new(),
        favourites: Vec::new(),
        recent: Vec::new(),
        filters: Vec::new(),
        filter: 0,
        list: Vec::new(),
        on_now: Vec::new(),
        zone: Zone::Chips,
        card: 0,
        row: 0,
        top: 0,
        focus: Focus::At(0),
        window: 0,
        guides: HashMap::new(),
        logos: HashMap::new(),
        pictures: HashMap::new(),
        fixed_now: None,
        preview_sent: None,
        preview_timer: slint::Timer::default(),
        m_filters: Rc::new(VecModel::default()),
        m_cards: Rc::new(VecModel::default()),
        m_rows: Rc::new(VecModel::default()),
        m_ticks: Rc::new(VecModel::default()),
    };
    ui.set_filters(ModelRc::from(tv.m_filters.clone()));
    ui.set_cards(ModelRc::from(tv.m_cards.clone()));
    ui.set_rows(ModelRc::from(tv.m_rows.clone()));
    ui.set_ticks(ModelRc::from(tv.m_ticks.clone()));
    TV.with(|s| *s.borrow_mut() = Some(tv));
    with(|t| t.reload());
    app.on_event(|e| with(|t| t.event(e)));
    if tvos_app::headless() {
        // For screenshots and tests: `live-demo`, channels and a guide in
        // the run's data folder; `now:<unix time>`, the time it is.
        app.on_script_step(|step| {
            if let Some(t) = step.strip_prefix("now:") {
                let t = t.parse().ok();
                with(|tv| {
                    tv.fixed_now = t;
                    tv.window = guide::floor_slot(tv.now());
                    tv.focus = Focus::At(tv.now());
                });
                return true;
            }
            if step == "live-demo" {
                with(|tv| tv.demo());
                return true;
            }
            false
        });
    }
    // The time line and what is on move with the clock.
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(20), || {
        with(|t| t.clock())
    });
    ui.show().expect("show");
    if let Err(e) = app.run() {
        log::error!("{e}");
    }
}

/// How far into a programme `now` is, 0 to 1.
fn elapsed(p: &Programme, now: i64) -> f32 {
    ((now - p.start) as f32 / (p.end - p.start).max(1) as f32).clamp(0.0, 1.0)
}

/// Decode `path` on a thread, made to fit `size` (logical pixels at the
/// stage's scale), then `done` on the UI thread.
fn decode(
    path: String,
    size: (f32, f32),
    cover: bool,
    done: impl FnOnce(&mut Tv, String, Option<slint::Image>) + Send + 'static,
) {
    let load = move || {
        let img = tvos_picture::open(std::path::Path::new(&path))
            .map_err(|e| log::warn!("{path}: {e}"))
            .ok()
            .map(|i| {
                let i = i.into_rgba8();
                let px = tvos_picture::px(size, 1.0);
                let i = if cover {
                    tvos_picture::cover_rgba(&i, px)
                } else {
                    let s = tvos_picture::contain_size((i.width(), i.height()), px, true);
                    tvos_picture::resize_rgba(&i, s)
                };
                tvos_picture::rgba_buffer(&i)
            });
        (path, img)
    };
    if tvos_app::headless() {
        // Screenshots don't wait for a thread.
        let (path, img) = load();
        TV.with(|s| {
            if let Some(tv) = s.borrow_mut().as_mut() {
                done(tv, path, img.map(tvos_picture::rgba_image));
            }
        });
        return;
    }
    std::thread::Builder::new()
        .name("picture".into())
        .spawn(move || {
            let (path, img) = load();
            later(move |tv| done(tv, path, img.map(tvos_picture::rgba_image)));
        })
        .ok();
}

impl Tv {
    fn now(&self) -> i64 {
        self.fixed_now.unwrap_or_else(time::now)
    }

    fn event(&mut self, e: Event) {
        match e {
            Event::Open(uri) => {
                if !self.refresh_asked {
                    self.refresh_asked = true;
                    self.app.system(SystemRequest::RefreshLive);
                }
                if let Some(c) = uri.as_deref().and_then(tvos_live::parse_uri) {
                    // A channel (Home's On now row): it plays, the guide
                    // behind it on that channel.
                    self.set_filter(0);
                    self.focus_channel(&c);
                    self.watch(c);
                }
            }
            Event::Action { action, .. } => self.action(action),
            Event::Preferences(p) => {
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_reduce_motion(p.reduce_motion);
                }
            }
            Event::System(SystemEvent::Apps { apps }) => {
                let providers: Vec<(String, String)> = apps
                    .into_iter()
                    .filter(|a| a.live_tv && a.error.is_none())
                    .map(|a| (a.id, a.name))
                    .collect();
                if !self.apps_known || providers != self.providers {
                    self.apps_known = true;
                    self.providers = providers;
                    self.reload();
                }
            }
            Event::System(SystemEvent::LiveTv {
                revision,
                refreshing,
            }) => {
                self.refreshing = refreshing;
                if revision != self.revision {
                    self.revision = revision;
                    self.reload();
                }
            }
            // Back from watching: on the channel watched last.
            Event::PlaybackEnded(r) => {
                if let Some(c) = tvos_live::parse_uri(&r.url) {
                    self.reload();
                    self.focus_channel(&c);
                }
            }
            Event::System(_)
            | Event::Visible(_)
            | Event::PlaybackProgress(_)
            | Event::TextEntered { .. }
            | Event::Audio(_)
            | Event::ResolveChannel { .. }
            | Event::RefreshLineup { .. }
            | Event::Stop => {}
        }
    }

    /// Read what the providers published again.
    fn reload(&mut self) {
        let ids: Vec<String> = if self.apps_known {
            self.providers.iter().map(|(id, _)| id.clone()).collect()
        } else {
            self.store.providers()
        };
        // Focus stays on its channel in the guide (an update came).
        let focused = (self.zone == Zone::Guide)
            .then(|| self.focused_channel().map(|c| c.r.clone()))
            .flatten();
        self.channels.clear();
        for p in &ids {
            if let Some(l) = self.store.lineup(p) {
                self.channels.extend(l.channels.into_iter().map(|ch| Chan {
                    r: ChannelRef {
                        provider: p.clone(),
                        channel: ch.id.clone(),
                    },
                    ch,
                }));
            }
        }
        let viewer = self.store.viewer();
        self.favourites = viewer.favourites;
        self.recent = viewer.recent.into_iter().map(|w| w.channel).collect();
        self.guides.clear();
        // The filters: everything, the favourites, each provider (when
        // there are several), each kind of channel.
        let current = self.filters.get(self.filter).map(|f| f.0.clone());
        let mut filters = vec![(Filter::All, "All channels".to_string())];
        if !self.favourites.is_empty() {
            filters.push((Filter::Favourites, "Favourites".into()));
        }
        let with_channels: Vec<&String> = ids
            .iter()
            .filter(|p| self.channels.iter().any(|c| c.r.provider == **p))
            .collect();
        if with_channels.len() > 1 {
            for p in with_channels {
                let name = self
                    .providers
                    .iter()
                    .find(|(id, _)| id == p)
                    .map_or(p.clone(), |(_, n)| n.clone());
                filters.push((Filter::Provider(p.clone()), name));
            }
        }
        let mut groups: Vec<String> = Vec::new();
        for c in &self.channels {
            for g in &c.ch.groups {
                if !groups.iter().any(|x| x.eq_ignore_ascii_case(g)) {
                    groups.push(g.clone());
                }
            }
        }
        filters.extend(
            groups
                .into_iter()
                .take(12)
                .map(|g| (Filter::Group(g.clone()), g)),
        );
        if self.channels.is_empty() {
            filters.clear();
        }
        self.filters = filters;
        self.filter = current
            .and_then(|f| self.filters.iter().position(|x| x.0 == f))
            .unwrap_or(0);
        self.refilter();
        if let Some(c) = focused {
            self.focus_channel(&c);
        }
    }

    /// The channels the filter keeps, and the On now row.
    fn refilter(&mut self) {
        let f = self.filters.get(self.filter).map(|f| f.0.clone());
        self.list = (0..self.channels.len())
            .filter(|&i| {
                let c = &self.channels[i];
                match &f {
                    None | Some(Filter::All) => true,
                    Some(Filter::Favourites) => self.favourites.contains(&c.r),
                    Some(Filter::Provider(p)) => c.r.provider == *p,
                    Some(Filter::Group(g)) => c.ch.groups.iter().any(|x| x.eq_ignore_ascii_case(g)),
                }
            })
            .collect();
        // On now: the channels watched last first, then the others.
        let mut on_now: Vec<usize> = self
            .recent
            .iter()
            .filter_map(|r| {
                self.list
                    .iter()
                    .copied()
                    .find(|&i| self.channels[i].r == *r)
            })
            .collect();
        for &i in &self.list {
            if on_now.len() >= ON_NOW {
                break;
            }
            if !on_now.contains(&i) {
                on_now.push(i);
            }
        }
        on_now.truncate(ON_NOW);
        self.on_now = on_now;
        self.clamp();
    }

    fn set_filter(&mut self, i: usize) {
        if i != self.filter && i < self.filters.len() {
            self.filter = i;
            self.row = 0;
            self.top = 0;
            self.card = 0;
            self.refilter();
        }
    }

    fn clamp(&mut self) {
        self.card = self.card.min(self.on_now.len().saturating_sub(1));
        self.row = self.row.min(self.list.len().saturating_sub(1));
        if self.zone == Zone::OnNow && self.on_now.is_empty() {
            self.zone = Zone::Chips;
        }
        if self.zone == Zone::Guide && self.list.is_empty() {
            self.zone = Zone::Chips;
        }
        let now = self.now();
        if self.window < guide::floor_slot(now) {
            self.window = guide::floor_slot(now);
        }
        if let Focus::At(t) = self.focus {
            if t < now {
                self.focus = Focus::At(now);
            }
        }
        if self.row < self.top {
            self.top = self.row;
        } else if self.row >= self.top + ROWS - 1 {
            self.top = self.row + 2 - ROWS;
        }
    }

    fn guide(&mut self, r: &ChannelRef) -> Rc<Vec<Programme>> {
        if let Some(g) = self.guides.get(r) {
            return g.clone();
        }
        let g = Rc::new(self.store.guide(r));
        self.guides.insert(r.clone(), g.clone());
        g
    }

    fn focused_channel(&self) -> Option<&Chan> {
        match self.zone {
            Zone::OnNow => self.on_now.get(self.card).map(|&i| &self.channels[i]),
            _ => self.list.get(self.row).map(|&i| &self.channels[i]),
        }
    }

    /// Focus channel `c` in the guide, if the filter keeps it.
    fn focus_channel(&mut self, c: &ChannelRef) {
        if let Some(k) = self.list.iter().position(|&i| self.channels[i].r == *c) {
            self.zone = Zone::Guide;
            self.row = k;
            self.focus = Focus::At(self.now());
            self.window = guide::floor_slot(self.now());
            self.clamp();
        }
    }

    /// The focused row's blocks.
    fn row_blocks(&mut self, row: usize) -> Vec<guide::Block> {
        let Some(&i) = self.list.get(row) else {
            return vec![];
        };
        let r = self.channels[i].r.clone();
        let g = self.guide(&r);
        guide::blocks(&g, self.now())
    }

    fn action(&mut self, action: Action) {
        let now = self.now();
        match (self.zone, action) {
            (_, Action::Back) if self.zone != Zone::Chips => {
                self.zone = Zone::Chips;
            }
            (Zone::Chips, Action::Back) => self.app.close(),
            (Zone::Chips, Action::Left | Action::Right) => {
                let d = if action == Action::Left { -1 } else { 1 };
                if let Some(i) = tvos_app::step(self.filter, self.filters.len(), d) {
                    self.set_filter(i);
                }
            }
            (Zone::Chips, Action::Down) if !self.on_now.is_empty() => self.zone = Zone::OnNow,
            (Zone::Chips, Action::Down) if !self.list.is_empty() => self.zone = Zone::Guide,
            (Zone::Chips, Action::Ok) if self.channels.is_empty() => {
                if self.providers.iter().any(|(id, _)| id == IPTV) {
                    self.app.system(SystemRequest::OpenApp { id: IPTV.into() });
                }
            }
            (Zone::OnNow, Action::Left | Action::Right) => {
                let d = if action == Action::Left { -1 } else { 1 };
                if let Some(i) = tvos_app::step(self.card, self.on_now.len(), d) {
                    self.card = i;
                }
            }
            (Zone::OnNow, Action::Up) => self.zone = Zone::Chips,
            (Zone::OnNow, Action::Down) if !self.list.is_empty() => {
                // The guide, on the card's channel if it is near the top.
                self.zone = Zone::Guide;
                self.focus = Focus::At(now);
                self.window = guide::floor_slot(now);
            }
            (Zone::OnNow, Action::Ok) => {
                if let Some(c) = self.focused_channel().map(|c| c.r.clone()) {
                    self.watch(c);
                }
            }
            (Zone::Guide, Action::Up | Action::Down) => {
                let d = if action == Action::Up { -1 } else { 1 };
                let blocks = self.row_blocks(self.row);
                match tvos_app::step(self.row, self.list.len(), d) {
                    Some(i) => {
                        self.focus = guide::anchor(&blocks, self.focus, self.window, now);
                        self.row = i;
                    }
                    None if d < 0 => {
                        self.zone = if self.on_now.is_empty() {
                            Zone::Chips
                        } else {
                            Zone::OnNow
                        };
                    }
                    None => {}
                }
            }
            (Zone::Guide, Action::Left | Action::Right) => {
                let d = if action == Action::Left { -1 } else { 1 };
                let blocks = self.row_blocks(self.row);
                if let Some(f) = guide::step(&blocks, self.focus, d, now) {
                    self.focus = f;
                    if let Focus::At(t) = f {
                        let b = blocks[guide::at(&blocks, t)];
                        self.window = guide::follow(self.window, b.start.max(now), now);
                    } else {
                        self.window = guide::floor_slot(now);
                    }
                }
            }
            (Zone::Guide, Action::Ok) => self.guide_ok(),
            (_, Action::ChannelUp | Action::ChannelDown) if self.zone == Zone::Guide => {
                // A page of channels.
                let d = ROWS - 2;
                self.row = if action == Action::ChannelUp {
                    self.row.saturating_sub(d)
                } else {
                    (self.row + d).min(self.list.len().saturating_sub(1))
                };
            }
            _ => {}
        }
        self.clamp();
    }

    /// OK in the guide: on a channel, it becomes a favourite or stops
    /// being one; on what is on now, it plays; later, it says when.
    fn guide_ok(&mut self) {
        let now = self.now();
        let Some(c) = self
            .focused_channel()
            .map(|c| (c.r.clone(), c.ch.name.clone()))
        else {
            return;
        };
        match self.focus {
            Focus::Channel => {
                let on = !self.favourites.contains(&c.0);
                self.app.system(SystemRequest::SetFavourite {
                    channel: c.0.clone(),
                    favourite: on,
                });
                // As the shell will say.
                if on {
                    self.favourites.push(c.0);
                    self.app
                        .flash(format!("{} is a favourite", c.1), Tone::Success);
                } else {
                    self.favourites.retain(|f| *f != c.0);
                    self.app
                        .flash(format!("{} isn't a favourite any more", c.1), Tone::Info);
                }
            }
            Focus::At(t) => {
                let blocks = self.row_blocks(self.row);
                let b = blocks[guide::at(&blocks, t)];
                if b.start <= now {
                    self.watch(c.0);
                } else {
                    self.app.flash(
                        format!("On at {} · {}", time::hm(b.start), time::day(b.start, now)),
                        Tone::Info,
                    );
                }
            }
        }
    }

    /// Play `c`, zapping through the channels the filter keeps.
    fn watch(&mut self, c: ChannelRef) {
        let zap: Vec<ChannelRef> = self
            .list
            .iter()
            .map(|&i| self.channels[i].r.clone())
            .collect();
        self.app.system(SystemRequest::Watch { channel: c, zap });
    }

    /// The minute changed: what is on moves.
    fn clock(&mut self) {
        let now = self.now();
        if self.window < guide::floor_slot(now) && self.zone != Zone::Guide {
            self.window = guide::floor_slot(now);
        }
        self.clamp();
    }

    fn logo(&mut self, path: &Option<String>) -> Option<slint::Image> {
        let path = path.as_ref()?;
        if let Some(l) = self.logos.get(path) {
            return l.clone();
        }
        self.logos.insert(path.clone(), None);
        decode(path.clone(), LOGO, false, |tv, p, img| {
            tv.logos.insert(p, img);
        });
        self.logos.get(path).cloned().flatten()
    }

    fn picture(&mut self, path: &Option<String>) -> Option<slint::Image> {
        let path = path.as_ref()?;
        if let Some(l) = self.pictures.get(path) {
            return l.clone();
        }
        self.pictures.insert(path.clone(), None);
        decode(path.clone(), CARD, true, |tv, p, img| {
            tv.pictures.insert(p, img);
        });
        self.pictures.get(path).cloned().flatten()
    }

    /// The channel to preview: the one the top describes.
    fn preview_wanted(&self) -> Option<ChannelRef> {
        if self.channels.is_empty() {
            return None;
        }
        self.focused_channel().map(|c| c.r.clone())
    }

    /// Ask for the preview of the focused channel once focus rests on it.
    fn follow_preview(&mut self) {
        let want = self.preview_wanted();
        if want == self.preview_sent {
            self.preview_timer.stop();
            return;
        }
        self.preview_timer
            .start(slint::TimerMode::SingleShot, PREVIEW_AFTER, || {
                with(|t| {
                    let want = t.preview_wanted();
                    if want != t.preview_sent {
                        t.app.system(SystemRequest::Preview {
                            channel: want.clone(),
                            rect: PREVIEW,
                        });
                        t.preview_sent = want;
                    }
                })
            });
    }

    /// Push the state to the window.
    fn sync(&mut self) {
        self.follow_preview();
        let Some(ui) = self.ui.upgrade() else { return };
        let now = self.now();
        let icons = ui.global::<Icons>();
        update_model(
            &self.m_filters,
            self.filters
                .iter()
                .map(|(f, label)| FilterChip {
                    label: label.as_str().into(),
                    icon: match f {
                        Filter::Favourites => icons.get_star(),
                        _ => SharedString::new(),
                    },
                })
                .collect(),
        );
        ui.set_filter(self.filter as i32);
        ui.set_zone(match self.zone {
            Zone::Chips => 0,
            Zone::OnNow => 1,
            Zone::Guide => 2,
        });
        ui.set_card(self.card as i32);
        ui.set_clock(time::hm(now).into());
        ui.set_refreshing(!self.refreshing.is_empty());

        // On now.
        let mut cards = Vec::new();
        for k in 0..self.on_now.len() {
            let i = self.on_now[k];
            let (r, ch) = (self.channels[i].r.clone(), self.channels[i].ch.clone());
            let g = self.guide(&r);
            let (p, _) = tvos_live::now_next(&g, now);
            let p = p.cloned();
            let logo = self.logo(&ch.logo);
            let picture = self.picture(&p.as_ref().and_then(|p| p.image.clone()));
            cards.push(NowCard {
                title: p
                    .as_ref()
                    .map_or(ch.name.as_str(), |p| p.title.as_str())
                    .into(),
                channel: ch.name.as_str().into(),
                left: p
                    .as_ref()
                    .map(|p| time::left(p.end - now))
                    .unwrap_or_default()
                    .into(),
                progress: p.as_ref().map_or(-1.0, |p| elapsed(p, now)),
                has_picture: picture.is_some(),
                picture: picture.unwrap_or_default(),
                has_logo: logo.is_some(),
                logo: logo.unwrap_or_default(),
            });
        }
        update_model(&self.m_cards, cards);

        // The time line.
        let ticks: Vec<Tick> = (0..guide::WINDOW / guide::SLOT)
            .map(|k| {
                let t = self.window + k * guide::SLOT;
                Tick {
                    x: k as f32 * guide::SLOT as f32 / guide::WINDOW as f32,
                    label: if k == 0 {
                        format!("{} · {}", time::day(t, now), time::hm(t))
                    } else {
                        time::hm(t)
                    }
                    .into(),
                }
            })
            .collect();
        update_model(&self.m_ticks, ticks);
        ui.set_now_x(((now - self.window) as f32 / guide::WINDOW as f32).clamp(0.0, 1.0));

        // The guide's rows on screen.
        let mut rows = Vec::new();
        let focus_blocks = self.row_blocks(self.row);
        let focused_block = match self.focus {
            Focus::At(t) if !focus_blocks.is_empty() => {
                Some(focus_blocks[guide::at(&focus_blocks, t)])
            }
            _ => None,
        };
        for row in self.top..(self.top + ROWS).min(self.list.len()) {
            let i = self.list[row];
            let (r, ch) = (self.channels[i].r.clone(), self.channels[i].ch.clone());
            let g = self.guide(&r);
            let blocks = guide::blocks(&g, now);
            let here = self.zone == Zone::Guide && row == self.row;
            let cells: Vec<Cell> = blocks
                .iter()
                .filter_map(|b| {
                    let (x0, x1) = guide::span(b, self.window)?;
                    let p = b.programme.map(|k| &g[k]);
                    Some(Cell {
                        x: x0,
                        w: x1 - x0,
                        title: p.map_or("No information", |p| p.title.as_str()).into(),
                        time: p
                            .map(|p| time::span(p.start, p.end))
                            .unwrap_or_default()
                            .into(),
                        focused: here && Some(*b) == focused_block && self.focus != Focus::Channel,
                        on: b.start <= now && p.is_some(),
                        gap: p.is_none(),
                    })
                })
                .collect();
            let logo = self.logo(&ch.logo);
            rows.push(GuideRow {
                number: ch.number.as_str().into(),
                name: ch.name.as_str().into(),
                has_logo: logo.is_some(),
                logo: logo.unwrap_or_default(),
                favourite: self.favourites.contains(&r),
                channel_focused: here && self.focus == Focus::Channel,
                cells: ModelRc::new(VecModel::from(cells)),
            });
        }
        update_model(&self.m_rows, rows);
        ui.set_row_index((self.row as i32) - (self.top as i32));
        ui.set_first_row(self.top as i32);
        ui.set_channel_count(self.list.len() as i32);

        // The top: what is focused.
        self.sync_hero(&ui, focused_block);
        let (empty, empty_text, empty_action) = if !self.channels.is_empty() {
            (false, String::new(), String::new())
        } else if !self.refreshing.is_empty() {
            (
                true,
                "Your channel apps are publishing their channels…".to_string(),
                String::new(),
            )
        } else if self.providers.iter().any(|(id, _)| id == IPTV) {
            (
                true,
                "No channels yet. Add a playlist of channels in IPTV, or install a channel app from the App Store.".into(),
                "Open IPTV".into(),
            )
        } else {
            (
                true,
                "No channels yet. Install a channel app from the App Store.".into(),
                String::new(),
            )
        };
        ui.set_empty(empty);
        ui.set_empty_text(empty_text.into());
        ui.set_empty_action(empty_action.into());
        ui.set_list_empty(self.list.is_empty() && !self.channels.is_empty());
    }

    /// The focused programme (or channel) at the top.
    fn sync_hero(&mut self, ui: &TvWindow, block: Option<guide::Block>) {
        let now = self.now();
        let Some((r, ch)) = self
            .focused_channel()
            .map(|c| (c.r.clone(), c.ch.clone()))
            .filter(|_| {
                self.zone != Zone::Chips || !self.on_now.is_empty() || !self.list.is_empty()
            })
        else {
            ui.set_hero_shown(false);
            return;
        };
        let g = self.guide(&r);
        let p = match (self.zone, block) {
            (Zone::Guide, Some(b)) => b.programme.map(|k| g[k].clone()),
            (Zone::Guide, None) => None,
            _ => tvos_live::now_next(&g, now).0.cloned(),
        };
        let on_channel = self.zone == Zone::Guide && self.focus == Focus::Channel;
        let favourite = self.favourites.contains(&r);
        let logo = self.logo(&ch.logo);
        ui.set_hero_shown(true);
        ui.set_hero_number(ch.number.as_str().into());
        ui.set_hero_channel(ch.name.as_str().into());
        ui.set_hero_has_logo(logo.is_some());
        ui.set_hero_logo(logo.unwrap_or_default());
        ui.set_hero_favourite(favourite);
        match &p {
            Some(p) if !on_channel => {
                let live = p.start <= now;
                ui.set_hero_live(live);
                ui.set_hero_title(p.title.as_str().into());
                let mut sub = Vec::new();
                if !p.episode.is_empty() {
                    sub.push(p.episode.clone());
                }
                if !p.subtitle.is_empty() {
                    sub.push(p.subtitle.clone());
                }
                ui.set_hero_subtitle(sub.join(" · ").into());
                let mut meta = vec![if live {
                    format!(
                        "{} · {}",
                        time::span(p.start, p.end),
                        time::left(p.end - now)
                    )
                } else {
                    format!(
                        "{} · {}",
                        time::day(p.start, now),
                        time::span(p.start, p.end)
                    )
                }];
                if !p.categories.is_empty() {
                    meta.push(
                        p.categories
                            .iter()
                            .take(3)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", "),
                    );
                }
                if !p.rating.is_empty() {
                    meta.push(p.rating.clone());
                }
                ui.set_hero_meta(meta.join("  ·  ").into());
                ui.set_hero_description(p.description.as_str().into());
                ui.set_hero_progress(if live { elapsed(p, now) } else { -1.0 });
                ui.set_hero_hint(if live { "OK  Watch" } else { "" }.into());
            }
            _ => {
                ui.set_hero_live(false);
                ui.set_hero_title(ch.name.as_str().into());
                ui.set_hero_subtitle(SharedString::new());
                let provider = self
                    .providers
                    .iter()
                    .find(|(id, _)| *id == r.provider)
                    .map_or(r.provider.clone(), |(_, n)| n.clone());
                let mut meta = vec![format!("From {provider}")];
                if !ch.groups.is_empty() {
                    meta.push(ch.groups.join(", "));
                }
                ui.set_hero_meta(meta.join("  ·  ").into());
                ui.set_hero_description(
                    if p.is_none() && !on_channel {
                        "No programme information for this channel."
                    } else {
                        ""
                    }
                    .into(),
                );
                ui.set_hero_progress(-1.0);
                ui.set_hero_hint(
                    if on_channel {
                        if favourite {
                            "OK  Remove from favourites"
                        } else {
                            "OK  Add to favourites"
                        }
                    } else {
                        "OK  Watch"
                    }
                    .into(),
                );
            }
        }
    }

    /// Channels and a guide for screenshots and tests: written to this
    /// run's data folder, read from there as from the shell's.
    fn demo(&mut self) {
        use tvos_app::{ChannelSource, LiveStream};
        let dir = self.app.data_dir().join("live-demo");
        let _ = std::fs::remove_dir_all(&dir);
        let store = tvos_live::Store::new(&dir);
        let now = self.now();
        let base = guide::floor_slot(now) - guide::SLOT;
        let names = [
            ("1", "Northwind One", "General"),
            ("2", "Harbour News", "News"),
            ("3", "Copper Sport", "Sports"),
            ("4", "Atlas Cinema", "Films"),
            ("5", "Little Owls", "Kids"),
            ("6", "Meridian Docs", "Documentary"),
            ("7", "Riverside Music", "Music"),
            ("8", "Harbour News 24", "News"),
            ("9", "Studio Nine", "General"),
        ];
        let shows = [
            [
                "Morning Coast",
                "The Long Table",
                "Weather",
                "Open Roads",
                "Quiz Night",
                "The Late Hour",
            ],
            [
                "News at Six",
                "World Desk",
                "Markets",
                "The Briefing",
                "News at Nine",
                "Night Edition",
            ],
            [
                "Match Day Live",
                "Goals Review",
                "Track & Field",
                "Cycling: Stage 12",
                "Fight Night",
                "Highlights",
            ],
            [
                "Arrival at Dawn",
                "Copper Coast",
                "The Quiet Year",
                "Night Train",
                "Paper Moon",
                "Harbour Lights",
            ],
            [
                "Owl Tales",
                "Paint Club",
                "Space Pups",
                "Story Time",
                "Little Builders",
                "Good Night",
            ],
            [
                "Deep Blue",
                "Mountains",
                "The Bridge Builders",
                "Wild Islands",
                "Old Cities",
                "Night Skies",
            ],
            [
                "Top 40",
                "Studio Live",
                "Jazz Hour",
                "Classics",
                "Hits Non-Stop",
                "Night Mix",
            ],
            [
                "Live Desk",
                "Headlines",
                "The Interview",
                "Live Desk",
                "Headlines",
                "Night Desk",
            ],
            [
                "Cook Along",
                "The Garden",
                "Home Fix",
                "Game Show",
                "Comedy Club",
                "Late Film",
            ],
        ];
        let channels: Vec<LiveChannel> = names
            .iter()
            .map(|(n, name, group)| LiveChannel {
                id: name.to_lowercase().replace(' ', "-"),
                number: (*n).into(),
                name: (*name).into(),
                logo: None,
                groups: vec![(*group).into()],
                source: ChannelSource::Stream(LiveStream {
                    url: format!("http://demo.invalid/{n}.ts"),
                    headers: vec![],
                }),
            })
            .collect();
        let _ = store.publish_lineup("tvos.iptv", channels.clone(), now);
        for (c, (ch, titles)) in channels.iter().zip(shows.iter()).enumerate() {
            let mut t = base + (c as i64 % 3) * 600;
            let mut programmes = Vec::new();
            let mut k = 0;
            while t < now + 6 * 3600 {
                let len = [45, 30, 60, 90, 25, 50][(k + c) % 6] * 60;
                programmes.push(Programme {
                    start: t,
                    end: t + len,
                    title: titles[k % titles.len()].into(),
                    description: "A programme of the demo guide: what it is about, who is in it, and why it is worth watching tonight.".into(),
                    categories: vec![names[c].2.into()],
                    episode: if k % 2 == 0 { format!("S{} E{}", 1 + c % 3, 1 + k) } else { String::new() },
                    ..Default::default()
                });
                t += len;
                k += 1;
            }
            let _ = store.publish_guide("tvos.iptv", &ch.id, programmes, now);
        }
        let fav = ChannelRef {
            provider: "tvos.iptv".into(),
            channel: "harbour-news".into(),
        };
        let _ = store.set_favourite(&fav, true);
        let _ = store.watched(
            &ChannelRef {
                provider: "tvos.iptv".into(),
                channel: "copper-sport".into(),
            },
            now,
        );
        self.store = store;
        self.providers = vec![("tvos.iptv".into(), "IPTV".into())];
        self.apps_known = true;
        self.reload();
    }
}
