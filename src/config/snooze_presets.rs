//! snooze.toml: the local hours the Snooze menu's weekly presets stand for.
//!
//! The presets themselves are fixed (later today, tomorrow morning and
//! afternoon, the weekend, Monday); only their times are a preference, and
//! the menu labels are built from them, so changing a time changes the label.
//! A missing or unreadable file gives the times Hylki has always offered.

use serde::{Deserialize, Serialize};

use super::{config_file, read_toml};

/// The hours (0-23, local time) behind the Snooze menu's presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SnoozePresets {
    /// The hour "Later today" means; it is offered while that hour is still
    /// ahead.
    pub(crate) later_today_hour: u32,
    /// The hour "Tomorrow morning" means.
    pub(crate) tomorrow_morning_hour: u32,
    /// The hour "Tomorrow afternoon" means.
    pub(crate) tomorrow_afternoon_hour: u32,
    /// The hour of the weekend preset (Saturday morning).
    pub(crate) weekend_hour: u32,
    /// The hour of the Monday-morning preset.
    pub(crate) monday_hour: u32,
}

impl Default for SnoozePresets {
    fn default() -> Self {
        SnoozePresets {
            later_today_hour: 18,
            tomorrow_morning_hour: 8,
            tomorrow_afternoon_hour: 13,
            weekend_hour: 8,
            monday_hour: 8,
        }
    }
}

impl SnoozePresets {
    /// Keep every hour a real hour, so a hand-edited 24 cannot make a preset
    /// resolve to some later day.
    fn clamped(self) -> Self {
        SnoozePresets {
            later_today_hour: self.later_today_hour.min(23),
            tomorrow_morning_hour: self.tomorrow_morning_hour.min(23),
            tomorrow_afternoon_hour: self.tomorrow_afternoon_hour.min(23),
            weekend_hour: self.weekend_hour.min(23),
            monday_hour: self.monday_hour.min(23),
        }
    }
}

fn presets_path() -> Option<std::path::PathBuf> {
    config_file("snooze.toml")
}

/// The preset times, with the defaults when there is no file.
pub(crate) fn load() -> SnoozePresets {
    read_toml::<SnoozePresets>(presets_path())
        .unwrap_or_default()
        .clamped()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_the_times_the_menu_has_always_offered() {
        let d = SnoozePresets::default();
        assert_eq!(
            (
                d.later_today_hour,
                d.tomorrow_morning_hour,
                d.tomorrow_afternoon_hour,
                d.weekend_hour,
                d.monday_hour
            ),
            (18, 8, 13, 8, 8)
        );
    }

    #[test]
    fn missing_fields_fall_back_to_their_default_and_hours_are_clamped() {
        let p: SnoozePresets = toml::from_str(
            "later_today_hour = 19\ntomorrow_morning_hour = 7\ntomorrow_afternoon_hour = 30\n",
        )
        .unwrap();
        assert_eq!(p.later_today_hour, 19);
        assert_eq!(p.tomorrow_morning_hour, 7);
        assert_eq!(p.weekend_hour, 8, "a missing field keeps its default");
        assert_eq!(p.clamped().tomorrow_afternoon_hour, 23);
    }

    #[test]
    fn presets_round_trip() {
        let p = SnoozePresets {
            later_today_hour: 20,
            monday_hour: 9,
            ..SnoozePresets::default()
        };
        let text = toml::to_string(&p).unwrap();
        let back: SnoozePresets = toml::from_str(&text).unwrap();
        assert_eq!(back, p);
    }
}
