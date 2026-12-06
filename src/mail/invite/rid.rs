//! Which occurrence an invitation is about, written the way the calendar
//! writes it. An email's `RECURRENCE-ID` is in the sender's form (UTC, a
//! wall time in the organizer's zone, a date); the calendar keeps a series'
//! occurrences in its master's `DTSTART` form, and EDS finds one only by
//! that exact text (RFC 5545 3.8.4.4 asks for the same form).
//!
//! The `RECURRENCE-ID` is read from the invitation's own iCalendar text,
//! not from [`crate::models::Invite::recurrence_id`], which keeps the value
//! without its `TZID`.

use gtk::glib;

use super::ics::unfold;
use super::{read_event, Stamp};

/// The `RECURRENCE-ID` of the event in `email_ics`, rewritten in the form of
/// the `DTSTART` of `master` (one VEVENT, as the calendar stores the series).
/// An organizer's client may write it in UTC for a series kept in a named
/// zone, or the other way round: the instant is kept and the form changed.
///
/// - an all-day series takes the date as written;
/// - a UTC series takes the instant in UTC;
/// - a floating series takes a floating wall time as written, and any other
///   instant on this machine's clock, as the calendar reads one;
/// - a zoned series takes the wall time as written when the email names the
///   same zone (even one only the sender's calendar knows), and otherwise
///   the instant in that zone.
///
/// The instant is resolved with the email's own `VTIMEZONE`s, as display
/// does. `None` when the email names no occurrence, or names it in a way
/// that can't be turned into the master's form (a date for a timed series,
/// a zone neither GLib nor the invitation knows).
pub(crate) fn rid_for_master(email_ics: &str, master: &str) -> Option<String> {
    let (_, zones, props) = read_event(email_ics)?;
    let rid = props.recurrence?;
    let start = series_start(master)?;
    let stamp = |y: i32, mo: i32, d: i32, h: i32, mi: i32, s: i32| {
        format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}")
    };
    let wall = |rid: &Stamp| stamp(rid.y, rid.mo, rid.d, rid.h, rid.mi, rid.s);
    let in_zone = |tz: &glib::TimeZone| -> Option<String> {
        let at = glib::DateTime::from_unix_utc(rid.resolve(&zones)?)
            .ok()?
            .to_timezone(tz)
            .ok()?;
        Some(stamp(
            at.year(),
            at.month(),
            at.day_of_month(),
            at.hour(),
            at.minute(),
            at.second(),
        ))
    };
    if start.date_only {
        return Some(format!("{:04}{:02}{:02}", rid.y, rid.mo, rid.d));
    }
    if rid.date_only {
        return None;
    }
    if start.utc {
        return in_zone(&glib::TimeZone::utc()).map(|v| v + "Z");
    }
    if start.tzid.is_empty() {
        return if !rid.utc && rid.tzid.is_empty() {
            Some(wall(&rid))
        } else {
            in_zone(&crate::datefmt::timezone())
        };
    }
    if !rid.utc && rid.tzid.eq_ignore_ascii_case(&start.tzid) {
        return Some(wall(&rid));
    }
    in_zone(&glib::TimeZone::from_identifier(Some(&start.tzid))?)
}

/// A VEVENT's own `DTSTART`, not an alarm's or a time zone's.
fn series_start(vevent: &str) -> Option<Stamp> {
    let mut depth = 0usize;
    for line in unfold(vevent) {
        match line.name.to_ascii_uppercase().as_str() {
            "BEGIN" if !line.value.eq_ignore_ascii_case("VEVENT") => depth += 1,
            "END" if !line.value.eq_ignore_ascii_case("VEVENT") => depth = depth.saturating_sub(1),
            "DTSTART" if depth == 0 => return Stamp::read(&line),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn email(rid: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:standup@example.org\r\n\
             {rid}\r\nDTSTART:20261102T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    }

    fn master(start: &str) -> String {
        format!(
            "BEGIN:VEVENT\r\nUID:standup@example.org\r\n{start}\r\n\
             RRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\n"
        )
    }

    #[test]
    fn a_utc_occurrence_becomes_the_wall_time_of_a_zoned_series() {
        assert_eq!(
            rid_for_master(
                &email("RECURRENCE-ID:20261102T080000Z"),
                &master("DTSTART;TZID=Europe/Paris:20261005T090000"),
            )
            .as_deref(),
            Some("20261102T090000")
        );
    }

    #[test]
    fn the_same_zone_is_kept_as_written() {
        assert_eq!(
            rid_for_master(
                &email("RECURRENCE-ID;TZID=W. Europe Standard Time:20261102T090000"),
                &master("DTSTART;TZID=W. Europe Standard Time:20261005T090000"),
            )
            .as_deref(),
            Some("20261102T090000")
        );
        assert_eq!(
            rid_for_master(
                &email("RECURRENCE-ID:20261102T080000Z"),
                &master("DTSTART:20261005T080000Z"),
            )
            .as_deref(),
            Some("20261102T080000Z")
        );
    }

    #[test]
    fn a_zoned_occurrence_becomes_utc_for_a_utc_series() {
        assert_eq!(
            rid_for_master(
                &email("RECURRENCE-ID;TZID=America/New_York:20261102T090000"),
                &master("DTSTART:20261005T130000Z"),
            )
            .as_deref(),
            Some("20261102T140000Z")
        );
    }

    #[test]
    fn an_all_day_series_takes_the_date() {
        assert_eq!(
            rid_for_master(
                &email("RECURRENCE-ID;VALUE=DATE:20261102"),
                &master("DTSTART;VALUE=DATE:20261005"),
            )
            .as_deref(),
            Some("20261102")
        );
    }

    #[test]
    fn a_date_for_a_timed_series_or_no_occurrence_is_none() {
        assert_eq!(
            rid_for_master(
                &email("RECURRENCE-ID;VALUE=DATE:20261102"),
                &master("DTSTART:20261005T080000Z"),
            ),
            None
        );
        assert_eq!(
            rid_for_master(
                &email("SUMMARY:Standup"),
                &master("DTSTART:20261005T080000Z")
            ),
            None
        );
    }

    // The same rules, written against an email with an alarm-free event and
    // a series with an alarm whose trigger must not be read as its start.

    fn occurrence_email(rid_line: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:series-1\r\n\
             {rid_line}\r\nDTSTART:20261110T080000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    }

    fn alarmed_master(start_line: &str) -> String {
        format!(
            "BEGIN:VEVENT\r\nUID:series-1\r\n{start_line}\r\nRRULE:FREQ=WEEKLY\r\n\
             BEGIN:VALARM\r\nTRIGGER;VALUE=DATE-TIME:20200101T000000Z\r\nEND:VALARM\r\nEND:VEVENT\r\n"
        )
    }

    #[test]
    fn a_utc_recurrence_id_takes_the_series_zone() {
        let email = occurrence_email("RECURRENCE-ID:20261110T080000Z");
        let series = alarmed_master("DTSTART;TZID=Europe/Paris:20261103T090000");
        assert_eq!(
            rid_for_master(&email, &series).as_deref(),
            Some("20261110T090000")
        );
    }

    #[test]
    fn a_zoned_recurrence_id_becomes_utc_for_a_utc_series() {
        let email = occurrence_email("RECURRENCE-ID;TZID=\"Europe/Paris\":20261110T090000");
        let series = alarmed_master("DTSTART:20261103T080000Z");
        assert_eq!(
            rid_for_master(&email, &series).as_deref(),
            Some("20261110T080000Z")
        );
    }

    #[test]
    fn the_same_zone_keeps_the_wall_time_and_another_zone_converts() {
        let series = alarmed_master("DTSTART;TZID=America/New_York:20261103T090000");
        let same = occurrence_email("RECURRENCE-ID;TZID=America/New_York:20261110T090000");
        assert_eq!(
            rid_for_master(&same, &series).as_deref(),
            Some("20261110T090000")
        );
        let other = occurrence_email("RECURRENCE-ID;TZID=Europe/Paris:20261110T150000");
        assert_eq!(
            rid_for_master(&other, &series).as_deref(),
            Some("20261110T090000")
        );
    }

    #[test]
    fn an_all_day_series_takes_a_date() {
        let series = alarmed_master("DTSTART;VALUE=DATE:20261103");
        let email = occurrence_email("RECURRENCE-ID;VALUE=DATE:20261110");
        assert_eq!(rid_for_master(&email, &series).as_deref(), Some("20261110"));
        // A date can't name an occurrence of a timed series.
        let timed = alarmed_master("DTSTART:20261103T080000Z");
        assert_eq!(rid_for_master(&email, &timed), None);
    }

    #[test]
    fn a_floating_recurrence_id_stays_floating_and_the_series_needs_one() {
        let series = alarmed_master("DTSTART:20261103T090000");
        let email = occurrence_email("RECURRENCE-ID:20261110T090000");
        assert_eq!(
            rid_for_master(&email, &series).as_deref(),
            Some("20261110T090000")
        );
        // The whole series has no RECURRENCE-ID to convert.
        let whole = super::super::tests::ZIMBRA;
        assert_eq!(rid_for_master(whole, &series), None);
    }
}
