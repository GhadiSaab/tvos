//! The apps on Home, as the viewer arranged them (decision 0023): holding
//! OK on an app tile opens its options; on Home it can be moved along the
//! row or taken off it (it stays in All apps), and All apps puts it back.

use super::*;

/// How long OK is held on an app tile before its options open. A shorter
/// press opens the app, when OK is released.
pub(super) const HOLD: Duration = Duration::from_millis(500);

/// How long Home is held before quick settings open (decision 0025). A
/// shorter press goes Home, when Home is released.
pub(super) const HOME_HOLD: Duration = Duration::from_millis(500);

/// A tile being moved: Home's row as it was before, to go back to.
pub(super) struct Moving {
    pub(super) before: Vec<String>,
}

impl Shell {
    /// Home's row from the apps, the viewer's order and the apps hidden
    /// from Home; the window's tiles from it.
    pub(super) fn home_changed(&mut self) {
        if self.home_move.is_some() {
            return; // being arranged: the row is the viewer's until OK or Back
        }
        let all: Vec<&str> = self
            .apps
            .registry
            .apps
            .iter()
            .map(|a| a.manifest.id.as_str())
            .collect();
        let s = self.store.get();
        let ids = crate::apps::home_list(&all, &s.home_order, &s.home_hidden);
        if ids != self.home_ids {
            self.home_ids = ids;
            self.home_tiles();
            self.home_rows_changed();
        }
    }

    /// Put Home's tiles in the window.
    pub(super) fn home_tiles(&self) {
        let tiles: Vec<AppEntry> = self
            .home_ids
            .iter()
            .filter_map(|id| {
                self.apps
                    .tiles
                    .iter()
                    .find(|(t, _)| t == id)
                    .map(|(_, e)| e.clone())
            })
            .collect();
        self.m_home_apps.set_vec(tiles);
    }

    /// The app tile OK is pressed on, if it is one where holding OK opens
    /// its options: (its id, on Home or in All apps).
    fn hold_target(&self) -> Option<(String, bool)> {
        let n = &self.nav;
        if n.dialog.is_some() || n.quick_open || self.asleep || n.home_moving {
            return None;
        }
        match n.screen {
            Screen::Home if n.home_zone == HomeZone::Apps => {
                self.home_ids.get(n.home_app).map(|id| (id.clone(), true))
            }
            Screen::AllApps => self
                .apps
                .registry
                .apps
                .get(n.all_apps)
                .map(|a| (a.manifest.id.clone(), false)),
            _ => None,
        }
    }

    /// OK went down: on an app tile it waits (its release opens the app,
    /// holding it opens its options). Whether it was taken.
    pub(super) fn ok_pressed(&mut self) -> bool {
        if self.hold_target().is_none() {
            return false;
        }
        self.ok_held_since = Some(Instant::now());
        self.arm_tick();
        true
    }

    /// OK went up: a short press opens the app it was pressed on.
    pub(super) fn ok_released(&mut self) {
        if self.ok_held_since.take().is_some() {
            self.action(Action::Ok);
        }
    }

    /// Held long enough: the tile's options (from `tick`).
    pub(super) fn hold_check(&mut self, now: Instant) -> bool {
        match self.ok_held_since {
            Some(t) if now.duration_since(t) >= HOLD => {
                self.ok_held_since = None;
                self.open_app_options();
                true
            }
            _ => false,
        }
    }

    /// When holding OK opens the options.
    pub(super) fn hold_due(&self) -> Option<Instant> {
        self.ok_held_since.map(|t| t + HOLD)
    }

    /// Home went down (from a source that reports its release: evdev, the
    /// desktop window, a script). It waits: released soon it goes Home,
    /// held it opens quick settings. Asleep, the key only wakes the box, as
    /// any key does. Whether it was taken.
    pub(super) fn home_pressed(&mut self) -> bool {
        if self.asleep || self.nav.screen == Screen::Splash {
            return false;
        }
        self.home_held_since = Some(Instant::now());
        self.arm_tick();
        true
    }

    /// Home went up: a short press goes Home.
    pub(super) fn home_released(&mut self) {
        if self.home_held_since.take().is_some() {
            self.action(Action::Home);
        }
    }

    /// Home held long enough: quick settings (from `tick`).
    pub(super) fn home_hold_check(&mut self, now: Instant) -> bool {
        match self.home_held_since {
            Some(t) if now.duration_since(t) >= HOME_HOLD => {
                self.home_held_since = None;
                self.last_input = now;
                self.cache = None;
                self.navigate(|nav, _| nav.home_held());
                true
            }
            _ => false,
        }
    }

    /// OK held on a tile. On Home it is picked up at once (no dialog,
    /// issue #86): Left and Right move it, OK places it, Back puts it back,
    /// Down takes it off Home. In All apps: its options.
    fn open_app_options(&mut self) {
        let Some((id, from_home)) = self.hold_target() else {
            return;
        };
        if from_home {
            self.app_menu = Some(id);
            self.nav.home_moving = true;
            self.app_option(AppChoice::Move);
            self.last_input = Instant::now();
            self.sync();
            return;
        }
        let on_home = self.home_ids.contains(&id);
        self.app_menu = Some(id);
        self.nav.dialog = Some(Dialog {
            kind: DialogKind::AppOptions { from_home, on_home },
            focus: 0,
        });
        self.last_input = Instant::now();
        self.sync();
    }

    pub(super) fn app_options_content(
        &self,
        from_home: bool,
        on_home: bool,
    ) -> (String, String, Vec<DialogOption>) {
        let name = self
            .app_menu
            .as_ref()
            .and_then(|id| self.apps.registry.get(id))
            .map(|a| a.manifest.name.clone())
            .unwrap_or_default();
        let opt = |label: &str| DialogOption {
            label: label.into(),
            danger: false,
        };
        if from_home {
            (
                name,
                "Move it along the row, or take it off Home: it stays in All apps.".into(),
                vec![opt("Move"), opt("Remove from Home"), opt("Cancel")],
            )
        } else if on_home {
            (
                name,
                "It stays here, in All apps.".into(),
                vec![opt("Remove from Home"), opt("Cancel")],
            )
        } else {
            (
                name,
                "Back on Home, at the end of the row.".into(),
                vec![opt("Add to Home"), opt("Cancel")],
            )
        }
    }

    /// An option picked in a tile's options.
    pub(super) fn app_option(&mut self, choice: AppChoice) {
        let Some(id) = self.app_menu.take() else {
            return;
        };
        match choice {
            AppChoice::Move => {
                self.home_move = Some(Moving {
                    before: self.home_ids.clone(),
                })
            }
            AppChoice::ToggleHome => {
                let name = self
                    .apps
                    .registry
                    .get(&id)
                    .map(|a| a.manifest.name.clone())
                    .unwrap_or_default();
                let removing = self.home_ids.contains(&id);
                let row = self.home_ids.clone();
                let saved = self.store.update(move |s| {
                    if removing {
                        if !s.home_hidden.contains(&id) {
                            s.home_hidden.push(id.clone());
                        }
                        s.home_order.retain(|x| *x != id);
                    } else {
                        // At the end of the row as it is now.
                        s.home_hidden.retain(|x| *x != id);
                        s.home_order = row
                            .iter()
                            .filter(|x| **x != id)
                            .cloned()
                            .chain(std::iter::once(id.clone()))
                            .collect();
                    }
                });
                match saved {
                    Ok(()) if removing => self.flash(
                        format!("{name} removed from Home. It's still in All apps."),
                        0,
                    ),
                    Ok(()) => self.flash(format!("{name} added to Home"), 0),
                    Err(e) => self.save_failed(e),
                }
                self.home_changed();
            }
        }
    }

    /// The moving tile went one place along (nav already moved focus).
    pub(super) fn move_app(&mut self, d: i32) {
        let to = self.nav.home_app;
        let from = (to as i64 - d as i64) as usize;
        if from < self.home_ids.len() && to < self.home_ids.len() {
            self.home_ids.swap(from, to);
            self.home_tiles();
        }
    }

    /// Down while moving: the row as it was, without the tile.
    pub(super) fn move_remove(&mut self) {
        let id = self.home_ids.get(self.nav.home_app).cloned();
        self.move_done(false);
        if let Some(id) = id {
            self.app_menu = Some(id);
            self.app_option(AppChoice::ToggleHome);
            self.nav.home_app = self.nav.home_app.min(self.home_ids.len().saturating_sub(1));
        }
    }

    /// Moving ends: keep the row (and save it), or put it back.
    pub(super) fn move_done(&mut self, keep: bool) {
        let Some(m) = self.home_move.take() else {
            return;
        };
        if keep {
            if self.home_ids != m.before {
                let row = self.home_ids.clone();
                if let Err(e) = self.store.update(move |s| s.home_order = row.clone()) {
                    self.save_failed(e);
                }
                self.home_rows_changed();
            }
        } else {
            let moved = self.home_ids.get(self.nav.home_app).cloned();
            self.home_ids = m.before;
            self.nav.home_app = moved
                .and_then(|id| self.home_ids.iter().position(|x| *x == id))
                .unwrap_or(0);
            self.home_tiles();
        }
    }
}
