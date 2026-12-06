//! Reading an event in Evolution Data Server and saving the user's answer to
//! it: the calendar is where an invitation is answered when Google delivers
//! the reply (see the invite-answer-sync design).
//!
//! The D-Bus calls follow EDS 3.62's `org.gnome.evolution.dataserver.Calendar`
//! interface (`src/private/org.gnome.evolution.dataserver.Calendar.xml`):
//! - `GetObject(s uid, s rid) -> s`: an empty rid is the whole series, which
//!   a cached backend hands back as one VCALENDAR holding the master and its
//!   detached occurrences. An ordinary occurrence of a series isn't stored,
//!   so asking for it by rid finds nothing: [`occurrence_from_master`] makes
//!   it. A missing object is the GError `E_CAL_CLIENT_ERROR_OBJECT_NOT_FOUND`
//!   (code 1 of `e-cal-client-error-quark`), whose domain EDS never registers
//!   with GDBus, so it arrives under GLib's generic name for it:
//!   `org.gtk.GDBus.UnmappedGError.Quark._e_2dcal_2dclient_2derror_2dquark.Code1`
//!   (`g_dbus_error_encode_gerror`: each byte that isn't alphanumeric becomes
//!   `_` and two hex digits).
//! - `GetObjectList(s sexp) -> as`, here with `(uid? "<uid>")`.
//! - `ModifyObjects(as ics, s mod_type, u opflags)`: `mod_type` is *text*,
//!   the `ECalObjModType` flag nicks joined by `:` (`e-data-cal.c` reads them
//!   with `g_flags_get_value_by_nick`). `E_CAL_OBJ_MOD_THIS` (1 << 0) is
//!   `this` and `E_CAL_OBJ_MOD_ALL` (0x07) is `all`. opflags stay 0
//!   (`E_CAL_OPERATION_FLAG_NONE`): never `DISABLE_ITIP_MESSAGE`, as the
//!   server is what tells the organizer.
//! - `Refresh()`, which only schedules a refresh (`ecmb_refresh_sync`), and
//!   the `Online` (b) property, read through `org.freedesktop.DBus.Properties.Get`.
//!
//! Reads are bounded at 25 seconds each, inside the 30 seconds a caller
//! waits for a meeting to reach the calendar.

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use super::eds::{call, remote_message, CALENDAR_IFACE, FACTORY_IFACE, FACTORY_PATH};
use crate::mail::invite::fold;
use chrono::{Datelike, Timelike};

/// How much of a recurring meeting a save changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EventScope {
    /// The one occurrence (or a meeting that doesn't repeat).
    This,
    /// The whole series.
    All,
}

impl EventScope {
    /// The `mod_type` text `ModifyObjects` takes: an `ECalObjModType` nick.
    fn mod_type(self) -> &'static str {
        match self {
            EventScope::This => "this",
            EventScope::All => "all",
        }
    }
}

/// A calendar in Evolution Data Server, or a stand-in for the tests.
/// Every method blocks: call them off the UI thread.
pub(crate) trait CalendarStore: Send + Sync {
    /// Whether the calendar can reach its server now.
    fn online(&self, source_uid: &str) -> Result<bool, String>;
    /// Ask the calendar to fetch what changed on its server. EDS only
    /// schedules it: Ok is "queued", not "fetched", so a caller waiting for
    /// an event polls `get` within its own deadline. An error (EDS refuses
    /// in Power Saver or on a metered network) doesn't mean the event is
    /// missing.
    fn refresh(&self, source_uid: &str) -> Result<(), String>;
    /// Master (rid None) or one occurrence; Ok(None) when absent.
    fn get(&self, source_uid: &str, uid: &str, rid: Option<&str>)
        -> Result<Option<String>, String>;
    /// Stored detached exceptions of a series (VEVENT texts with RECURRENCE-ID).
    fn exceptions(&self, source_uid: &str, uid: &str) -> Result<Vec<String>, String>;
    /// Save a changed VEVENT.
    fn modify(&self, source_uid: &str, ics: &str, scope: EventScope) -> Result<(), String>;

    /// One occurrence of the series `uid`, as a VEVENT to answer and save
    /// with [`EventScope::This`]: the stored detached exception when there
    /// is one, else the occurrence made from the master. `rid` is the
    /// RECURRENCE-ID value in the master's DTSTART form. Ok(None) when the
    /// series isn't there.
    ///
    /// This takes up to two reads, each bounded on its own (and each with an
    /// `Open` that may go to the server). The master isn't read once
    /// `deadline` has passed: that is an error, so a caller's wait stays
    /// bounded by its own budget. The first read can still run past it.
    fn get_occurrence(
        &self,
        source_uid: &str,
        uid: &str,
        rid: &str,
        deadline: std::time::Instant,
    ) -> Result<Option<String>, String> {
        if let Some(stored) = self.get(source_uid, uid, Some(rid))? {
            return Ok(Some(stored));
        }
        if std::time::Instant::now() >= deadline {
            return Err(crate::i18n::i18n(
                "timed out reading the meeting from the calendar",
            ));
        }
        match self.get(source_uid, uid, None)? {
            Some(master) => occurrence_from_master(&master, rid).map(Some),
            None => Ok(None),
        }
    }
}

/// The calendars of Evolution Data Server on the session bus.
pub(crate) struct EdsStore;

impl CalendarStore for EdsStore {
    fn online(&self, source_uid: &str) -> Result<bool, String> {
        with_calendar(source_uid, |conn, (bus, path, _)| {
            let reply = call(
                conn,
                (bus, path, "org.freedesktop.DBus.Properties"),
                "Get",
                Some((CALENDAR_IFACE, "Online").to_variant()),
                10_000,
            )?;
            let (value,): (glib::Variant,) = reply
                .get()
                .ok_or_else(|| format!("unexpected reply to Get: {}", reply.type_()))?;
            value
                .get::<bool>()
                .ok_or_else(|| format!("unexpected Online value: {}", value.type_()))
        })
    }

    fn refresh(&self, source_uid: &str) -> Result<(), String> {
        with_calendar(source_uid, |conn, calendar| {
            call(conn, calendar, "Refresh", None, 60_000).map(|_| ())
        })
    }

    fn get(
        &self,
        source_uid: &str,
        uid: &str,
        rid: Option<&str>,
    ) -> Result<Option<String>, String> {
        with_calendar(source_uid, |conn, (bus, path, iface)| {
            let reply = conn.call_sync(
                Some(bus),
                path,
                iface,
                "GetObject",
                Some(&(uid, rid.unwrap_or("")).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                READ_TIMEOUT_MS,
                gio::Cancellable::NONE,
            );
            let reply = match reply {
                Ok(reply) => reply,
                Err(e) if is_not_found(&e) => return Ok(None),
                Err(e) => return Err(remote_message(&e.to_string())),
            };
            let (ics,): (String,) = reply
                .get()
                .ok_or_else(|| format!("unexpected reply to GetObject: {}", reply.type_()))?;
            Ok(pick_event(&ics, rid.is_none()))
        })
    }

    fn exceptions(&self, source_uid: &str, uid: &str) -> Result<Vec<String>, String> {
        with_calendar(source_uid, |conn, calendar| {
            let reply = call(
                conn,
                calendar,
                "GetObjectList",
                Some((uid_query(uid),).to_variant()),
                READ_TIMEOUT_MS,
            )?;
            let (objects,): (Vec<String>,) = reply
                .get()
                .ok_or_else(|| format!("unexpected reply to GetObjectList: {}", reply.type_()))?;
            Ok(objects
                .iter()
                .flat_map(|o| vevents(o))
                .filter(|e| property(e, "RECURRENCE-ID").is_some())
                .collect())
        })
    }

    fn modify(&self, source_uid: &str, ics: &str, scope: EventScope) -> Result<(), String> {
        with_calendar(source_uid, |conn, calendar| {
            call(
                conn,
                calendar,
                "ModifyObjects",
                Some((vec![ics.to_string()], scope.mod_type(), 0u32).to_variant()),
                60_000,
            )
            .map(|_| ())
        })
    }
}

/// How long one read may take: a cache miss goes to the server.
const READ_TIMEOUT_MS: i32 = 25_000;

/// Open the calendar `source_uid`, run `f` on it, and close it again.
fn with_calendar<T>(
    source_uid: &str,
    f: impl FnOnce(&gio::DBusConnection, (&str, &str, &str)) -> Result<T, String>,
) -> Result<T, String> {
    let dest = crate::contacts::calendar_factory_dest()
        .ok_or_else(|| "Evolution Data Server is not available".to_string())?;
    let conn = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .map_err(|e| e.to_string())?;
    let reply = call(
        &conn,
        (&dest, FACTORY_PATH, FACTORY_IFACE),
        "OpenCalendar",
        Some((source_uid,).to_variant()),
        30_000,
    )?;
    let (path, bus): (String, String) = reply
        .get()
        .ok_or_else(|| format!("unexpected reply to OpenCalendar: {}", reply.type_()))?;
    let calendar = (bus.as_str(), path.as_str(), CALENDAR_IFACE);
    // A remote calendar may go to its server for this.
    call(&conn, calendar, "Open", None, 60_000)?;
    let result = f(&conn, calendar);
    let _ = call(&conn, calendar, "Close", None, 5_000);
    result
}

/// GLib's name for a GError EDS sends without registering its domain:
/// `E_CAL_CLIENT_ERROR` ("e-cal-client-error-quark"), `OBJECT_NOT_FOUND`.
const NOT_FOUND_ERROR: &str =
    "org.gtk.GDBus.UnmappedGError.Quark._e_2dcal_2dclient_2derror_2dquark.Code1";

fn is_not_found(error: &glib::Error) -> bool {
    gio::DBusError::remote_error(error).is_some_and(|name| name == NOT_FOUND_ERROR)
}

/// The S-expression for every stored component of one meeting, quoted as
/// `e_sexp_encode_string` does.
fn uid_query(uid: &str) -> String {
    let mut quoted = String::with_capacity(uid.len() + 2);
    for c in uid.chars() {
        if matches!(c, '"' | '\\' | '\'') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    format!("(uid? \"{quoted}\")")
}

/// The VEVENT a `GetObject` reply holds: the master (no RECURRENCE-ID) when
/// asking for the series, else the first.
fn pick_event(ics: &str, master: bool) -> Option<String> {
    let events = vevents(ics);
    if master {
        events
            .iter()
            .find(|e| property(e, "RECURRENCE-ID").is_none())
            .or(events.first())
            .cloned()
    } else {
        events.into_iter().next()
    }
}

/// Each top-level VEVENT in `ics`, byte for byte (a VALARM inside one stays
/// in it).
fn vevents(ics: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = None;
    let mut depth = 0usize;
    let mut offset = 0;
    for physical in ics.split_inclusive('\n') {
        let line = physical.trim_end_matches(['\r', '\n']);
        if line.eq_ignore_ascii_case("BEGIN:VEVENT") && start.is_none() {
            start = Some(offset);
            depth = 0;
        } else if start.is_some() && starts_with_ci(line, "BEGIN:") {
            depth += 1;
        } else if start.is_some() && starts_with_ci(line, "END:") {
            if depth == 0 && line.eq_ignore_ascii_case("END:VEVENT") {
                let begin = start.take().unwrap_or(offset);
                out.push(ics[begin..offset + physical.len()].to_string());
            } else {
                depth = depth.saturating_sub(1);
            }
        }
        offset += physical.len();
    }
    out
}

/// The first value of the property `name` of the event itself (not of an
/// alarm in it), unfolded.
fn property(vevent: &str, name: &str) -> Option<String> {
    logical_lines(vevent)
        .into_iter()
        .filter(|l| !l.in_alarm)
        .find_map(|l| {
            let (prop, rest) = split_name(&l.text);
            if !prop.eq_ignore_ascii_case(name) {
                return None;
            }
            let colon = value_colon(rest)?;
            Some(rest[colon + 1..].to_string())
        })
}

/// The user's PARTSTAT on `vevent`: from the first ATTENDEE whose address is
/// one of `addresses`. No PARTSTAT parameter is `NEEDS-ACTION`, RFC 5545's
/// default, which callers treat as unanswered. None when the user isn't a
/// guest.
pub(crate) fn my_partstat(vevent: &str, addresses: &[String]) -> Option<String> {
    logical_lines(vevent)
        .into_iter()
        .filter(|l| !l.in_alarm)
        .find_map(|l| {
            let attendee = Prop::attendee(&l.text)?;
            if !attendee.is_one_of(addresses) {
                return None;
            }
            Some(
                attendee
                    .param("PARTSTAT")
                    .map(|v| unquote(v).to_ascii_uppercase())
                    .unwrap_or_else(|| "NEEDS-ACTION".to_string()),
            )
        })
}

/// `vevent` with the user's answer: `partstat` on every ATTENDEE line whose
/// address is one of `addresses`, an RSVP there set to FALSE, and
/// `SCHEDULE-AGENT=CLIENT` (RFC 6638) on those lines and on ORGANIZER: Hylki
/// emails the REPLY itself, so the server is told not to send one too. A
/// server takes an attendee's reply from ORGANIZER's SCHEDULE-AGENT in the
/// attendee's copy; EDS's own client scheduling marks both, and so does this.
/// Every other byte stays as it was; a changed line is unfolded and folded
/// again. An error when the user isn't a guest.
///
/// The marker stays on the stored event. A later answer given through a
/// client that leaves the reply to the server — GNOME Calendar's reply
/// buttons on a Google calendar, say — then reaches no organizer unless that
/// client sets SCHEDULE-AGENT back to SERVER (or drops it) when it answers.
pub(crate) fn with_my_partstat(
    vevent: &str,
    addresses: &[String],
    partstat: &str,
) -> Result<String, String> {
    if partstat.is_empty()
        || !partstat
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(format!("not a participation status: {partstat:?}"));
    }
    let mut out = String::with_capacity(vevent.len() + 32);
    let mut changed = false;
    for line in logical_lines(vevent) {
        let prop = (!line.in_alarm).then(|| Prop::parse(&line.text)).flatten();
        match prop {
            Some(attendee)
                if attendee.name.eq_ignore_ascii_case("ATTENDEE")
                    && attendee.is_one_of(addresses) =>
            {
                changed = true;
                push_folded(&mut out, &attendee.answered(partstat), line.ending);
            }
            Some(organizer) if organizer.name.eq_ignore_ascii_case("ORGANIZER") => {
                push_folded(&mut out, &organizer.client_scheduled(), line.ending);
            }
            _ => out.push_str(line.original),
        }
    }
    if changed {
        Ok(out)
    } else {
        Err("you aren't on this meeting's guest list".to_string())
    }
}

/// One content line, unfolded, with the bytes it came from.
struct LogicalLine<'a> {
    /// The physical lines, terminators and all.
    original: &'a str,
    /// Without the line breaks and the continuation spaces.
    text: String,
    /// The first physical line's terminator: `\r\n`, `\n` or none at the end.
    ending: &'a str,
    /// Inside a VALARM, whose ATTENDEE is who an email alarm goes to.
    in_alarm: bool,
}

fn logical_lines(ics: &str) -> Vec<LogicalLine<'_>> {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut offset = 0;
    for physical in ics.split_inclusive('\n') {
        let continues = physical.starts_with([' ', '\t']);
        match spans.last_mut() {
            Some((_, end)) if continues => *end = offset + physical.len(),
            _ => spans.push((offset, offset + physical.len())),
        }
        offset += physical.len();
    }
    let mut alarms = 0usize;
    spans
        .into_iter()
        .map(|(start, end)| {
            let original = &ics[start..end];
            let mut text = String::with_capacity(original.len());
            let mut ending = "";
            for (i, physical) in original.split_inclusive('\n').enumerate() {
                let body = physical.trim_end_matches('\n').trim_end_matches('\r');
                if i == 0 {
                    ending = &physical[body.len()..];
                    text.push_str(body);
                } else {
                    text.push_str(&body[1..]);
                }
            }
            if text.eq_ignore_ascii_case("BEGIN:VALARM") {
                alarms += 1;
            }
            let in_alarm = alarms > 0;
            if text.eq_ignore_ascii_case("END:VALARM") {
                alarms = alarms.saturating_sub(1);
            }
            LogicalLine {
                original,
                text,
                ending,
                in_alarm,
            }
        })
        .collect()
}

/// A content line taken apart only as far as editing needs: the name as
/// written, each parameter's text as written, and the value.
struct Prop<'a> {
    name: &'a str,
    params: Vec<&'a str>,
    value: &'a str,
}

impl<'a> Prop<'a> {
    fn attendee(line: &'a str) -> Option<Self> {
        Self::parse(line).filter(|p| p.name.eq_ignore_ascii_case("ATTENDEE"))
    }

    fn parse(line: &'a str) -> Option<Self> {
        let (name, rest) = split_name(line);
        let colon = value_colon(rest)?;
        let params = split_unquoted(&rest[..colon], ';')
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect();
        Some(Prop {
            name,
            params,
            value: &rest[colon + 1..],
        })
    }

    fn is_one_of(&self, addresses: &[String]) -> bool {
        let mine = bare_address(self.value);
        !mine.is_empty()
            && addresses
                .iter()
                .any(|a| bare_address(a).eq_ignore_ascii_case(mine))
    }

    fn param(&self, name: &str) -> Option<&'a str> {
        self.params.iter().find_map(|p| {
            let (key, value) = p.split_once('=')?;
            key.trim().eq_ignore_ascii_case(name).then_some(value)
        })
    }

    /// The line with another value, the name and parameters as they were.
    fn with_value(&self, value: &str) -> String {
        self.renamed(self.name, value)
    }

    /// The line under another name, with these parameters and `value`.
    fn renamed(&self, name: &str, value: &str) -> String {
        let mut line = name.to_string();
        for param in &self.params {
            line.push(';');
            line.push_str(param);
        }
        line.push(':');
        line.push_str(value);
        line
    }

    /// The line with PARTSTAT set and SCHEDULE-AGENT=CLIENT (each added at
    /// the end when absent) and any RSVP set to FALSE; the other parameters
    /// keep their text and order. The marker persists on the event: see
    /// [`with_my_partstat`].
    fn answered(&self, partstat: &str) -> String {
        let mut line = self.name.to_string();
        let mut has_partstat = false;
        let mut has_agent = false;
        for param in &self.params {
            line.push(';');
            match param.split_once('=') {
                Some((key, _)) if key.trim().eq_ignore_ascii_case("PARTSTAT") => {
                    has_partstat = true;
                    line.push_str(key);
                    line.push('=');
                    line.push_str(partstat);
                }
                Some((key, _)) if key.trim().eq_ignore_ascii_case("RSVP") => {
                    line.push_str(key);
                    line.push_str("=FALSE");
                }
                Some((key, _)) if key.trim().eq_ignore_ascii_case("SCHEDULE-AGENT") => {
                    has_agent = true;
                    line.push_str(key);
                    line.push_str("=CLIENT");
                }
                _ => line.push_str(param),
            }
        }
        if !has_partstat {
            line.push_str(";PARTSTAT=");
            line.push_str(partstat);
        }
        if !has_agent {
            line.push_str(";SCHEDULE-AGENT=CLIENT");
        }
        line.push(':');
        line.push_str(self.value);
        line
    }

    /// The line with SCHEDULE-AGENT=CLIENT, in place of a value already
    /// there or added at the end; the other parameters keep their text and
    /// order. Persists on the event: see [`with_my_partstat`].
    fn client_scheduled(&self) -> String {
        let mut line = self.name.to_string();
        let mut has_agent = false;
        for param in &self.params {
            line.push(';');
            match param.split_once('=') {
                Some((key, _)) if key.trim().eq_ignore_ascii_case("SCHEDULE-AGENT") => {
                    has_agent = true;
                    line.push_str(key);
                    line.push_str("=CLIENT");
                }
                _ => line.push_str(param),
            }
        }
        if !has_agent {
            line.push_str(";SCHEDULE-AGENT=CLIENT");
        }
        line.push(':');
        line.push_str(self.value);
        line
    }
}

/// Write `text` folded, ending as the line it replaces did. A last line with
/// no break of its own still folds with CRLF.
fn push_folded(out: &mut String, text: &str, ending: &str) {
    let folded = fold(text);
    if ending == "\n" {
        out.push_str(&folded.replace("\r\n ", "\n "));
    } else {
        out.push_str(&folded);
    }
    out.push_str(ending);
}

/// How a DATE or DATE-TIME property is written: the occurrence of a series
/// must use the same form as its DTSTART (RFC 5545 3.8.4.4).
#[derive(Debug, PartialEq, Eq)]
enum TimeForm {
    Date,
    Utc,
    /// Local time in a TZID, or floating (None).
    Local(Option<String>),
}

impl TimeForm {
    fn of(prop: &Prop) -> Self {
        let is_date = prop
            .param("VALUE")
            .is_some_and(|v| unquote(v).eq_ignore_ascii_case("DATE"));
        if is_date || prop.value.trim().len() == 8 {
            TimeForm::Date
        } else if prop.value.trim().ends_with(['Z', 'z']) {
            TimeForm::Utc
        } else {
            TimeForm::Local(prop.param("TZID").map(|t| unquote(t).to_string()))
        }
    }

    fn parse(&self, value: &str) -> Option<chrono::NaiveDateTime> {
        let value = value.trim();
        match self {
            TimeForm::Date => (value.len() == 8)
                .then(|| chrono::NaiveDate::parse_from_str(value, "%Y%m%d").ok())
                .flatten()
                .and_then(|d| d.and_hms_opt(0, 0, 0)),
            TimeForm::Utc => value
                .strip_suffix(['Z', 'z'])
                .and_then(|v| chrono::NaiveDateTime::parse_from_str(v, "%Y%m%dT%H%M%S").ok()),
            TimeForm::Local(_) => {
                chrono::NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").ok()
            }
        }
    }

    fn format(&self, at: chrono::NaiveDateTime) -> String {
        match self {
            TimeForm::Date => at.format("%Y%m%d").to_string(),
            TimeForm::Utc => at.format("%Y%m%dT%H%M%SZ").to_string(),
            TimeForm::Local(_) => at.format("%Y%m%dT%H%M%S").to_string(),
        }
    }
}

/// The UTC instant a DATE-TIME value names, when its form carries a zone:
/// a TZID is resolved through the time zone database. A floating time has
/// no instant of its own, and a DATE is a whole day: None.
fn instant_utc(form: &TimeForm, value: &str) -> Option<chrono::NaiveDateTime> {
    match form {
        TimeForm::Utc => form.parse(value),
        TimeForm::Local(Some(tzid)) => {
            let wall = form.parse(value)?;
            let tz = glib::TimeZone::from_identifier(Some(tzid))?;
            let dt = glib::DateTime::new(
                &tz,
                wall.year(),
                wall.month() as i32,
                wall.day() as i32,
                wall.hour() as i32,
                wall.minute() as i32,
                wall.second() as f64,
            )
            .ok()?;
            chrono::DateTime::from_timestamp(dt.to_unix(), 0).map(|d| d.naive_utc())
        }
        TimeForm::Date | TimeForm::Local(None) => None,
    }
}

/// Whether an EXDATE `value`, written in `written`, calls off the occurrence
/// `rid` of a series whose DTSTART form is `form` (its value, parsed, `at`).
/// The two may be written differently (UTC against a TZID, or the same zone
/// spelled another way): what counts is the instant they name.
fn same_occurrence(
    written: &TimeForm,
    value: &str,
    form: &TimeForm,
    rid: &str,
    at: chrono::NaiveDateTime,
) -> bool {
    // A DATE excludes the whole day, whatever form the other side uses.
    if matches!(written, TimeForm::Date) {
        return written.parse(value).map(|d| d.date()) == Some(at.date());
    }
    // The same representation, including a TZID spelled in another case.
    let same_form = written == form
        || matches!(
            (written, form),
            (TimeForm::Local(Some(a)), TimeForm::Local(Some(b))) if a.eq_ignore_ascii_case(b)
        );
    if same_form {
        return written.parse(value) == Some(at);
    }
    // Different timed representations: the same instant is the same slot.
    match (instant_utc(written, value), instant_utc(form, rid)) {
        (Some(excluded), Some(occurrence)) => excluded == occurrence,
        _ => false,
    }
}

/// The occurrence `rid` of the series `master`, as EDS stores a detached
/// one: the master's VEVENT with RECURRENCE-ID `rid` (in DTSTART's form,
/// with its parameters), DTSTART at `rid`, DTEND moved with it (a DURATION
/// is kept), and no RRULE, RDATE, EXRULE or EXDATE. Everything else, the
/// attendees and alarms included, is the master's, byte for byte.
///
/// `master` is one VEVENT, as `get` returns it, not a VCALENDAR: a
/// VTIMEZONE's DTSTART and RRULE would be edited too, so text holding a
/// VCALENDAR or VTIMEZONE is refused.
///
/// Since EDS stores whatever is saved with [`EventScope::This`] as a new
/// detached occurrence on the server, a `rid` that can't be one is an error:
/// - written another way than DTSTART (a date for a date-time, UTC for a
///   TZID time…);
/// - a master that doesn't repeat (no RRULE or RDATE), or is already an
///   occurrence;
/// - before the series starts;
/// - listed in the series' EXDATE (called off by the organizer);
/// - at another time of day than DTSTART (a UTC time converted with the
///   wrong offset), unless the master has an RDATE or its RRULE sets
///   BYHOUR, BYMINUTE or BYSECOND.
pub(crate) fn occurrence_from_master(master: &str, rid: &str) -> Result<String, String> {
    let lines = logical_lines(master);
    let named = |line: &LogicalLine, name: &str| {
        !line.in_alarm && split_name(&line.text).0.eq_ignore_ascii_case(name)
    };
    if lines.iter().any(|l| {
        l.text.eq_ignore_ascii_case("BEGIN:VCALENDAR")
            || l.text.eq_ignore_ascii_case("BEGIN:VTIMEZONE")
    }) {
        return Err("expected one VEVENT, not a whole calendar".to_string());
    }
    if lines.iter().any(|l| named(l, "RECURRENCE-ID")) {
        return Err("that is already one occurrence, not a series".to_string());
    }
    let has_rdate = lines.iter().any(|l| named(l, "RDATE"));
    let rule = lines
        .iter()
        .find(|l| named(l, "RRULE"))
        .and_then(|l| Prop::parse(&l.text))
        .map(|p| p.value.to_string());
    if rule.is_none() && !has_rdate {
        return Err("the meeting doesn't repeat".to_string());
    }
    let rule_sets_time = rule.as_deref().is_some_and(|r| {
        r.split(';').any(|part| {
            let key = part.split('=').next().unwrap_or("").trim();
            ["BYHOUR", "BYMINUTE", "BYSECOND"]
                .iter()
                .any(|k| key.eq_ignore_ascii_case(k))
        })
    });
    let start_line = lines
        .iter()
        .find(|l| named(l, "DTSTART"))
        .ok_or_else(|| "the series has no start".to_string())?;
    let start = Prop::parse(&start_line.text).ok_or_else(|| "unreadable DTSTART".to_string())?;
    let form = TimeForm::of(&start);
    let first = form
        .parse(start.value)
        .ok_or_else(|| format!("unreadable DTSTART {:?}", start.value))?;
    let at = form.parse(rid).ok_or_else(|| {
        format!("occurrence {rid:?} isn't written like the series start {form:?}")
    })?;
    if at < first {
        return Err(format!("occurrence {rid:?} is before the series starts"));
    }
    if form != TimeForm::Date && at.time() != first.time() && !has_rdate && !rule_sets_time {
        return Err(format!(
            "occurrence {rid:?} isn't at the series' time of day {:?}",
            start.value
        ));
    }
    // Called off by the organizer: saving it would bring it back.
    let excluded = lines
        .iter()
        .filter(|l| named(l, "EXDATE"))
        .filter_map(|l| Prop::parse(&l.text))
        .any(|exdate| {
            let written = TimeForm::of(&exdate);
            exdate
                .value
                .split(',')
                .any(|value| same_occurrence(&written, value, &form, rid, at))
        });
    if excluded {
        return Err(format!("occurrence {rid:?} was cancelled by the organizer"));
    }
    let shift = at - first;

    let mut out = String::with_capacity(master.len() + 64);
    for line in &lines {
        if line.in_alarm {
            out.push_str(line.original);
            continue;
        }
        let name = split_name(&line.text).0.to_ascii_uppercase();
        match name.as_str() {
            "RRULE" | "RDATE" | "EXRULE" | "EXDATE" => {}
            "DTSTART" => {
                let between = if line.ending.is_empty() {
                    "\r\n"
                } else {
                    line.ending
                };
                push_folded(&mut out, &start.with_value(rid.trim()), between);
                push_folded(
                    &mut out,
                    &start.renamed("RECURRENCE-ID", rid.trim()),
                    line.ending,
                );
            }
            "DTEND" => {
                let end = Prop::parse(&line.text).ok_or_else(|| "unreadable DTEND".to_string())?;
                if TimeForm::of(&end) != form {
                    return Err("DTEND isn't written like DTSTART".to_string());
                }
                let last = form
                    .parse(end.value)
                    .ok_or_else(|| format!("unreadable DTEND {:?}", end.value))?;
                push_folded(
                    &mut out,
                    &end.with_value(&form.format(last + shift)),
                    line.ending,
                );
            }
            _ => out.push_str(line.original),
        }
    }
    Ok(out)
}

/// `mailto:Someone@Example.org` → `Someone@Example.org`.
fn bare_address(value: &str) -> &str {
    let value = value.trim();
    match value.get(..7) {
        Some(scheme) if scheme.eq_ignore_ascii_case("mailto:") => value[7..].trim(),
        _ => value,
    }
}

/// The property name, and what follows it (`;params:value` or `:value`).
fn split_name(line: &str) -> (&str, &str) {
    let end = line.find([';', ':']).unwrap_or(line.len());
    (&line[..end], &line[end..])
}

/// Where the value starts in `;params:value`: the first colon outside quotes.
fn value_colon(rest: &str) -> Option<usize> {
    let mut quoted = false;
    for (i, c) in rest.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ':' if !quoted => return Some(i),
            _ => {}
        }
    }
    None
}

/// Split on `sep` outside double quotes.
fn split_unquoted(text: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut quoted = false;
    let mut start = 0;
    for (i, c) in text.char_indices() {
        match c {
            '"' => quoted = !quoted,
            c if c == sep && !quoted => {
                out.push(&text[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&text[start..]);
    out
}

fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value)
}

fn starts_with_ci(line: &str, prefix: &str) -> bool {
    line.get(..prefix.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
}

#[cfg(test)]
pub(crate) use fake::{FakeOp, FakeStore};

#[cfg(test)]
mod fake {
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::sync::Mutex;

    use super::{property, vevents, CalendarStore, EventScope};

    /// One `CalendarStore` method, to make it fail or to find it in `calls`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub(crate) enum FakeOp {
        Online,
        Refresh,
        Get,
        Exceptions,
        Modify,
    }

    /// A save the code under test made.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct Modified {
        pub(crate) source_uid: String,
        pub(crate) ics: String,
        pub(crate) scope: EventScope,
    }

    type Key = (String, String, Option<String>);

    #[derive(Default)]
    struct State {
        offline: HashSet<String>,
        events: HashMap<Key, String>,
        /// Events that reach the calendar on its next refresh.
        pending: HashMap<String, Vec<(Key, String)>>,
        failures: HashMap<FakeOp, String>,
        /// One-shot failures, used before the lasting one, first queued first.
        once: HashMap<FakeOp, VecDeque<String>>,
        /// Every call: the method and the calendar asked.
        calls: Vec<(FakeOp, String)>,
        refreshes: Vec<String>,
        gets: Vec<Key>,
        modified: Vec<Modified>,
    }

    /// An in-memory calendar store: scripted events, online state and
    /// failures; a record of refreshes, reads and saves. A save also updates
    /// the stored event, so a later `get` sees it. Calendars are online
    /// unless set offline.
    #[derive(Default)]
    pub(crate) struct FakeStore {
        state: Mutex<State>,
    }

    impl FakeStore {
        pub(crate) fn new() -> Self {
            Self::default()
        }

        fn state(&self) -> std::sync::MutexGuard<'_, State> {
            self.state.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// Store `ics` (a VEVENT) in `source_uid`, keyed by its own UID and
        /// RECURRENCE-ID.
        pub(crate) fn with_event(self, source_uid: &str, ics: &str) -> Self {
            self.put(source_uid, ics);
            self
        }

        /// `ics` appears in `source_uid` on its next refresh.
        pub(crate) fn appearing_on_refresh(self, source_uid: &str, ics: &str) -> Self {
            let key = key(source_uid, ics);
            self.state()
                .pending
                .entry(source_uid.to_string())
                .or_default()
                .push((key, ics.to_string()));
            self
        }

        pub(crate) fn offline(self, source_uid: &str) -> Self {
            self.set_online(source_uid, false);
            self
        }

        /// Make `op` fail with `message` until `succeed` is called.
        pub(crate) fn failing(self, op: FakeOp, message: &str) -> Self {
            self.fail(op, message);
            self
        }

        pub(crate) fn put(&self, source_uid: &str, ics: &str) {
            let key = key(source_uid, ics);
            self.state().events.insert(key, ics.to_string());
        }

        pub(crate) fn set_online(&self, source_uid: &str, online: bool) {
            let mut state = self.state();
            if online {
                state.offline.remove(source_uid);
            } else {
                state.offline.insert(source_uid.to_string());
            }
        }

        pub(crate) fn fail(&self, op: FakeOp, message: &str) {
            self.state().failures.insert(op, message.to_string());
        }

        /// Make the next call of `op` fail with `message`. Queue several to
        /// fail the first n calls, each with its own message.
        pub(crate) fn failing_once(self, op: FakeOp, message: &str) -> Self {
            self.fail_once(op, message);
            self
        }

        pub(crate) fn fail_once(&self, op: FakeOp, message: &str) {
            self.state()
                .once
                .entry(op)
                .or_default()
                .push_back(message.to_string());
        }

        /// Every call made, failed ones too: (method, calendar), oldest first.
        pub(crate) fn calls(&self) -> Vec<(FakeOp, String)> {
            self.state().calls.clone()
        }

        pub(crate) fn succeed(&self, op: FakeOp) {
            self.state().failures.remove(&op);
        }

        /// Every save, oldest first.
        pub(crate) fn modified(&self) -> Vec<Modified> {
            self.state().modified.clone()
        }

        /// The calendars refreshed, oldest first.
        pub(crate) fn refreshes(&self) -> Vec<String> {
            self.state().refreshes.clone()
        }

        /// Every `get`: (source, uid, rid), oldest first.
        pub(crate) fn gets(&self) -> Vec<(String, String, Option<String>)> {
            self.state().gets.clone()
        }

        /// Log the call, then fail it if a failure is scripted.
        fn check(&self, op: FakeOp, source_uid: &str) -> Result<(), String> {
            let mut state = self.state();
            state.calls.push((op, source_uid.to_string()));
            if let Some(message) = state.once.get_mut(&op).and_then(VecDeque::pop_front) {
                return Err(message);
            }
            match state.failures.get(&op) {
                Some(message) => Err(message.clone()),
                None => Ok(()),
            }
        }
    }

    fn key(source_uid: &str, ics: &str) -> Key {
        let event = vevents(ics)
            .into_iter()
            .next()
            .unwrap_or_else(|| ics.to_string());
        (
            source_uid.to_string(),
            property(&event, "UID").unwrap_or_default(),
            property(&event, "RECURRENCE-ID"),
        )
    }

    impl CalendarStore for FakeStore {
        fn online(&self, source_uid: &str) -> Result<bool, String> {
            self.check(FakeOp::Online, source_uid)?;
            Ok(!self.state().offline.contains(source_uid))
        }

        fn refresh(&self, source_uid: &str) -> Result<(), String> {
            self.check(FakeOp::Refresh, source_uid)?;
            let mut state = self.state();
            state.refreshes.push(source_uid.to_string());
            for (key, ics) in state.pending.remove(source_uid).unwrap_or_default() {
                state.events.insert(key, ics);
            }
            Ok(())
        }

        fn get(
            &self,
            source_uid: &str,
            uid: &str,
            rid: Option<&str>,
        ) -> Result<Option<String>, String> {
            let key = (
                source_uid.to_string(),
                uid.to_string(),
                rid.map(str::to_string),
            );
            self.state().gets.push(key.clone());
            self.check(FakeOp::Get, source_uid)?;
            let state = self.state();
            if let Some(found) = state.events.get(&key) {
                return Ok(Some(found.clone()));
            }
            if rid.is_some() {
                return Ok(None);
            }
            // No series stored: EDS hands back the first instance it holds.
            Ok(state
                .events
                .iter()
                .filter(|((s, u, _), _)| s == source_uid && u == uid)
                .min_by(|a, b| a.0.cmp(b.0))
                .map(|(_, ics)| ics.clone()))
        }

        fn exceptions(&self, source_uid: &str, uid: &str) -> Result<Vec<String>, String> {
            self.check(FakeOp::Exceptions, source_uid)?;
            let state = self.state();
            let mut found: Vec<(&Key, &String)> = state
                .events
                .iter()
                .filter(|((s, u, r), _)| s == source_uid && u == uid && r.is_some())
                .collect();
            found.sort();
            Ok(found.into_iter().map(|(_, ics)| ics.clone()).collect())
        }

        fn modify(&self, source_uid: &str, ics: &str, scope: EventScope) -> Result<(), String> {
            self.check(FakeOp::Modify, source_uid)?;
            self.state().modified.push(Modified {
                source_uid: source_uid.to_string(),
                ics: ics.to_string(),
                scope,
            });
            self.put(source_uid, ics);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "me@example.org";

    fn me() -> Vec<String> {
        vec![ME.to_string()]
    }

    fn event(attendees: &str) -> String {
        format!(
            "BEGIN:VEVENT\r\nUID:meeting-1@example.net\r\nSEQUENCE:3\r\n\
             DTSTART:20261120T150000Z\r\nSUMMARY:Planning\r\n\
             ORGANIZER;CN=Organizer:mailto:organizer@example.net\r\n\
             {attendees}END:VEVENT\r\n"
        )
    }

    /// `event` as Hylki writes it back: the organizer told that Hylki sends
    /// the reply (RFC 6638 takes an attendee's reply from ORGANIZER).
    fn client(event: String) -> String {
        event.replace(
            "ORGANIZER;CN=Organizer:",
            "ORGANIZER;CN=Organizer;SCHEDULE-AGENT=CLIENT:",
        )
    }

    #[test]
    fn set_partstat_changes_only_mine() {
        let before = event(
            "ATTENDEE;CN=Other;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:other@example.net\r\n\
             ATTENDEE;CN=Me;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:Me@Example.org\r\n",
        );
        let after = with_my_partstat(&before, &me(), "ACCEPTED").unwrap();
        assert_eq!(
            after,
            client(event(&format!(
                "ATTENDEE;CN=Other;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:other@example.net\r\n{}\r\n",
                fold(
                    "ATTENDEE;CN=Me;PARTSTAT=ACCEPTED;RSVP=FALSE;SCHEDULE-AGENT=CLIENT:\
                     mailto:Me@Example.org"
                )
            )))
        );
    }

    #[test]
    fn set_partstat_keeps_other_params_and_folding() {
        // Folded mid-parameter, with a quoted CN holding a comma and a colon,
        // SENT-BY, an X- parameter, and a lower-case parameter name.
        let mine = "ATTENDEE;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;partstat=NEEDS-ACTION;\r\n \
                    RSVP=TRUE;CN=\"Doe, Jane: Ops\";SENT-BY=\"mailto:assistant@example.org\";\r\n \
                    X-NUM-GUESTS=0;X-RESPONSE-COMMENT=\"\u{e9}t\u{e9}\":mailto:me@example.org\r\n";
        // Someone else's folded line must come through byte for byte.
        let other = "ATTENDEE;CN=\"Smith, Sam\";PARTSTAT=TENTATIVE;RSVP=TRUE;X-NUM-GUESTS=0:m\r\n \
                     ailto:sam@example.net\r\n";
        let before = event(&format!("{other}{mine}"));
        let after = with_my_partstat(&before, &me(), "DECLINED").unwrap();

        let expected_line = "ATTENDEE;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;partstat=DECLINED;\
                             RSVP=FALSE;CN=\"Doe, Jane: Ops\";SENT-BY=\"mailto:assistant@example.org\";\
                             X-NUM-GUESTS=0;X-RESPONSE-COMMENT=\"\u{e9}t\u{e9}\";SCHEDULE-AGENT=CLIENT:\
                             mailto:me@example.org";
        assert_eq!(
            after,
            client(event(&format!("{other}{}\r\n", fold(expected_line))))
        );
        for physical in after.split("\r\n") {
            assert!(physical.len() <= 75, "{physical:?} is over 75 octets");
        }
        let unfolded = after.replace("\r\n ", "");
        assert!(unfolded.contains(expected_line), "{unfolded}");
    }

    #[test]
    fn folding_never_splits_a_character() {
        let name = "\u{e9}".repeat(60);
        let before = event(&format!(
            "ATTENDEE;CN=\"{name}\";PARTSTAT=NEEDS-ACTION:mailto:me@example.org\r\n"
        ));
        let after = with_my_partstat(&before, &me(), "TENTATIVE").unwrap();
        for physical in after.split("\r\n") {
            assert!(physical.len() <= 75);
        }
        assert!(after.replace("\r\n ", "").contains(&format!(
            "CN=\"{name}\";PARTSTAT=TENTATIVE;SCHEDULE-AGENT=CLIENT:"
        )));
    }

    #[test]
    fn a_missing_partstat_is_added_and_line_feeds_are_kept() {
        let before = "BEGIN:VEVENT\nUID:x\nATTENDEE;CN=Me:MAILTO:me@example.org\nEND:VEVENT\n";
        let after = with_my_partstat(before, &me(), "ACCEPTED").unwrap();
        assert_eq!(
            after,
            "BEGIN:VEVENT\nUID:x\nATTENDEE;CN=Me;PARTSTAT=ACCEPTED;SCHEDULE-AGENT=CLIENT:MAILTO:me@example.\n \
             org\nEND:VEVENT\n"
        );
    }

    #[test]
    fn an_alarm_attendee_is_left_alone() {
        let before = event(
            "ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:me@example.org\r\n\
             BEGIN:VALARM\r\nACTION:EMAIL\r\nATTENDEE:mailto:me@example.org\r\nEND:VALARM\r\n",
        );
        let after = with_my_partstat(&before, &me(), "ACCEPTED").unwrap();
        assert!(after.contains(
            "ATTENDEE;PARTSTAT=ACCEPTED;SCHEDULE-AGENT=CLIENT:mailto:me@example.org\r\n"
        ));
        assert!(after.contains("\r\nATTENDEE:mailto:me@example.org\r\nEND:VALARM"));
    }

    #[test]
    fn no_matching_attendee_is_error() {
        let before = event("ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:other@example.net\r\n");
        assert!(with_my_partstat(&before, &me(), "ACCEPTED").is_err());
        assert!(with_my_partstat(&event(""), &me(), "ACCEPTED").is_err());
        // Being the organizer isn't being a guest.
        let organizer = vec!["organizer@example.net".to_string()];
        assert!(with_my_partstat(&event(""), &organizer, "ACCEPTED").is_err());
    }

    #[test]
    fn a_bad_partstat_is_error() {
        let before = event("ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:me@example.org\r\n");
        assert!(with_my_partstat(&before, &me(), "ACCEPTED;RSVP=TRUE").is_err());
        assert!(with_my_partstat(&before, &me(), "").is_err());
    }

    #[test]
    fn sequence_unchanged() {
        let before = event("ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:me@example.org\r\n");
        let after = with_my_partstat(&before, &me(), "ACCEPTED").unwrap();
        assert_eq!(property(&after, "SEQUENCE").as_deref(), Some("3"));
        assert_eq!(
            after,
            client(before.replace(
                "PARTSTAT=NEEDS-ACTION",
                "PARTSTAT=ACCEPTED;SCHEDULE-AGENT=CLIENT"
            ))
        );
    }

    /// Hylki emails the REPLY itself, so what it writes tells the server not
    /// to send one too (RFC 6638 SCHEDULE-AGENT=CLIENT): on the ORGANIZER line
    /// and the user's ATTENDEE line, as EDS's own client scheduling does,
    /// replacing a value already there, other parameters kept; the other
    /// attendees are left alone.
    #[test]
    fn the_written_answer_tells_the_server_hylki_sends_the_reply() {
        let before = event(
            "ATTENDEE;PARTSTAT=NEEDS-ACTION;SCHEDULE-AGENT=SERVER:mailto:other@example.net\r\n\
             ATTENDEE;CN=Me;schedule-agent=SERVER;PARTSTAT=NEEDS-ACTION;X-NUM-GUESTS=0:mailto:me@example.org\r\n\
             ATTENDEE;PARTSTAT=TENTATIVE:mailto:team@example.net\r\n",
        );
        let after = with_my_partstat(&before, &me(), "ACCEPTED").unwrap();
        let mine = "ATTENDEE;CN=Me;schedule-agent=CLIENT;PARTSTAT=ACCEPTED;X-NUM-GUESTS=0:\
                    mailto:me@example.org";
        assert_eq!(
            after,
            client(event(&format!(
                "ATTENDEE;PARTSTAT=NEEDS-ACTION;SCHEDULE-AGENT=SERVER:mailto:other@example.net\r\n\
                 {}\r\n\
                 ATTENDEE;PARTSTAT=TENTATIVE:mailto:team@example.net\r\n",
                fold(mine)
            )))
        );
        // On the organizer and the user's line, nowhere else.
        assert_eq!(after.matches("CLIENT").count(), 2);
    }

    /// An ORGANIZER that names a scheduling agent already, folded, with a
    /// quoted CN, gets CLIENT in its place and keeps everything else.
    #[test]
    fn the_organizer_is_told_too_whatever_it_said() {
        let organizer =
            "ORGANIZER;CN=\"Lee, Organizer\";Schedule-Agent=SERVER;SENT-BY=\"mailto:as\r\n \
                         sistant@example.net\":mailto:organizer@example.net\r\n";
        let before = format!(
            "BEGIN:VEVENT\r\nUID:x\r\n{organizer}\
             ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:me@example.org\r\nEND:VEVENT\r\n"
        );
        let after = with_my_partstat(&before, &me(), "DECLINED").unwrap();
        let expected = "ORGANIZER;CN=\"Lee, Organizer\";Schedule-Agent=CLIENT;\
                        SENT-BY=\"mailto:assistant@example.net\":mailto:organizer@example.net";
        assert_eq!(
            after,
            format!(
                "BEGIN:VEVENT\r\nUID:x\r\n{}\r\n\
                 ATTENDEE;PARTSTAT=DECLINED;SCHEDULE-AGENT=CLIENT:mailto:me@example.org\r\n\
                 END:VEVENT\r\n",
                fold(expected)
            )
        );
        // Not a guest: nothing is written, the organizer included.
        assert!(with_my_partstat(
            &before.replace("me@example.org", "other@example.net"),
            &me(),
            "DECLINED"
        )
        .is_err());
    }

    #[test]
    fn my_partstat_reads_needs_action_as_none_answer() {
        let pending = event("ATTENDEE;CN=Me;RSVP=TRUE:mailto:me@example.org\r\n");
        assert_eq!(
            my_partstat(&pending, &me()).as_deref(),
            Some("NEEDS-ACTION")
        );
        let explicit = event("ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:me@example.org\r\n");
        assert_eq!(
            my_partstat(&explicit, &me()).as_deref(),
            Some("NEEDS-ACTION")
        );
        let accepted = event("ATTENDEE;PARTSTAT=accepted:mailto:ME@example.org\r\n");
        assert_eq!(my_partstat(&accepted, &me()).as_deref(), Some("ACCEPTED"));
        let folded = event("ATTENDEE;CN=Me;PARTSTAT=TENTA\r\n TIVE:mailto:me@example.org\r\n");
        assert_eq!(my_partstat(&folded, &me()).as_deref(), Some("TENTATIVE"));
        assert_eq!(my_partstat(&event(""), &me()), None);
    }

    #[test]
    fn a_series_reply_yields_its_master_and_exceptions() {
        let master = "BEGIN:VEVENT\r\nUID:s\r\nRRULE:FREQ=WEEKLY\r\n\
                      BEGIN:VALARM\r\nACTION:DISPLAY\r\nEND:VALARM\r\nEND:VEVENT\r\n";
        let moved = "BEGIN:VEVENT\r\nUID:s\r\nRECURRENCE-ID:20261127T150000Z\r\nEND:VEVENT\r\n";
        let calendar =
            format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{moved}{master}END:VCALENDAR\r\n");
        assert_eq!(
            vevents(&calendar),
            vec![moved.to_string(), master.to_string()]
        );
        assert_eq!(pick_event(&calendar, true).as_deref(), Some(master));
        assert_eq!(pick_event(moved, false).as_deref(), Some(moved));
        assert_eq!(pick_event("", true), None);
    }

    #[test]
    fn the_uid_query_is_quoted() {
        assert_eq!(uid_query("abc@x"), "(uid? \"abc@x\")");
        assert_eq!(uid_query("a\"b\\c"), "(uid? \"a\\\"b\\\\c\")");
    }

    #[test]
    fn scopes_are_ecalobjmod_nicks() {
        assert_eq!(EventScope::This.mod_type(), "this");
        assert_eq!(EventScope::All.mod_type(), "all");
    }

    #[test]
    fn fake_store_records_scope() {
        let master = event("ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:me@example.org\r\n");
        let store = FakeStore::new().with_event("cal", &master);
        let found = store
            .get("cal", "meeting-1@example.net", None)
            .unwrap()
            .unwrap();
        let answered = with_my_partstat(&found, &me(), "ACCEPTED").unwrap();
        store.modify("cal", &answered, EventScope::All).unwrap();
        store.modify("cal", &answered, EventScope::This).unwrap();
        let scopes: Vec<EventScope> = store.modified().iter().map(|m| m.scope).collect();
        assert_eq!(scopes, vec![EventScope::All, EventScope::This]);
        assert_eq!(store.modified()[0].source_uid, "cal");
        assert_eq!(store.modified()[0].ics, answered);
        // The save is what a later read sees.
        let reread = store
            .get("cal", "meeting-1@example.net", None)
            .unwrap()
            .unwrap();
        assert_eq!(my_partstat(&reread, &me()).as_deref(), Some("ACCEPTED"));
        assert_eq!(store.gets().len(), 2);
    }

    /// Asked for the series of a meeting it holds only occurrences of, EDS
    /// hands back one of them (`pick_event` falls back to the first VEVENT),
    /// and so does the fake: code that wants the series must look.
    #[test]
    fn fake_store_hands_back_an_occurrence_for_a_missing_series() {
        let later = "BEGIN:VEVENT\r\nUID:s\r\nRECURRENCE-ID:20261204T150000Z\r\nEND:VEVENT\r\n";
        let first = "BEGIN:VEVENT\r\nUID:s\r\nRECURRENCE-ID:20261127T150000Z\r\nEND:VEVENT\r\n";
        let store = FakeStore::new()
            .with_event("cal", later)
            .with_event("cal", first);
        assert_eq!(store.get("cal", "s", None), Ok(Some(first.to_string())));
        assert_eq!(store.get("cal", "other", None), Ok(None));
        assert_eq!(store.get("elsewhere", "s", None), Ok(None));
        // A stored series is still what the series read finds.
        let master = "BEGIN:VEVENT\r\nUID:s\r\nRRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\n";
        store.put("cal", master);
        assert_eq!(store.get("cal", "s", None), Ok(Some(master.to_string())));
    }

    #[test]
    fn fake_store_scripts_online_refresh_exceptions_and_failures() {
        let moved = "BEGIN:VEVENT\r\nUID:s\r\nRECURRENCE-ID:20261127T150000Z\r\nEND:VEVENT\r\n";
        let master = "BEGIN:VEVENT\r\nUID:s\r\nRRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\n";
        let store = FakeStore::new()
            .offline("cal")
            .appearing_on_refresh("cal", master)
            .with_event("cal", moved)
            .failing(FakeOp::Modify, "the server said no");
        assert_eq!(store.online("cal"), Ok(false));
        assert_eq!(store.online("other"), Ok(true));
        store.set_online("cal", true);
        assert_eq!(store.online("cal"), Ok(true));

        // Before the series arrives, its read finds the lone occurrence.
        assert_eq!(store.get("cal", "s", None), Ok(Some(moved.to_string())));
        store.refresh("cal").unwrap();
        assert_eq!(store.refreshes(), vec!["cal".to_string()]);
        assert_eq!(store.get("cal", "s", None), Ok(Some(master.to_string())));
        assert_eq!(
            store.get("cal", "s", Some("20261127T150000Z")),
            Ok(Some(moved.to_string()))
        );
        assert_eq!(store.exceptions("cal", "s"), Ok(vec![moved.to_string()]));

        assert_eq!(
            store.modify("cal", master, EventScope::All),
            Err("the server said no".to_string())
        );
        assert!(store.modified().is_empty());
        store.succeed(FakeOp::Modify);
        assert!(store.modify("cal", master, EventScope::All).is_ok());
    }

    #[derive(Debug, Clone, Copy)]
    struct CalClientError;

    impl glib::error::ErrorDomain for CalClientError {
        fn domain() -> glib::Quark {
            glib::Quark::from_str("e-cal-client-error-quark")
        }
        fn code(self) -> i32 {
            1 // E_CAL_CLIENT_ERROR_OBJECT_NOT_FOUND
        }
        fn from(code: i32) -> Option<Self> {
            (code == 1).then_some(CalClientError)
        }
    }

    #[test]
    fn the_not_found_name_is_glibs_own_encoding() {
        let error = glib::Error::new(CalClientError, "Object not found");
        assert_eq!(gio::DBusError::encode_gerror(&error), NOT_FOUND_ERROR);
        assert_eq!(
            NOT_FOUND_ERROR,
            "org.gtk.GDBus.UnmappedGError.Quark._e_2dcal_2dclient_2derror_2dquark.Code1"
        );
        let remote = gio::DBusError::new_for_dbus_error(NOT_FOUND_ERROR, "Object not found");
        assert!(is_not_found(&remote));
        let other = gio::DBusError::new_for_dbus_error(
            "org.gtk.GDBus.UnmappedGError.Quark._e_2dcal_2dclient_2derror_2dquark.Code0",
            "No such calendar",
        );
        assert!(!is_not_found(&other));
    }

    #[test]
    fn a_last_line_without_a_break_folds_with_crlf() {
        let long = "x".repeat(80);
        let before = format!("BEGIN:VEVENT\r\nUID:x\r\nATTENDEE;CN={long}:mailto:me@example.org");
        let after = with_my_partstat(&before, &me(), "ACCEPTED").unwrap();
        let expected = format!(
            "ATTENDEE;CN={long};PARTSTAT=ACCEPTED;SCHEDULE-AGENT=CLIENT:mailto:me@example.org"
        );
        assert_eq!(
            after,
            format!("BEGIN:VEVENT\r\nUID:x\r\n{}", fold(&expected))
        );
        assert!(!after.ends_with('\n'));
        for physical in after.split("\r\n") {
            assert!(physical.len() <= 75);
        }
    }

    fn series(start: &str, end: &str, extra: &str) -> String {
        format!(
            "BEGIN:VEVENT\r\nUID:s@example.net\r\nSEQUENCE:2\r\n{start}\r\n{end}\r\n\
             RRULE:FREQ=WEEKLY;COUNT=10\r\nEXDATE:20261204T150000Z\r\n\
             RDATE:20261230T150000Z\r\nEXRULE:FREQ=MONTHLY\r\nSUMMARY:Weekly\r\n{extra}\
             ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:me@example.org\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\nEND:VEVENT\r\n"
        )
    }

    fn occurrence(rid: &str, start: &str, end: &str, extra: &str) -> String {
        format!(
            "BEGIN:VEVENT\r\nUID:s@example.net\r\nSEQUENCE:2\r\n{start}\r\n{rid}\r\n{end}\r\n\
             SUMMARY:Weekly\r\n{extra}\
             ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:me@example.org\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\nEND:VEVENT\r\n"
        )
    }

    #[test]
    fn an_occurrence_is_made_from_a_utc_master() {
        let master = series("DTSTART:20261120T150000Z", "DTEND:20261120T160000Z", "");
        assert_eq!(
            occurrence_from_master(&master, "20261127T150000Z").unwrap(),
            occurrence(
                "RECURRENCE-ID:20261127T150000Z",
                "DTSTART:20261127T150000Z",
                "DTEND:20261127T160000Z",
                ""
            )
        );
    }

    #[test]
    fn an_all_day_occurrence_keeps_its_date_form() {
        let master = series(
            "DTSTART;VALUE=DATE:20261130",
            "DTEND;VALUE=DATE:20261202",
            "",
        );
        assert_eq!(
            occurrence_from_master(&master, "20261207").unwrap(),
            occurrence(
                "RECURRENCE-ID;VALUE=DATE:20261207",
                "DTSTART;VALUE=DATE:20261207",
                "DTEND;VALUE=DATE:20261209",
                ""
            )
        );
    }

    #[test]
    fn a_tzid_occurrence_keeps_its_zone_and_a_duration_is_kept() {
        let master = series(
            "DTSTART;TZID=Europe/Helsinki:20261120T233000",
            "DURATION:PT1H",
            "",
        );
        assert_eq!(
            occurrence_from_master(&master, "20261127T233000").unwrap(),
            occurrence(
                "RECURRENCE-ID;TZID=Europe/Helsinki:20261127T233000",
                "DTSTART;TZID=Europe/Helsinki:20261127T233000",
                "DURATION:PT1H",
                ""
            )
        );
        let master = series(
            "DTSTART;TZID=\"America/New York\":20261231T230000",
            "DTEND;TZID=\"America/New York\":20270101T003000",
            "",
        );
        assert_eq!(
            occurrence_from_master(&master, "20270107T230000").unwrap(),
            occurrence(
                "RECURRENCE-ID;TZID=\"America/New York\":20270107T230000",
                "DTSTART;TZID=\"America/New York\":20270107T230000",
                "DTEND;TZID=\"America/New York\":20270108T003000",
                ""
            )
        );
    }

    #[test]
    fn a_mismatched_rid_form_is_error() {
        let utc = series("DTSTART:20261120T150000Z", "DTEND:20261120T160000Z", "");
        assert!(occurrence_from_master(&utc, "20261127").is_err());
        assert!(occurrence_from_master(&utc, "20261127T150000").is_err());
        assert!(occurrence_from_master(&utc, "tomorrow").is_err());
        let day = series(
            "DTSTART;VALUE=DATE:20261130",
            "DTEND;VALUE=DATE:20261201",
            "",
        );
        assert!(occurrence_from_master(&day, "20261207T000000Z").is_err());
        let zoned = series(
            "DTSTART;TZID=Europe/Helsinki:20261120T233000",
            "DTEND;TZID=Europe/Helsinki:20261121T003000",
            "",
        );
        assert!(occurrence_from_master(&zoned, "20261127T213000Z").is_err());
        assert!(occurrence_from_master(&zoned, "20261127").is_err());
        // Already an occurrence, or no start at all.
        let detached = occurrence(
            "RECURRENCE-ID:20261127T150000Z",
            "DTSTART:20261127T150000Z",
            "DTEND:20261127T160000Z",
            "",
        );
        assert!(occurrence_from_master(&detached, "20261127T150000Z").is_err());
        assert!(
            occurrence_from_master("BEGIN:VEVENT\r\nUID:x\r\nEND:VEVENT\r\n", "20261127").is_err()
        );
    }

    #[test]
    fn an_occurrence_not_stored_is_made_from_the_master() {
        let master = series("DTSTART:20261120T150000Z", "DTEND:20261120T160000Z", "");
        let store = FakeStore::new().with_event("cal", &master);
        let found = store
            .get_occurrence("cal", "s@example.net", "20261127T150000Z", later())
            .unwrap()
            .unwrap();
        assert_eq!(
            found,
            occurrence_from_master(&master, "20261127T150000Z").unwrap()
        );
        // Saving it as This is what makes EDS store a detached exception.
        let answered = with_my_partstat(&found, &me(), "DECLINED").unwrap();
        store.modify("cal", &answered, EventScope::This).unwrap();
        assert_eq!(
            store.exceptions("cal", "s@example.net").unwrap(),
            vec![answered]
        );
        assert_eq!(
            store.get_occurrence("cal", "nope", "20261127T150000Z", later()),
            Ok(None)
        );
    }

    #[test]
    fn a_detached_exception_is_preferred() {
        let master = series("DTSTART:20261120T150000Z", "DTEND:20261120T160000Z", "");
        let moved = occurrence(
            "RECURRENCE-ID:20261127T150000Z",
            "DTSTART:20261127T170000Z",
            "DTEND:20261127T180000Z",
            "LOCATION:Elsewhere\r\n",
        );
        let store = FakeStore::new()
            .with_event("cal", &master)
            .with_event("cal", &moved);
        assert_eq!(
            store.get_occurrence("cal", "s@example.net", "20261127T150000Z", later()),
            Ok(Some(moved))
        );
        assert_eq!(
            store.gets(),
            vec![(
                "cal".to_string(),
                "s@example.net".to_string(),
                Some("20261127T150000Z".to_string())
            )]
        );
    }

    #[test]
    fn fake_store_fails_once_then_recovers_and_logs_calls() {
        let store = FakeStore::new()
            .failing_once(FakeOp::Modify, "first")
            .failing_once(FakeOp::Modify, "second");
        let ics = "BEGIN:VEVENT\r\nUID:u\r\nEND:VEVENT\r\n";
        assert_eq!(
            store.modify("cal", ics, EventScope::All),
            Err("first".into())
        );
        assert_eq!(
            store.modify("cal", ics, EventScope::All),
            Err("second".into())
        );
        assert_eq!(store.modify("cal", ics, EventScope::All), Ok(()));
        assert_eq!(store.modified().len(), 1);
        store.online("cal").unwrap();
        store.exceptions("cal", "u").unwrap();
        let ops: Vec<FakeOp> = store.calls().into_iter().map(|(op, _)| op).collect();
        assert_eq!(
            ops,
            vec![
                FakeOp::Modify,
                FakeOp::Modify,
                FakeOp::Modify,
                FakeOp::Online,
                FakeOp::Exceptions
            ]
        );
    }

    fn later() -> std::time::Instant {
        std::time::Instant::now() + std::time::Duration::from_secs(30)
    }

    /// A series with only the given rule lines (no RDATE unless asked).
    fn plain(start: &str, rules: &str) -> String {
        format!(
            "BEGIN:VEVENT\r\nUID:p@example.net\r\n{start}\r\nDURATION:PT1H\r\n{rules}\
             ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:me@example.org\r\nEND:VEVENT\r\n"
        )
    }

    /// An occurrence the organizer called off is listed in the series'
    /// EXDATE: saving it would bring it back as a detached exception.
    #[test]
    fn an_excluded_occurrence_is_error() {
        let master = series("DTSTART:20261120T150000Z", "DTEND:20261120T160000Z", "");
        let err = occurrence_from_master(&master, "20261204T150000Z").unwrap_err();
        assert!(err.contains("cancelled"), "{err}");
        assert!(occurrence_from_master(&master, "20261127T150000Z").is_ok());

        let zoned = plain(
            "DTSTART;TZID=Europe/Paris:20261120T090000",
            "RRULE:FREQ=WEEKLY\r\nEXDATE;TZID=Europe/Paris:20261127T090000,\r\n 20261211T090000\r\n",
        );
        assert!(occurrence_from_master(&zoned, "20261127T090000").is_err());
        assert!(occurrence_from_master(&zoned, "20261211T090000").is_err());
        assert!(occurrence_from_master(&zoned, "20261204T090000").is_ok());

        let all_day = plain(
            "DTSTART;VALUE=DATE:20261120",
            "RRULE:FREQ=WEEKLY\r\nEXDATE;VALUE=DATE:20261127\r\n",
        );
        assert!(occurrence_from_master(&all_day, "20261127").is_err());
        assert!(occurrence_from_master(&all_day, "20261204").is_ok());
    }

    /// EXDATE matches the instant, not the text: a zoned series and a UTC
    /// EXDATE, or the same zone in another case, name the same cancelled
    /// slot. Missing it would resurrect the occurrence.
    #[test]
    fn an_exdate_in_another_form_still_calls_the_occurrence_off() {
        let zoned = plain(
            "DTSTART;TZID=Europe/Paris:20261120T090000",
            "RRULE:FREQ=WEEKLY\r\nEXDATE:20261204T080000Z\r\n",
        );
        // 09:00 Paris in winter is 08:00 UTC.
        assert!(occurrence_from_master(&zoned, "20261204T090000").is_err());
        assert!(occurrence_from_master(&zoned, "20261127T090000").is_ok());

        let lower = plain(
            "DTSTART;TZID=Europe/Paris:20261120T090000",
            "RRULE:FREQ=WEEKLY\r\nEXDATE;TZID=europe/paris:20261204T090000\r\n",
        );
        assert!(occurrence_from_master(&lower, "20261204T090000").is_err());
    }

    #[test]
    fn a_meeting_that_does_not_repeat_has_no_occurrences() {
        let single = plain("DTSTART:20261120T150000Z", "");
        assert!(occurrence_from_master(&single, "20261127T150000Z").is_err());
        assert!(occurrence_from_master(&single, "20261120T150000Z").is_err());
    }

    #[test]
    fn an_occurrence_at_another_time_of_day_is_error() {
        let weekly = plain("DTSTART:20261120T150000Z", "RRULE:FREQ=WEEKLY\r\n");
        // A UTC rid converted with the wrong offset, e.g. across DST.
        assert!(occurrence_from_master(&weekly, "20261127T160000Z").is_err());
        assert!(occurrence_from_master(&weekly, "20261127T150100Z").is_err());
        assert!(occurrence_from_master(&weekly, "20261127T150000Z").is_ok());
        let zoned = plain(
            "DTSTART;TZID=Europe/Helsinki:20261020T100000",
            "RRULE:FREQ=WEEKLY\r\n",
        );
        assert!(occurrence_from_master(&zoned, "20261103T090000").is_err());
        assert!(occurrence_from_master(&zoned, "20261103T100000").is_ok());
    }

    #[test]
    fn an_occurrence_before_the_series_is_error() {
        let weekly = plain("DTSTART:20261120T150000Z", "RRULE:FREQ=WEEKLY\r\n");
        assert!(occurrence_from_master(&weekly, "20261113T150000Z").is_err());
        assert!(occurrence_from_master(&weekly, "20261120T150000Z").is_ok());
    }

    #[test]
    fn an_rdate_or_a_by_time_rule_may_move_the_time_of_day() {
        let rdate = plain("DTSTART:20261120T150000Z", "RDATE:20261127T170000Z\r\n");
        assert!(occurrence_from_master(&rdate, "20261127T170000Z").is_ok());
        let twice = plain(
            "DTSTART:20261120T090000Z",
            "RRULE:FREQ=DAILY;BYHOUR=9,15\r\n",
        );
        assert!(occurrence_from_master(&twice, "20261121T150000Z").is_ok());
        let minutes = plain(
            "DTSTART:20261120T090000Z",
            "RRULE:FREQ=HOURLY;BYMINUTE=0,30\r\n",
        );
        assert!(occurrence_from_master(&minutes, "20261120T093000Z").is_ok());
    }

    #[test]
    fn an_all_day_series_has_no_time_of_day_to_check() {
        let days = plain("DTSTART;VALUE=DATE:20261130", "RRULE:FREQ=WEEKLY\r\n");
        assert!(occurrence_from_master(&days, "20261207").is_ok());
        assert!(occurrence_from_master(&days, "20261208").is_ok());
    }

    #[test]
    fn a_whole_calendar_is_refused() {
        let weekly = plain("DTSTART:20261120T150000Z", "RRULE:FREQ=WEEKLY\r\n");
        let wrapped = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{weekly}END:VCALENDAR\r\n");
        assert!(occurrence_from_master(&wrapped, "20261127T150000Z").is_err());
        let zone = format!(
            "BEGIN:VTIMEZONE\r\nTZID:X\r\nBEGIN:STANDARD\r\nDTSTART:19701025T040000\r\n\
             RRULE:FREQ=YEARLY\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n{weekly}"
        );
        assert!(occurrence_from_master(&zone, "20261127T150000Z").is_err());
    }

    #[test]
    fn a_passed_deadline_skips_the_master_read() {
        let master = series("DTSTART:20261120T150000Z", "DTEND:20261120T160000Z", "");
        let moved = occurrence(
            "RECURRENCE-ID:20261127T150000Z",
            "DTSTART:20261127T170000Z",
            "DTEND:20261127T180000Z",
            "",
        );
        let store = FakeStore::new()
            .with_event("cal", &master)
            .with_event("cal", &moved);
        let past = std::time::Instant::now();
        // A stored exception found by the first read is still returned.
        assert_eq!(
            store.get_occurrence("cal", "s@example.net", "20261127T150000Z", past),
            Ok(Some(moved))
        );
        store
            .get_occurrence("cal", "s@example.net", "20261204T150000Z", past)
            .expect_err("timed out");
        // Two reads by rid, none for the master.
        assert_eq!(store.gets().len(), 2);
        assert!(store.gets().iter().all(|(_, _, rid)| rid.is_some()));
    }
}
