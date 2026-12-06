//! An event found in a message, as the event dialog opens with it: the
//! date and times read in the local time zone, a length when no end was
//! found, a location, and the calendar's default reminder.

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use gtk::glib;

use super::When;

/// How long a found event lasts when the message gives no end, in minutes.
pub(crate) const DEFAULT_LENGTH_MINUTES: i64 = 30;

/// The reminder used when the calendar's own default can't be read.
pub(crate) const FALLBACK_REMINDER_MINUTES: u32 = 15;

/// An all-day event's reminder, as Mac Calendar sets it: 9:00 AM the day
/// before. An all-day event starts at midnight, so that is 15 hours before
/// the start (`TRIGGER;RELATED=START:-PT15H`). On a night the clocks change
/// the alarm fires an hour early or late, because a trigger is a duration.
pub(crate) const ALL_DAY_ALARM_MINUTES: u32 = 15 * 60;

/// What the detection found, as the event form needs it. It mirrors the
/// detection's `FoundEvent` without its highlight spans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    pub(crate) date: NaiveDate,
    /// `None` makes it an all-day event.
    pub(crate) start: Option<NaiveTime>,
    pub(crate) end: Option<NaiveTime>,
    pub(crate) location: Option<String>,
}

/// What the event dialog opens with for a found event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Prefill {
    pub(crate) summary: String,
    pub(crate) notes: String,
    /// `When::Timed` or `When::AllDay`.
    pub(crate) start: When,
    pub(crate) location: Option<String>,
    /// Minutes before the start. Found events don't reuse the alarms the
    /// last event had.
    pub(crate) alarms: Vec<u32>,
    /// The Message-ID of the message it was found in, carried through the
    /// save so the message can show it was added.
    pub(crate) message_id: Option<String>,
    /// The address the message came to, lowercase: its account's calendar
    /// is the one offered first.
    pub(crate) account: Option<String>,
}

/// The dialog's start for `found`, in the local time zone, with the
/// calendar's default reminder.
pub(crate) fn prefill_for(
    found: &Found,
    title: &str,
    notes: &str,
    message_id: Option<&str>,
) -> Prefill {
    prefill_in(
        &crate::datefmt::timezone(),
        default_reminder_minutes(),
        found,
        title,
        notes,
        message_id,
    )
}

fn prefill_in(
    zone: &glib::TimeZone,
    reminder: u32,
    found: &Found,
    title: &str,
    notes: &str,
    message_id: Option<&str>,
) -> Prefill {
    let (start, alarms) = match found.start {
        None => (
            When::AllDay {
                first: found.date,
                last: found.date,
            },
            vec![ALL_DAY_ALARM_MINUTES],
        ),
        Some(time) => {
            let start = instant(zone, found.date.and_time(time));
            let length = DEFAULT_LENGTH_MINUTES * 60;
            // An end at or before the start's time of day is the next day's.
            // An end equal to the start ("9-9") is no end at all.
            let end = found
                .end
                .filter(|end| *end != time)
                .map(|end| {
                    let day = if end > time {
                        found.date
                    } else {
                        found.date.succ_opt().unwrap_or(found.date)
                    };
                    instant(zone, day.and_time(end))
                })
                .filter(|end| *end > start)
                .unwrap_or(start + length);
            (When::Timed { start, end }, vec![reminder])
        }
    };
    Prefill {
        summary: title.trim().to_string(),
        notes: notes.to_string(),
        start,
        location: found
            .location
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string),
        alarms,
        message_id: message_id.map(str::to_string),
        account: None,
    }
}

/// The Unix time a wall-clock time has in `zone`. A time that happens twice
/// (the clocks going back) is its first; one that doesn't happen (the
/// clocks going forward) is read with the offset from before the change,
/// so 2:30 becomes 3:30, as calendars do.
fn instant(zone: &glib::TimeZone, local: NaiveDateTime) -> i64 {
    if let Some(first) = crate::ui::calendar_item::local_instants(zone, local).first() {
        return *first;
    }
    let wall = local.and_utc().timestamp();
    let before = zone.find_interval(glib::TimeType::Universal, wall - 24 * 3600);
    let offset = if before < 0 { 0 } else { zone.offset(before) };
    wall - i64::from(offset)
}

/// The default reminder for a new event, in minutes before it starts:
/// Evolution's "default reminder" (Preferences → Calendar and Tasks →
/// Reminders), where it is switched on and can be read, else 15 minutes.
///
/// Inside the Flatpak it can't be read, so it is always 15 minutes there:
/// the GNOME runtime ships no `org.gnome.evolution.calendar` schema (only
/// Evolution itself installs it) and no dconf GSettings backend, so GSettings
/// sees neither the key nor the host's value. The host's dconf database is
/// a GVDB file that would need a parser of its own. GNOME Calendar has no
/// default-reminder setting to read instead. Outside the Flatpak (a build
/// run on a host with Evolution installed) the setting is followed.
pub(crate) fn default_reminder_minutes() -> u32 {
    reminder_or_fallback(evolution_reminder())
}

/// Evolution's setting, only through dconf: another GSettings backend
/// would answer with the schema's defaults, not the person's choice.
fn evolution_reminder() -> Option<ReminderSetting> {
    use gtk::gio;
    use gtk::prelude::*;
    const SCHEMA: &str = "org.gnome.evolution.calendar";
    if gio::SettingsBackend::default().type_().name() != "DConfSettingsBackend" {
        return None;
    }
    let schema = gio::SettingsSchemaSource::default()?.lookup(SCHEMA, true)?;
    let keys = [
        "use-default-reminder",
        "default-reminder-interval",
        "default-reminder-units",
    ];
    if !keys.iter().all(|k| schema.has_key(k)) {
        return None;
    }
    let settings = gio::Settings::new(SCHEMA);
    Some((
        settings.boolean(keys[0]),
        settings.int(keys[1]),
        settings.string(keys[2]).to_string(),
    ))
}

/// Evolution's "default reminder" setting as read: whether it is on, its
/// count and its unit.
type ReminderSetting = (bool, i32, String);

fn reminder_or_fallback(setting: Option<ReminderSetting>) -> u32 {
    let Some((true, count, unit)) = setting else {
        return FALLBACK_REMINDER_MINUTES;
    };
    let per = match unit.as_str() {
        "minutes" => 1,
        "hours" => 60,
        "days" => 24 * 60,
        _ => return FALLBACK_REMINDER_MINUTES,
    };
    u32::try_from(count)
        .ok()
        .filter(|n| *n > 0)
        .and_then(|n| n.checked_mul(per))
        .unwrap_or(FALLBACK_REMINDER_MINUTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone(name: &str) -> glib::TimeZone {
        glib::TimeZone::from_identifier(Some(name)).unwrap()
    }

    fn utc(s: &str) -> i64 {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M")
            .unwrap()
            .and_utc()
            .timestamp()
    }

    fn found(date: &str, start: Option<&str>, end: Option<&str>) -> Found {
        let time = |t: &str| NaiveTime::parse_from_str(t, "%H:%M").unwrap();
        Found {
            date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
            start: start.map(time),
            end: end.map(time),
            location: None,
        }
    }

    fn chicago(f: &Found) -> Prefill {
        prefill_in(
            &zone("America/Chicago"),
            15,
            f,
            "Open house",
            "From Pat",
            Some("abc@example.com"),
        )
    }

    #[test]
    fn prefill_defaults_30_minutes() {
        let mut f = found("2026-12-03", Some("18:00"), None);
        f.location = Some("123 Example Ave., Springfield, IL 62701".into());
        let p = chicago(&f);
        // 6 PM in Chicago in December is UTC-6.
        assert_eq!(
            p.start,
            When::Timed {
                start: utc("2026-12-04 00:00"),
                end: utc("2026-12-04 00:30"),
            }
        );
        assert_eq!(p.summary, "Open house");
        assert_eq!(p.notes, "From Pat");
        assert_eq!(
            p.location.as_deref(),
            Some("123 Example Ave., Springfield, IL 62701")
        );
        assert_eq!(p.message_id.as_deref(), Some("abc@example.com"));
        assert_eq!(
            p.alarms,
            vec![15],
            "the default reminder, not the last ones"
        );
    }

    #[test]
    fn prefill_uses_found_end() {
        let p = chicago(&found("2026-12-03", Some("14:00"), Some("16:00")));
        assert_eq!(
            p.start,
            When::Timed {
                start: utc("2026-12-03 20:00"),
                end: utc("2026-12-03 22:00"),
            }
        );
        // An end before the start runs past midnight.
        let p = chicago(&found("2026-12-03", Some("23:00"), Some("01:00")));
        assert_eq!(
            p.start,
            When::Timed {
                start: utc("2026-12-04 05:00"),
                end: utc("2026-12-04 07:00"),
            }
        );
        // An end the same as the start ("9-9") is no end: 30 minutes, not
        // a whole day.
        let p = chicago(&found("2026-12-03", Some("09:00"), Some("09:00")));
        assert_eq!(
            p.start,
            When::Timed {
                start: utc("2026-12-03 15:00"),
                end: utc("2026-12-03 15:30"),
            }
        );
    }

    #[test]
    fn all_day_alarm_9am_day_before() {
        let p = chicago(&found("2026-12-03", None, Some("16:00")));
        let day = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        assert_eq!(
            p.start,
            When::AllDay {
                first: day,
                last: day
            }
        );
        // Midnight on the 3rd less 15 hours is 9:00 AM on the 2nd.
        assert_eq!(p.alarms, vec![ALL_DAY_ALARM_MINUTES]);
        let midnight = day.and_hms_opt(0, 0, 0).unwrap();
        let alarm = midnight - chrono::Duration::minutes(ALL_DAY_ALARM_MINUTES as i64);
        assert_eq!(
            alarm,
            NaiveDate::from_ymd_opt(2026, 12, 2)
                .unwrap()
                .and_hms_opt(9, 0, 0)
                .unwrap()
        );
    }

    #[test]
    fn dst_day_start_and_length() {
        let ny = zone("America/New_York");
        let at = |f: &Found| prefill_in(&ny, 15, f, "Shift", "", None).start;
        // Spring forward, 2027-03-14: 1:45 AM is still EST (UTC-5), and 30
        // real minutes later the clocks read 3:15 AM EDT.
        assert_eq!(
            at(&found("2027-03-14", Some("01:45"), None)),
            When::Timed {
                start: utc("2027-03-14 06:45"),
                end: utc("2027-03-14 07:15"),
            }
        );
        // Fall back, 2026-11-01: 1:45 AM happens twice; the first (EDT,
        // UTC-4) is taken, and the end is still 30 real minutes on.
        assert_eq!(
            at(&found("2026-11-01", Some("01:45"), None)),
            When::Timed {
                start: utc("2026-11-01 05:45"),
                end: utc("2026-11-01 06:15"),
            }
        );
        // 2:30 AM doesn't exist on the spring day: it is read with the
        // offset before the change, as 3:30 AM EDT.
        assert_eq!(
            at(&found("2027-03-14", Some("02:30"), None)),
            When::Timed {
                start: utc("2027-03-14 07:30"),
                end: utc("2027-03-14 08:00"),
            }
        );
    }

    #[test]
    fn default_reminder_falls_back_to_15() {
        assert_eq!(reminder_or_fallback(None), 15);
        assert_eq!(
            reminder_or_fallback(Some((false, 2, "hours".into()))),
            15,
            "Evolution's default reminder is off"
        );
        assert_eq!(reminder_or_fallback(Some((true, 0, "minutes".into()))), 15);
        assert_eq!(reminder_or_fallback(Some((true, -5, "minutes".into()))), 15);
        assert_eq!(
            reminder_or_fallback(Some((true, 1, "fortnights".into()))),
            15
        );
        assert_eq!(reminder_or_fallback(Some((true, 10, "minutes".into()))), 10);
        assert_eq!(reminder_or_fallback(Some((true, 2, "hours".into()))), 120);
        assert_eq!(reminder_or_fallback(Some((true, 1, "days".into()))), 1440);
        // The SDK has no Evolution schema, as the Flatpak hasn't.
        assert_eq!(default_reminder_minutes(), 15);
    }
}
