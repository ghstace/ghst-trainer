//! God mode's state (v0.5.3): what the toggle asks, and what the title was last given. God mode is off at the start
//! unless `ghst-trainer.ini` says `god_mode = yes`; the first time the player is in the world, that start state is
//! given to the title, so a God mode left on in the game (by the game itself or an earlier session) is cleared.

/// Why God mode is being given to the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The first time the player is in the world: the ini's `god_mode` (off unless set).
    Startup,
    /// The God mode row or its hotkey.
    Toggle,
    /// Kept up while on (a new ped after a death or a character switch).
    KeptUp,
    /// The player changed to another ped while God mode is off: normal damage again, in case the game or an earlier
    /// session left it off.
    NewPed,
}

impl Why {
    pub fn word(self) -> &'static str {
        match self {
            Why::Startup => "startup",
            Why::Toggle => "toggle",
            Why::KeptUp => "kept up",
            Why::NewPed => "new player ped",
        }
    }
}

/// God mode's state: what was asked (the toggle), and what the title was last given for which player ped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GodState {
    /// What the toggle asks and what God mode should be.
    pub wanted: bool,
    /// The ini's `god_mode` has been applied once, when the player was first in the world.
    pub started: bool,
    /// What was last given to the title: the player ped and on or off.
    pub applied: Option<(usize, bool)>,
    /// The title's update God mode was last given at.
    pub kept_at: u64,
}

impl GodState {
    /// The ini is read: `god_mode` (off unless the ini says yes) is what God mode starts as.
    pub fn from_ini(ini_on: bool) -> Self {
        Self {
            wanted: ini_on,
            started: false,
            applied: None,
            kept_at: 0,
        }
    }

    /// The user flipped the toggle.
    pub fn toggle(&mut self, on: bool) {
        self.wanted = on;
    }

    /// What to give the title now for the player ped `ped` (0: no player yet), or `None` if nothing is due.
    pub fn due(&self, ped: usize) -> Option<Why> {
        if ped == 0 {
            return None;
        }
        if !self.started {
            return Some(Why::Startup);
        }
        match self.applied {
            Some((p, on)) if p == ped && on == self.wanted => None,
            Some((p, _)) if p != ped => Some(if self.wanted {
                Why::KeptUp
            } else {
                Why::NewPed
            }),
            _ => Some(Why::Toggle),
        }
    }

    /// The title was given God mode `on` for `ped`.
    pub fn applied(&mut self, ped: usize, on: bool) {
        self.started = true;
        self.applied = Some((ped, on));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_turns_god_mode_off_unless_the_ini_says_on() {
        let off = GodState::from_ini(false);
        assert!(!off.wanted);
        assert_eq!(off.due(0), None, "no player yet: nothing is given");
        assert_eq!(off.due(0x1000), Some(Why::Startup));
        let on = GodState::from_ini(true);
        assert!(on.wanted);
        assert_eq!(on.due(0x1000), Some(Why::Startup));
    }

    #[test]
    fn the_state_machine_gives_the_title_each_change_once() {
        let mut s = GodState::from_ini(false);
        s.applied(0x1000, false);
        assert_eq!(s.due(0x1000), None, "off and given: nothing due");
        s.toggle(true);
        assert_eq!(s.due(0x1000), Some(Why::Toggle));
        s.applied(0x1000, true);
        assert_eq!(s.due(0x1000), None);
        // A new ped while on: kept up.
        assert_eq!(s.due(0x2000), Some(Why::KeptUp));
        s.applied(0x2000, true);
        s.toggle(false);
        assert_eq!(s.due(0x2000), Some(Why::Toggle));
        s.applied(0x2000, false);
        // A new ped while off: normal damage again.
        assert_eq!(s.due(0x3000), Some(Why::NewPed));
        s.applied(0x3000, false);
        assert_eq!(s.due(0x3000), None);
        assert_eq!(s.due(0), None);
    }
}
