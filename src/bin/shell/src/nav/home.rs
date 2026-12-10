//! Home, moving a tile on it, and All apps.

use super::*;

impl Nav {
    pub(super) fn handle_home(&mut self, action: Action, c: &Counts) -> Vec<Effect> {
        use HomeZone::*;
        let moved = vec![Effect::Moved];
        match (self.home_zone, action) {
            (Top, Action::Left | Action::Right) => {
                let d = if action == Action::Left { -1 } else { 1 };
                match step(self.home_top, TOP_COUNT, d) {
                    Some(i) => {
                        self.home_top = i;
                        moved
                    }
                    None => vec![],
                }
            }
            (Top, Action::Down) => {
                self.home_zone = if c.featured > 0 { Featured } else { Apps };
                moved
            }
            (Featured, Action::Left | Action::Right) if c.featured > 1 => {
                vec![Effect::FeaturedStep(if action == Action::Left {
                    -1
                } else {
                    1
                })]
            }
            (Featured, Action::Up) => {
                self.home_zone = Top;
                moved
            }
            (Featured, Action::Down) => {
                self.home_zone = Apps;
                moved
            }
            (Featured, Action::Ok) => vec![Effect::Watch],
            (Top, Action::Ok) => match self.home_top {
                TOP_SETTINGS => vec![Effect::OpenUri("settings:")],
                _ => {
                    self.open_quick();
                    moved
                }
            },
            (Apps, Action::Left | Action::Right) => {
                let d = if action == Action::Left { -1 } else { 1 };
                match step(self.home_app, c.home_apps, d) {
                    Some(i) => {
                        self.home_app = i;
                        moved
                    }
                    None => vec![],
                }
            }
            (Apps, Action::Up) => {
                self.home_zone = if c.featured > 0 { Featured } else { Top };
                moved
            }
            (Apps, Action::Down) if !c.home_rows.is_empty() => {
                self.home_zone = Rows;
                self.home_card = (0, 0);
                moved
            }
            (Rows, Action::Up) if self.home_card.0 == 0 => {
                self.home_zone = Apps;
                moved
            }
            (Rows, Action::Up | Action::Down) => {
                let d = if action == Action::Up { -1 } else { 1 };
                match step(self.home_card.0, c.home_rows.len(), d) {
                    Some(r) => {
                        // The same column, as far as the row goes.
                        self.home_card =
                            (r, self.home_card.1.min(c.home_rows[r].saturating_sub(1)));
                        moved
                    }
                    None => vec![],
                }
            }
            (Rows, Action::Left | Action::Right) => {
                let d = if action == Action::Left { -1 } else { 1 };
                let len = c.home_rows.get(self.home_card.0).copied().unwrap_or(0);
                match step(self.home_card.1, len, d) {
                    Some(i) => {
                        self.home_card.1 = i;
                        moved
                    }
                    None => vec![],
                }
            }
            (Rows, Action::Ok)
                if c.home_rows
                    .get(self.home_card.0)
                    .is_some_and(|&n| self.home_card.1 < n) =>
            {
                vec![Effect::OpenCard {
                    row: self.home_card.0,
                    card: self.home_card.1,
                }]
            }
            (Apps, Action::Ok) => {
                if self.home_app + 1 == c.home_apps {
                    self.open_all_apps();
                    moved
                } else {
                    vec![Effect::LaunchHome(self.home_app)]
                }
            }
            // Back on Home returns focus to the start of the apps row.
            (_, Action::Back) => {
                if self.home_zone == Apps && self.home_app == 0 {
                    vec![]
                } else {
                    self.home_zone = Apps;
                    self.home_app = 0;
                    moved
                }
            }
            _ => vec![],
        }
    }

    /// Moving a tile along Home's row: Left and Right move it (not past the
    /// All apps tile), OK keeps the new place, Back puts it back, Down
    /// takes it off Home.
    pub(super) fn handle_moving(&mut self, action: Action, c: &Counts) -> Vec<Effect> {
        match action {
            Action::Left | Action::Right => {
                let d = if action == Action::Left { -1 } else { 1 };
                match step(self.home_app, c.home_apps.saturating_sub(1), d) {
                    Some(i) => {
                        self.home_app = i;
                        vec![Effect::MoveApp(d)]
                    }
                    None => vec![],
                }
            }
            Action::Ok => {
                self.home_moving = false;
                vec![Effect::MoveDone(true)]
            }
            Action::Back => {
                self.home_moving = false;
                vec![Effect::MoveDone(false)]
            }
            Action::Down => {
                self.home_moving = false;
                vec![Effect::MoveRemove]
            }
            _ => vec![],
        }
    }

    pub(super) fn handle_all_apps(&mut self, action: Action, c: &Counts) -> Vec<Effect> {
        let i = self.all_apps;
        let next = match action {
            Action::Back => {
                self.go_back();
                return vec![Effect::Moved];
            }
            Action::Ok if i < c.all_apps => return vec![Effect::LaunchApp(i)],
            Action::Left if !i.is_multiple_of(ALL_APPS_COLUMNS) => Some(i - 1),
            Action::Right if i % ALL_APPS_COLUMNS < ALL_APPS_COLUMNS - 1 && i + 1 < c.all_apps => {
                Some(i + 1)
            }
            Action::Up => i.checked_sub(ALL_APPS_COLUMNS),
            Action::Down if i + ALL_APPS_COLUMNS < c.all_apps => Some(i + ALL_APPS_COLUMNS),
            // Partial last row: land on its last tile.
            Action::Down if (i / ALL_APPS_COLUMNS + 1) * ALL_APPS_COLUMNS < c.all_apps => {
                Some(c.all_apps - 1)
            }
            _ => None,
        };
        match next {
            Some(n) => {
                self.all_apps = n;
                vec![Effect::Moved]
            }
            None => vec![],
        }
    }
}
