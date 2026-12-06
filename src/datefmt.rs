//! Dates and times in the format the system asks for (#32).
//!
//! Hylki's UI is English, but a date is not English: someone whose desktop is set
//! to German expects 23.08.2026 and 14:03, not 08/23/2026 and 2:03 PM. Chrono
//! formats dates by pattern only — it has no notion of a locale — so the patterns
//! it was given were hard-coded American, whatever the machine was set to.
//!
//! GLib does know: `g_date_time_format` reads `LC_TIME`, so `%x` is the locale's
//! own date, `%b` its month names, and `%p` empty wherever the clock is 24-hour.
//! Those three are all it takes to follow the system while keeping Hylki's own
//! layout — the list still shows "23. Aug, 14:03" where it showed "Aug 23, 2:03
//! PM", rather than surrendering the arrangement to `%c`.
//!
//! The locale is read once. It cannot change under a running process without the
//! environment changing, which does not happen while the app is up.

use crate::config::{ClockStyle, DateStyle};
use gtk::glib;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

/// The user's choice, when they have made one: dates and the clock can each be
/// pinned regardless of the locale (#32). Held as plain atomics so formatting
/// stays a free function that any thread can call.
static DATE_STYLE: AtomicU8 = AtomicU8::new(0);
static CLOCK_STYLE: AtomicU8 = AtomicU8::new(0);
static HOST_ZONE: Mutex<Option<String>> = Mutex::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Included in reader fingerprints, whose dates otherwise look unchanged.
pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// Resolve explicitly rather than trusting the Flatpak runtime's localtime.
/// The resolved zone is cached by name: parsing a TZ identifier per row was
/// pure overhead on the list's hot path.
pub(crate) fn timezone() -> glib::TimeZone {
    static ZONE: Mutex<Option<(String, glib::TimeZone)>> = Mutex::new(None);
    let name = HOST_ZONE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(name) = name else {
        return glib::TimeZone::local();
    };
    let mut cached = ZONE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_name, zone)) = cached.as_ref() {
        if cached_name == &name {
            return zone.clone();
        }
    }
    let zone = glib::TimeZone::from_identifier(Some(&name)).unwrap_or_else(glib::TimeZone::local);
    *cached = Some((name, zone.clone()));
    zone
}

fn set_timezone(name: String) -> bool {
    if glib::TimeZone::from_identifier(Some(&name)).is_none() {
        return false;
    }
    let mut zone = HOST_ZONE.lock().unwrap_or_else(|e| e.into_inner());
    if zone.as_ref() == Some(&name) {
        return false;
    }
    *zone = Some(name);
    GENERATION.fetch_add(1, Ordering::Relaxed);
    true
}

/// Read the host's zone and follow Settings/automatic travel changes. Like the
/// logind watcher, this uses the already available system-bus client off the UI
/// thread. A missing service leaves native GLib local-time behavior in place.
pub(crate) fn watch_timezone<F: Fn() + Send + 'static>(on_change: F) {
    let _ = std::thread::Builder::new()
        .name("timezone-watch".into())
        .spawn(move || {
            let run = || -> Result<(), Box<dyn std::error::Error>> {
                let conn = zbus::blocking::Connection::system()?;
                let proxy = zbus::blocking::Proxy::new(
                    &conn,
                    "org.freedesktop.timedate1",
                    "/org/freedesktop/timedate1",
                    "org.freedesktop.timedate1",
                )?;
                // Subscribe before reading so startup cannot miss a change.
                let changes = proxy.receive_property_changed::<String>("Timezone");
                if set_timezone(proxy.get_property("Timezone")?) {
                    on_change();
                }
                for change in changes {
                    if let Ok(name) = change.get() {
                        if set_timezone(name) {
                            on_change();
                        }
                    }
                }
                Ok(())
            };
            if let Err(e) = run() {
                tracing::debug!("host timezone watch stopped: {e}");
            }
        });
}

/// Held by a test that changes the style and by a test that pins a formatted
/// date, so the one never formats under the other's passing style.
#[cfg(test)]
pub(crate) static TEST_STYLE_LOCK: Mutex<()> = Mutex::new(());

/// Apply the user's preference. Called at startup and whenever it changes.
pub(crate) fn set_style(date: DateStyle, clock: ClockStyle) {
    GENERATION.fetch_add(1, Ordering::Relaxed);
    DATE_STYLE.store(
        match date {
            DateStyle::System => 0,
            DateStyle::MonthFirst => 1,
            DateStyle::DayFirst => 2,
            DateStyle::YearFirst => 3,
        },
        Ordering::Relaxed,
    );
    CLOCK_STYLE.store(
        match clock {
            ClockStyle::System => 0,
            ClockStyle::Twelve => 1,
            ClockStyle::TwentyFour => 2,
        },
        Ordering::Relaxed,
    );
}

/// A local `glib::DateTime`, or `None` for a timestamp outside its range.
pub(crate) fn local(ts: i64) -> Option<glib::DateTime> {
    in_timezone(ts, &timezone())
}

fn in_timezone(ts: i64, zone: &glib::TimeZone) -> Option<glib::DateTime> {
    glib::DateTime::from_unix_utc(ts)
        .ok()?
        .to_timezone(zone)
        .ok()
}

/// Current calendar fields in the host zone, shared by scheduling and filters.
pub(crate) fn local_now() -> glib::DateTime {
    local(now()).unwrap_or_else(|| glib::DateTime::now_utc().expect("system clock"))
}

pub(crate) fn from_naive_local(value: chrono::NaiveDateTime) -> Option<i64> {
    use chrono::{Datelike, Timelike};
    glib::DateTime::new(
        &timezone(),
        value.year(),
        value.month() as i32,
        value.day() as i32,
        value.hour() as i32,
        value.minute() as i32,
        value.second() as f64,
    )
    .ok()
    .map(|d| d.to_unix())
}

fn fmt(dt: &glib::DateTime, pattern: &str) -> String {
    let text = dt
        .format(pattern)
        .map(|s| s.to_string())
        .unwrap_or_default();
    // Some locales pad a field ("%b" is " 8月" in Japanese), which doubles up
    // against the space this pattern already puts there.
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether the day is written before the month (23.08. rather than 08/23).
pub(crate) fn day_first() -> bool {
    match DATE_STYLE.load(Ordering::Relaxed) {
        1 | 3 => return false,
        2 => return true,
        _ => {}
    }
    system_day_first()
}

fn system_day_first() -> bool {
    static DAY_FIRST: OnceLock<bool> = OnceLock::new();
    *DAY_FIRST.get_or_init(|| {
        // A date whose day and month can't be confused for one another: whichever
        // number the locale prints first is the field it puts first.
        day_first_from_probe(&order_probe())
    })
}

fn day_first_from_probe(probe: &str) -> bool {
    match (probe.find("25"), probe.find("12")) {
        (Some(day), Some(month)) => day < month,
        // No recognisable date: keep the arrangement Hylki has always used.
        _ => false,
    }
}

/// Whether the year is written first, as Japanese and Chinese locales do.
fn year_first() -> bool {
    match DATE_STYLE.load(Ordering::Relaxed) {
        1 | 2 => return false,
        3 => return true,
        _ => {}
    }
    system_year_first()
}

fn system_year_first() -> bool {
    static YEAR_FIRST: OnceLock<bool> = OnceLock::new();
    *YEAR_FIRST.get_or_init(|| year_first_from_probe(&order_probe()))
}

fn year_first_from_probe(probe: &str) -> bool {
    match (probe.find("2026"), probe.find("25"), probe.find("12")) {
        (Some(year), Some(day), Some(month)) => year < day && year < month,
        _ => false,
    }
}

/// What a day-first locale writes after the day: German has "23. Aug", British
/// and French "23 Aug". The locale's own date says which — 23.08.2026 against
/// 23/08/2026.
fn day_suffix() -> &'static str {
    static SUFFIX: OnceLock<bool> = OnceLock::new();
    if *SUFFIX.get_or_init(|| order_probe().contains("25.")) {
        "."
    } else {
        ""
    }
}

/// The locale's written form of 25 December 2026, from which its field order and
/// separators are read.
fn order_probe() -> String {
    static PROBE: OnceLock<String> = OnceLock::new();
    PROBE
        .get_or_init(|| {
            glib::DateTime::from_utc(2026, 12, 25, 12, 0, 0.0)
                .ok()
                .map(|d| fmt(&d, "%x"))
                .unwrap_or_default()
        })
        .clone()
}

/// Whether the clock runs on a 12-hour dial.
fn ampm() -> bool {
    match CLOCK_STYLE.load(Ordering::Relaxed) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    system_ampm()
}

/// The system's clock: the desktop's own setting first (GNOME's Time
/// Format, which the locale knows nothing about, #173), then what the
/// locale writes. Re-read now and then so a change in Settings shows up
/// without a restart.
fn system_ampm() -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    static CACHE: Mutex<Option<(std::time::Instant, bool)>> = Mutex::new(None);
    static REFRESHING: AtomicBool = AtomicBool::new(false);
    const TTL: std::time::Duration = std::time::Duration::from_secs(30);
    // Reading GNOME's clock-format setting is a synchronous D-Bus call, and
    // this runs from the list's row path on the GTK thread. A stale value is
    // returned at once and refreshed on a helper thread, so only the very
    // first read can wait.
    let cached = *CACHE.lock().unwrap_or_else(|e| e.into_inner());
    match cached {
        Some((at, value)) if at.elapsed() < TTL => value,
        Some((_, value)) => {
            if !REFRESHING.swap(true, Ordering::AcqRel) {
                let spawned = std::thread::Builder::new()
                    .name("clock-format".into())
                    .spawn(move || {
                        let fresh = desktop_ampm().unwrap_or_else(locale_ampm);
                        *CACHE.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some((std::time::Instant::now(), fresh));
                        REFRESHING.store(false, Ordering::Release);
                    });
                if spawned.is_err() {
                    REFRESHING.store(false, Ordering::Release);
                }
            }
            value
        }
        None => {
            let value = desktop_ampm().unwrap_or_else(locale_ampm);
            *CACHE.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((std::time::Instant::now(), value));
            value
        }
    }
}

/// The desktop's clock format (GNOME's Time Format): `None` where the
/// desktop has no such setting.
fn desktop_ampm() -> Option<bool> {
    match crate::desktop::session::setting("org.gnome.desktop.interface", "clock-format")?.as_str()
    {
        "12h" => Some(true),
        "24h" => Some(false),
        _ => None,
    }
}

fn locale_ampm() -> bool {
    static AMPM: OnceLock<bool> = OnceLock::new();
    *AMPM.get_or_init(|| {
        // Ask for one o'clock in the afternoon in the locale's own time format.
        // Not `%p`: nearly every locale defines AM/PM strings whether or not it
        // uses them, so a non-empty `%p` said "12-hour" for British and German
        // clocks alike. What the locale writes for 13:00 does not.
        let probe = glib::DateTime::from_utc(2026, 12, 25, 13, 0, 0.0)
            .ok()
            .map(|d| fmt(&d, "%X"))
            .unwrap_or_default();
        ampm_from_probe(&probe)
    })
}

/// A whole hour on the clock in use: "8:00" or "8:00 AM", for labels
/// that name a time of day (Send Later's presets).
pub(crate) fn clock_label(hour: u32) -> String {
    let Ok(dt) = glib::DateTime::from_local(2026, 1, 1, hour as i32, 0, 0.0) else {
        return format!("{hour}:00");
    };
    if ampm() {
        fmt(&dt, "%-I:%M %p")
    } else {
        fmt(&dt, "%H:%M")
    }
}

fn ampm_from_probe(probe: &str) -> bool {
    // A 24-hour clock writes the hour as 13; a 12-hour one writes 1 and a marker.
    !probe.contains("13") && !probe.is_empty()
}

/// The time of day, without seconds: "2:03 PM" or "14:03", as the locale has it.
pub(crate) fn time(ts: i64) -> String {
    let Some(dt) = local(ts) else {
        return String::new();
    };
    time_at(&dt)
}

/// Format an already-zoned time without reinterpreting it in the current host zone.
pub(crate) fn time_at(dt: &glib::DateTime) -> String {
    if ampm() {
        fmt(dt, "%-I:%M %p")
    } else {
        fmt(dt, "%H:%M")
    }
}

/// Whether a numeric date in a message ("11/12") is read month first, as
/// the locale (or the date style chosen in Settings) writes its own.
pub(crate) fn numeric_month_first() -> bool {
    !day_first()
}

/// A calendar day with its short weekday, no year, and the time when there
/// is one: "Wed, Nov 18, 7:00 AM" or "Wed, 18 Nov, 07:00". Empty for a
/// date the calendar can't hold.
pub(crate) fn weekday_day_month(
    date: chrono::NaiveDate,
    time: Option<chrono::NaiveTime>,
) -> String {
    use chrono::{Datelike, Timelike};
    let (hour, minute) = time.map_or((12, 0), |t| (t.hour() as i32, t.minute() as i32));
    // UTC: a wall date and time, written as they are, with no zone to move
    // them across midnight.
    let Ok(dt) = glib::DateTime::from_utc(
        date.year(),
        date.month() as i32,
        date.day() as i32,
        hour,
        minute,
        0.0,
    ) else {
        return String::new();
    };
    let day = if day_first() {
        fmt(&dt, &format!("%-d{} %b", day_suffix()))
    } else {
        fmt(&dt, "%b %-d")
    };
    let mut text = match fmt(&dt, "%a") {
        w if w.is_empty() => day,
        w => format!("{w}, {day}"),
    };
    if time.is_some() {
        text.push_str(", ");
        text.push_str(&time_at(&dt));
    }
    text.trim().to_string()
}

/// Day and month, no year: "Aug 23" or "23. Aug".
pub(crate) fn day_month(ts: i64) -> String {
    let Some(dt) = local(ts) else {
        return String::new();
    };
    let text = if day_first() {
        fmt(&dt, &format!("%-d{} %b", day_suffix()))
    } else {
        fmt(&dt, "%b %-d")
    };
    text.trim().to_string()
}

/// Day, month and year: "Aug 23, 2026" or "23. Aug 2026".
///
/// Hylki's own arrangement, with the locale's field order and month names rather
/// than the locale's written date (`%x`, which is all digits). A date is read at
/// a glance in a list of mail, and "Aug 23" is quicker to place than "08/23" —
/// the point of #32 was that the *order* and the *clock* were American, not that
/// the month should stop being spelled.
pub(crate) fn day_month_year(ts: i64) -> String {
    let Some(dt) = local(ts) else {
        return String::new();
    };
    calendar_date(&dt)
}

pub(crate) fn calendar_date(dt: &glib::DateTime) -> String {
    let text = if year_first() {
        fmt(&dt, "%Y %b %-d")
    } else if day_first() {
        fmt(&dt, &format!("%-d{} %b %Y", day_suffix()))
    } else {
        fmt(&dt, "%b %-d, %Y")
    };
    text.trim().to_string()
}

/// Month and year: "March 2019", for the list's scrollbar.
pub(crate) fn month_year(ts: i64) -> String {
    local(ts).map_or_else(String::new, |dt| fmt(&dt, "%B %Y"))
}

/// Date and time together, for the reader's header and printed pages.
pub(crate) fn date_time(ts: i64) -> String {
    if local(ts).is_none() {
        return String::new();
    }
    crate::i18n::i18n_f(
        "{date} at {time}",
        &[("date", &day_month_year(ts)), ("time", &time(ts))],
    )
}

/// The day an event falls on, with its weekday: "Monday, 2 Nov 2026".
/// An appointment is placed by its weekday more than by its date, which is
/// why a calendar invitation names it and a message list does not.
fn weekday_date(ts: i64) -> String {
    let Some(dt) = local(ts) else {
        return String::new();
    };
    weekday_calendar_date(&dt)
}

fn weekday_calendar_date(dt: &glib::DateTime) -> String {
    let day = calendar_date(dt);
    match fmt(dt, "%A") {
        w if w.is_empty() => day,
        w => format!("{w}, {day}"),
    }
}

/// When an event runs: "Monday, 2 Nov 2026 · 09:00 – 10:00", or the two
/// dates when it spans days, or the day alone when it takes all of one.
///
/// `end` at or before `start` (an event written with no end) shows the
/// start alone rather than a range that goes backwards.
pub(crate) fn event_span(start: i64, end: i64, all_day: bool) -> String {
    if local(start).is_none() {
        return String::new();
    }
    if all_day {
        // DATE values are calendar dates, encoded as UTC midnight by the
        // invitation parser; they must never cross a date boundary on travel.
        let Some(first) = glib::DateTime::from_unix_utc(start).ok() else {
            return String::new();
        };
        let last = end
            .checked_sub(86_400)
            .filter(|last| *last > start)
            .and_then(|last| glib::DateTime::from_unix_utc(last).ok());
        if let Some(last) = last {
            return format!(
                "{} – {}",
                weekday_calendar_date(&first),
                weekday_calendar_date(&last)
            );
        }
        return weekday_calendar_date(&first);
    }
    if end <= start {
        return format!("{} · {}", weekday_date(start), time(start));
    }
    if day_key(end) == day_key(start) {
        return format!("{} · {} – {}", weekday_date(start), time(start), time(end));
    }
    format!(
        "{} {} – {} {}",
        weekday_date(start),
        time(start),
        weekday_date(end),
        time(end)
    )
}

/// The year a timestamp falls in, locally.
pub(crate) fn year(ts: i64) -> i32 {
    local(ts).map(|dt| dt.year()).unwrap_or_default()
}

/// The local calendar day a timestamp falls on, as (year, day-of-year).
pub(crate) fn day_key(ts: i64) -> (i32, i32) {
    local(ts)
        .map(|dt| (dt.year(), dt.day_of_year()))
        .unwrap_or_default()
}

/// The local midnights that start today, yesterday, the last 7 days and the
/// last 14 days, today included in both (#435). Counted in calendar days,
/// so a day an hour short or long for daylight saving still starts at
/// midnight.
pub(crate) fn day_starts(now: i64) -> [i64; 4] {
    let midnight = local(now).and_then(|dt| {
        glib::DateTime::new(
            &dt.timezone(),
            dt.year(),
            dt.month(),
            dt.day_of_month(),
            0,
            0,
            0.0,
        )
        .ok()
    });
    let Some(midnight) = midnight else {
        let today = now - now.rem_euclid(86_400);
        return [
            today,
            today - 86_400,
            today - 6 * 86_400,
            today - 13 * 86_400,
        ];
    };
    let back = |days: i32| {
        midnight
            .add_days(-days)
            .map(|d| d.to_unix())
            .unwrap_or(i64::MIN)
    };
    [midnight.to_unix(), back(1), back(6), back(13)]
}

/// Now, as a timestamp. The demo's mail is dated in October 2025; a
/// showcase can set the clock it is read against with `HYLKI_DEMO_NOW`
/// (Unix seconds).
pub(crate) fn now() -> i64 {
    static DEMO_NOW: std::sync::OnceLock<Option<i64>> = std::sync::OnceLock::new();
    let demo = DEMO_NOW.get_or_init(|| {
        std::env::var_os("HYLKI_DEMO")?;
        std::env::var("HYLKI_DEMO_NOW").ok()?.parse().ok()
    });
    if let Some(ts) = demo {
        return *ts;
    }
    glib::DateTime::now_local()
        .map(|d| d.to_unix())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_host_timezone_refreshes_formatting_without_changing_the_instant() {
        // The formatter is process-wide; isolate changing its zone from the
        // ordinary formatting tests without serializing the entire test suite.
        const CHILD: &str = "HYLKI_TIMEZONE_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "datefmt::tests::changing_host_timezone_refreshes_formatting_without_changing_the_instant"])
                .env(CHILD, "1").status().unwrap();
            assert!(status.success());
            return;
        }
        set_style(DateStyle::YearFirst, ClockStyle::TwentyFour);
        let ts = glib::DateTime::from_utc(2026, 11, 4, 2, 30, 0.0)
            .unwrap()
            .to_unix();
        assert!(set_timezone("America/New_York".into()));
        assert_eq!(time(ts), "21:30");
        assert_eq!(local(ts).unwrap().day_of_month(), 3);
        let old = generation();
        assert!(set_timezone("Asia/Tokyo".into()));
        assert!(generation() > old);
        assert_eq!(time(ts), "11:30");
        assert_eq!(local(ts).unwrap().day_of_month(), 4);
        assert_eq!(local(ts).unwrap().to_unix(), ts);
        let current = generation();
        assert!(!set_timezone("Asia/Tokyo".into()));
        assert!(!set_timezone("Invalid/Unknown_Timezone".into()));
        assert_eq!(generation(), current);
    }

    #[test]
    fn host_timezone_changes_move_displayed_instants_and_calendar_day() {
        let ts = glib::DateTime::from_utc(2026, 11, 4, 2, 30, 0.0)
            .unwrap()
            .to_unix();
        let new_york = glib::TimeZone::from_identifier(Some("America/New_York")).unwrap();
        let tokyo = glib::TimeZone::from_identifier(Some("Asia/Tokyo")).unwrap();
        let before = in_timezone(ts, &new_york).unwrap();
        let after = in_timezone(ts, &tokyo).unwrap();
        assert_eq!((before.day_of_month(), before.hour()), (3, 21));
        assert_eq!((after.day_of_month(), after.hour()), (4, 11));
        assert_eq!(
            before.to_unix(),
            after.to_unix(),
            "the meeting instant is unchanged"
        );
    }

    #[test]
    fn host_zone_applies_the_offset_at_the_meeting_date() {
        let zone = glib::TimeZone::from_identifier(Some("America/New_York")).unwrap();
        let before = glib::DateTime::from_utc(2026, 11, 1, 5, 30, 0.0)
            .unwrap()
            .to_unix();
        let after = before + 3600;
        assert_eq!(in_timezone(before, &zone).unwrap().hour(), 1);
        assert_eq!(in_timezone(after, &zone).unwrap().hour(), 1);
        assert_ne!(
            in_timezone(before, &zone).unwrap().utc_offset(),
            in_timezone(after, &zone).unwrap().utc_offset()
        );
    }

    #[test]
    fn all_day_span_uses_the_source_calendar_date() {
        let _style = TEST_STYLE_LOCK.lock().unwrap();
        let first = glib::DateTime::from_utc(2026, 11, 4, 0, 0, 0.0).unwrap();
        let start = first.to_unix();
        assert_eq!(
            event_span(start, start + 86_400, true),
            weekday_calendar_date(&first)
        );
        let last = first.add_days(2).unwrap();
        assert_eq!(
            event_span(start, start + 3 * 86_400, true),
            format!(
                "{} – {}",
                weekday_calendar_date(&first),
                weekday_calendar_date(&last)
            )
        );
    }

    /// An event's line says the weekday, and only shows a range when there
    /// is one to show. The wording is the locale's; the shape is not.
    #[test]
    fn an_events_span_reads_as_one_line() {
        // Nine in the morning, local, whatever zone the test runs in: the
        // arithmetic below then stays inside the day it started in.
        let day = glib::DateTime::from_unix_local(1_793_600_000).expect("a date");
        let start = glib::DateTime::new(
            &glib::TimeZone::local(),
            day.year(),
            day.month(),
            day.day_of_month(),
            9,
            0,
            0.0,
        )
        .expect("nine o'clock")
        .to_unix();

        let hour = event_span(start, start + 3600, false);
        assert!(hour.contains('–'), "a range within one day: {hour}");
        assert!(hour.contains('·'), "date and times are separated: {hour}");
        assert_eq!(hour.matches('·').count(), 1, "{hour}");

        // No end at all: the start, and no range that goes backwards.
        let point = event_span(start, 0, false);
        assert!(!point.contains('–'), "{point}");

        // All day: the date alone, even though the event runs to midnight.
        let day = event_span(start, start + 86_400, true);
        assert!(!day.contains('–'), "{day}");
        assert!(
            !day.contains('·'),
            "no time of day on an all-day event: {day}"
        );

        // Two days: both dates.
        let two = event_span(start, start + 2 * 86_400, true);
        assert!(two.contains('–'), "{two}");

        // Unreadable: nothing rather than a made-up date.
        assert_eq!(event_span(i64::MAX, i64::MAX, false), "");
    }

    #[test]
    fn the_locales_field_order_is_read_from_its_own_date() {
        // Whatever the separators, whichever number comes first wins.
        assert!(day_first_from_probe("25.12.2026"));
        assert!(day_first_from_probe("25/12/26"));
        assert!(!day_first_from_probe("12/25/2026"));
        assert!(!day_first_from_probe("2026-12-25"));
        // Nothing recognisable: keep Hylki's own arrangement rather than guess.
        assert!(!day_first_from_probe(""));
        assert!(!day_first_from_probe("Freitag"));
    }

    #[test]
    fn a_chosen_format_overrides_the_locale() {
        let _style = TEST_STYLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // The C locale this test runs under writes month-first on a 24-hour clock;
        // each choice has to hold regardless of that.
        let ts = 1787478020; // 2026-08-23, 09:40 UTC
        set_style(DateStyle::DayFirst, ClockStyle::Twelve);
        assert!(
            day_month_year(ts).starts_with("23"),
            "{}",
            day_month_year(ts)
        );
        assert!(time(ts).contains(':') && time(ts).len() > 5, "{}", time(ts));

        set_style(DateStyle::YearFirst, ClockStyle::TwentyFour);
        assert!(
            day_month_year(ts).starts_with("2026"),
            "{}",
            day_month_year(ts)
        );
        assert!(
            !time(ts).contains("AM") && !time(ts).contains("PM"),
            "{}",
            time(ts)
        );

        set_style(DateStyle::MonthFirst, ClockStyle::System);
        assert!(
            day_month_year(ts).starts_with("Aug"),
            "{}",
            day_month_year(ts)
        );

        // Back to following the locale, so the other tests see it as they found it.
        set_style(DateStyle::System, ClockStyle::System);
    }

    #[test]
    fn a_year_first_locale_is_recognised() {
        assert!(year_first_from_probe("2026年12月25日"));
        assert!(year_first_from_probe("2026-12-25"));
        assert!(!year_first_from_probe("25.12.2026"));
        assert!(!year_first_from_probe("12/25/2026"));
        assert!(!year_first_from_probe(""));
    }

    #[test]
    fn the_clock_is_read_from_what_the_locale_writes_for_one_in_the_afternoon() {
        // 24-hour locales, whatever their separators.
        assert!(!ampm_from_probe("13:00:00"));
        assert!(!ampm_from_probe("13.00.00 Uhr"));
        // 12-hour ones.
        assert!(ampm_from_probe("1:00:00 PM"));
        assert!(ampm_from_probe("午後1:00:00"));
        // Nothing to go on: 24-hour, which is what the rest of the world uses.
        assert!(!ampm_from_probe(""));
    }

    #[test]
    fn a_timestamp_out_of_range_formats_to_nothing() {
        assert_eq!(time(i64::MIN), "");
        assert_eq!(day_month(i64::MIN), "");
        assert_eq!(day_month_year(i64::MIN), "");
        assert_eq!(date_time(i64::MIN), "");
    }
}
