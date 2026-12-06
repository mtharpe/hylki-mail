//! Wall-clock times resolved in a specific, snapshotted host timezone.
use chrono::{Datelike, NaiveDateTime, Timelike};
use gtk::glib;

pub(crate) fn local_instants(zone: &glib::TimeZone, local: NaiveDateTime) -> Vec<i64> {
    let wall = local.and_utc().timestamp();
    let mut candidates = Vec::new();
    // GLib distinguishes both sides of a repeated hour and returns -1
    // for a gap. Do not use DateTime::new here: it normalizes gap times.
    for kind in [glib::TimeType::Standard, glib::TimeType::Daylight] {
        let interval = zone.find_interval(kind, wall);
        if interval < 0 {
            continue;
        }
        let timestamp = wall - i64::from(zone.offset(interval));
        let Some(actual) = glib::DateTime::from_unix_utc(timestamp)
            .ok()
            .and_then(|d| d.to_timezone(zone).ok())
        else {
            continue;
        };
        if actual.year() == local.year()
            && actual.month() == local.month() as i32
            && actual.day_of_month() == local.day() as i32
            && actual.hour() == local.hour() as i32
            && actual.minute() == local.minute() as i32
            && actual.second() == local.second() as i32
        {
            candidates.push(timestamp);
        }
    }
    candidates.sort_unstable();
    candidates.dedup();
    candidates
}

pub(super) fn date(at: &glib::DateTime) -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(at.year(), at.month() as u32, at.day_of_month() as u32)
        .expect("GLib calendar date")
}

/// The next actual whole hour, including the second occurrence of a
/// repeated hour and transitions that skip half an hour or a whole day.
pub(super) fn next_hour_from(now: &glib::DateTime) -> glib::DateTime {
    let local = date(now)
        .and_hms_opt(now.hour() as u32, 0, 0)
        .expect("GLib clock hour");
    let zone = now.timezone();
    let next = (0..=48)
        .filter_map(|h| local.checked_add_signed(chrono::Duration::hours(h)))
        .flat_map(|local| local_instants(&zone, local))
        .filter(|t| *t > now.to_unix())
        .min();
    next.and_then(|t| glib::DateTime::from_unix_utc(t).ok())
        .and_then(|d| d.to_timezone(&zone).ok())
        .unwrap_or_else(|| now.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn local(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }
    fn zone(s: &str) -> glib::TimeZone {
        glib::TimeZone::from_identifier(Some(s)).unwrap()
    }

    #[test]
    fn daylight_saving_gaps_are_not_silently_moved_forward() {
        assert!(local_instants(&zone("America/New_York"), local("2026-03-08 02:30")).is_empty());
        assert!(local_instants(&zone("Pacific/Apia"), local("2011-12-30 12:00")).is_empty());
    }
    #[test]
    fn repeated_hours_offer_both_instants_in_order() {
        let candidates = local_instants(&zone("America/New_York"), local("2026-11-01 01:30"));
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[1] - candidates[0], 3600);
        let half_hour = local_instants(&zone("Australia/Lord_Howe"), local("2026-04-05 01:45"));
        assert_eq!(half_hour.len(), 2);
        assert_eq!(half_hour[1] - half_hour[0], 1800);
    }
    #[test]
    fn next_hour_handles_midnight_repeated_hours_and_half_hour_gaps() {
        let tokyo = glib::DateTime::new(&zone("Asia/Tokyo"), 2026, 11, 5, 23, 45, 0.0).unwrap();
        let next = next_hour_from(&tokyo);
        assert_eq!((next.day_of_month(), next.hour(), next.minute()), (6, 0, 0));
        let first = local_instants(&zone("America/New_York"), local("2026-11-01 01:45"))[0];
        let now = glib::DateTime::from_unix_utc(first)
            .unwrap()
            .to_timezone(&zone("America/New_York"))
            .unwrap();
        let next = next_hour_from(&now);
        assert_eq!(
            (next.hour(), next.minute(), next.to_unix() - first),
            (1, 0, 15 * 60)
        );
        let now =
            glib::DateTime::new(&zone("Australia/Lord_Howe"), 2026, 10, 4, 1, 45, 0.0).unwrap();
        let next = next_hour_from(&now);
        assert_eq!((next.hour(), next.minute()), (3, 0));
        assert!(next.to_unix() > now.to_unix());
    }

    #[test]
    fn selected_fold_occurrence_exports_as_the_exact_utc_instant() {
        let start = local_instants(&zone("America/New_York"), local("2026-11-01 01:30"))[1];
        let item = crate::calendar::Item {
            kind: crate::calendar::ItemKind::Event,
            summary: "Flight".into(),
            notes: String::new(),
            when: crate::calendar::When::Timed {
                start,
                end: start + 3600,
            },
            alarms: vec![],
            location: None,
        };
        let ics = crate::calendar::calendar_file(&item, "travel-test", start);
        assert!(ics.contains("DTSTART:20261101T063000Z\r\n"));
        assert!(ics.contains("DTEND:20261101T073000Z\r\n"));
    }

    #[test]
    fn travel_zones_resolve_the_same_wall_time_to_different_instants() {
        let tokyo = local_instants(&zone("Asia/Tokyo"), local("2026-11-05 09:00"));
        let new_york = local_instants(&zone("America/New_York"), local("2026-11-05 09:00"));
        assert_eq!(tokyo.len(), 1);
        assert_eq!(new_york.len(), 1);
        assert_eq!(new_york[0] - tokyo[0], 14 * 3600);
    }
}
