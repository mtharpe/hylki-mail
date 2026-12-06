//! Picking a time later than now, for Send Later (#145) and Snooze (#527):
//! the preset times both menus offer, and the calendar dialog behind
//! "Pick a date and time…".

use adw::prelude::*;

use crate::i18n::{i18n, i18n_f};
use crate::ui::dialog::alert;

/// `days` from today at `hour`:00, local time.
pub(crate) fn preset_time(days: i64, hour: u32) -> i64 {
    preset_time_from(&crate::datefmt::local_now(), days, hour)
}

/// `days` after `now`'s date at `hour`:00 in `now`'s time zone; taking the
/// time rather than reading the clock lets the tests pin the day (#567).
fn preset_time_from(now: &gtk::glib::DateTime, days: i64, hour: u32) -> i64 {
    let day = now.add_days(days as i32).unwrap_or_else(|_| now.clone());
    gtk::glib::DateTime::new(
        &day.timezone(),
        day.year(),
        day.month(),
        day.day_of_month(),
        hour as i32,
        0,
        0.0,
    )
    .map(|d| d.to_unix())
    .unwrap_or_else(|_| now.to_unix())
}

/// How many days ahead the coming `weekday` is (0 = Monday): a week when
/// it is today.
fn days_until(today: u32, weekday: u32) -> i64 {
    let ahead = (7 + weekday as i64 - today as i64) % 7;
    if ahead == 0 {
        7
    } else {
        ahead
    }
}

/// The coming Monday at `hour`:00 local time (a Monday today means next week's).
pub(crate) fn next_monday(hour: u32) -> i64 {
    let today = (crate::datefmt::local_now().day_of_week() - 1) as u32;
    preset_time(days_until(today, 0), hour)
}

/// One preset of a "later" menu: its label and the time it stands for.
pub(crate) struct LaterPreset {
    pub(crate) label: String,
    pub(crate) at: i64,
}

/// The times a snooze is offered (#527), soonest first: this evening while
/// there is time left in the day, tomorrow morning and afternoon, Saturday
/// from Monday to Thursday, and Monday unless that is tomorrow. The hours
/// come from the user's `snooze.toml`, and the labels follow them.
pub(crate) fn snooze_presets() -> Vec<LaterPreset> {
    snooze_presets_at(
        &crate::datefmt::local_now(),
        &crate::config::snooze_presets::load(),
    )
}

fn snooze_presets_at(
    now: &gtk::glib::DateTime,
    presets_hours: &crate::config::SnoozePresets,
) -> Vec<LaterPreset> {
    let today = (now.day_of_week() - 1) as u32;
    let mut presets = Vec::new();
    let later_today = presets_hours.later_today_hour;
    if (now.hour() as u32) < later_today {
        presets.push(LaterPreset {
            label: i18n_f(
                "Later today ({time})",
                &[("time", &crate::datefmt::clock_label(later_today))],
            ),
            at: preset_time_from(now, 0, later_today),
        });
    }
    let morning = presets_hours.tomorrow_morning_hour;
    presets.push(LaterPreset {
        label: i18n_f(
            "Tomorrow morning ({time})",
            &[("time", &crate::datefmt::clock_label(morning))],
        ),
        at: preset_time_from(now, 1, morning),
    });
    let afternoon = presets_hours.tomorrow_afternoon_hour;
    presets.push(LaterPreset {
        label: i18n_f(
            "Tomorrow afternoon ({time})",
            &[("time", &crate::datefmt::clock_label(afternoon))],
        ),
        at: preset_time_from(now, 1, afternoon),
    });
    let weekend = presets_hours.weekend_hour;
    // Friday's tomorrow is Saturday already.
    if today < 4 {
        presets.push(LaterPreset {
            label: i18n_f(
                "Saturday morning ({time})",
                &[("time", &crate::datefmt::clock_label(weekend))],
            ),
            at: preset_time_from(now, days_until(today, 5), weekend),
        });
    }
    let monday = presets_hours.monday_hour;
    // Sunday's tomorrow morning is Monday's.
    if today != 6 {
        presets.push(LaterPreset {
            label: i18n_f(
                "Monday morning ({time})",
                &[("time", &crate::datefmt::clock_label(monday))],
            ),
            at: preset_time_from(now, days_until(today, 0), monday),
        });
    }
    presets
}

/// What a choice in the Snooze menu asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SnoozeChoice {
    /// Until this time.
    Until(i64),
    /// A time from the calendar.
    Pick,
    /// Back now, out of the Snoozed folder.
    Wake,
}

/// The Snooze menu's sections (#527): the presets, the calendar, and, for
/// mail already snoozed, Unsnooze.
pub(crate) fn snooze_menu(
    snoozed: bool,
    choose: impl Fn(SnoozeChoice) + Clone + 'static,
) -> Vec<Vec<crate::ui::context_menu::MenuEntry>> {
    use crate::ui::context_menu::MenuEntry;
    let entry = |label: String, choice: SnoozeChoice| {
        let choose = choose.clone();
        MenuEntry::new(label, move || choose(choice))
    };
    let presets = snooze_presets()
        .into_iter()
        .map(|p| entry(p.label, SnoozeChoice::Until(p.at)))
        .collect();
    let mut sections = vec![
        presets,
        vec![entry(i18n("Pick a date and time…"), SnoozeChoice::Pick)],
    ];
    if snoozed {
        sections.push(vec![
            entry(i18n("Unsnooze"), SnoozeChoice::Wake).icon("mail-inbox-symbolic")
        ]);
    }
    sections
}

/// A calendar and an hour/minute pair, starting from `current` if there is
/// one, else the next full hour; `pick` gets the time chosen. A time already
/// past is refused rather than taken to mean "now" by surprise.
#[allow(deprecated)] // adw::MessageDialog: AlertDialog would change how it looks
pub(crate) fn pick_later_time(
    parent: Option<&gtk::Window>,
    current: Option<i64>,
    title: &str,
    confirm: &str,
    pick: impl Fn(i64) + 'static,
) {
    let start = match current.and_then(crate::datefmt::local) {
        Some(t) => t,
        None => {
            let now = crate::datefmt::local_now();
            let next = now.add_hours(1).unwrap_or(now);
            gtk::glib::DateTime::new(
                &next.timezone(),
                next.year(),
                next.month(),
                next.day_of_month(),
                next.hour(),
                0,
                0.0,
            )
            .unwrap_or(next)
        }
    };
    let dialog = crate::ui::dialog::message_dialog(parent, Some(title), None);
    dialog.add_response("cancel", &i18n("Cancel"));
    dialog.add_response("ok", confirm);
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("cancel");
    dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    let bx = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let calendar = gtk::Calendar::new();
    crate::ui::flat_calendar::style(&calendar);
    calendar.set_year(start.year());
    calendar.set_month(start.month() - 1);
    calendar.set_day(start.day_of_month());
    bx.append(&calendar);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.set_halign(gtk::Align::Center);
    // Two digits each, 13:00 rather than 13:0, as the event dialog's time.
    // The fork's `start` is a GLib DateTime in the host zone (a2e7d74b):
    // its hour and minute are i32.
    let spin = |max: f64, step: f64, value: i32| {
        let s = gtk::SpinButton::with_range(0.0, max, step);
        s.set_value(value as f64);
        s.set_orientation(gtk::Orientation::Vertical);
        s.set_wrap(true);
        s.set_numeric(true);
        s.connect_output(|s| {
            s.set_text(&format!("{:02}", s.value_as_int()));
            gtk::glib::Propagation::Stop
        });
        s
    };
    let hour = spin(23.0, 1.0, start.hour());
    let minute = spin(55.0, 5.0, start.minute() / 5 * 5);
    row.append(&hour);
    row.append(&gtk::Label::new(Some(":")));
    row.append(&minute);
    bx.append(&row);
    dialog.set_extra_child(Some(&bx));
    let chosen = move || -> Option<i64> {
        let d = calendar.date();
        let ndt =
            chrono::NaiveDate::from_ymd_opt(d.year(), d.month() as u32, d.day_of_month() as u32)?
                .and_hms_opt(hour.value_as_int() as u32, minute.value_as_int() as u32, 0)?;
        crate::datefmt::from_naive_local(ndt)
    };
    dialog.connect_response(None, move |dlg, resp| {
        if resp != "ok" {
            return;
        }
        match chosen() {
            Some(t) if t > crate::datefmt::now() => pick(t),
            _ => alert(
                dlg.transient_for().as_ref(),
                i18n("That Time Has Passed").as_str(),
                i18n("Choose a time later than now.").as_str(),
            ),
        }
    });
    dialog.present();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_coming_weekday_is_never_today() {
        // Monday to Monday is a week; Friday to Saturday is one day.
        assert_eq!(days_until(0, 0), 7);
        assert_eq!(days_until(4, 5), 1);
        assert_eq!(days_until(5, 0), 2);
        assert_eq!(days_until(6, 5), 6);
    }

    #[test]
    fn every_snooze_preset_is_later_than_now() {
        // Every hour of a week, Monday 2026-10-26 to Sunday 2026-11-01, so
        // the test does not depend on when it runs (#567).
        let monday = gtk::glib::DateTime::from_utc(2026, 10, 26, 0, 14, 0.0).unwrap();
        for hours in 0..7 * 24 {
            let now = monday.add_hours(hours).unwrap();
            let presets = snooze_presets_at(&now, &crate::config::SnoozePresets::default());
            assert!(presets.len() >= 2, "{now:?}");
            assert!(presets.iter().all(|p| p.at > now.to_unix()), "{now:?}");
            assert!(presets.windows(2).all(|w| w[0].at <= w[1].at), "{now:?}");
        }
    }

    #[test]
    fn sunday_evening_offers_only_tomorrow() {
        let count = |d, h| {
            let now = gtk::glib::DateTime::from_utc(2026, 11, d, h, 14, 0.0).unwrap();
            snooze_presets_at(&now, &crate::config::SnoozePresets::default()).len()
        };
        // Sunday: tomorrow morning and afternoon, and this evening while the
        // later-today hour (18:00 by default) is still ahead.
        assert_eq!(count(1, 18), 2);
        assert_eq!(count(1, 9), 3);
        // Monday: this evening, tomorrow twice, Saturday and next Monday.
        assert_eq!(count(2, 9), 5);
    }

    #[test]
    fn configured_hours_move_the_presets_and_their_labels() {
        let now = gtk::glib::DateTime::from_utc(2026, 10, 26, 6, 14, 0.0).unwrap();
        let presets = crate::config::SnoozePresets {
            later_today_hour: 19,
            tomorrow_morning_hour: 7,
            tomorrow_afternoon_hour: 14,
            weekend_hour: 10,
            monday_hour: 9,
        };
        let offered = snooze_presets_at(&now, &presets);
        assert_eq!(offered[0].at, preset_time_from(&now, 0, 19));
        assert!(offered[0].label.contains(&crate::datefmt::clock_label(19)));
        assert!(offered
            .iter()
            .any(|p| p.label.contains(&crate::datefmt::clock_label(7))));
        assert!(offered
            .iter()
            .any(|p| p.label.contains(&crate::datefmt::clock_label(14))));
        assert!(offered
            .iter()
            .any(|p| p.label.contains(&crate::datefmt::clock_label(10))));
        assert!(offered
            .iter()
            .any(|p| p.label.contains(&crate::datefmt::clock_label(9))));
    }
}
