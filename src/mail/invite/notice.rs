//! Calendar notices: the mail a calendar sends about a meeting that asks
//! nothing of the reader, which an account can have filed out of the Inbox
//! as it arrives (`AccountConfig::file_calendar_notices`).
//!
//! **What counts.** An answer to an invitation (`METHOD:REPLY`), a meeting
//! called off (`METHOD:CANCEL`, or `STATUS:CANCELLED`), an update to a
//! meeting the reader has already answered (`METHOD:REQUEST` with a
//! `SEQUENCE` above 0), and Zoom's "meeting deleted" mail, which carries no
//! calendar part at all.
//!
//! **What never does.** The reader's own answers (a copy kept in the Inbox,
//! or one sent from another device), a notice with words someone wrote in
//! it (an iCalendar `COMMENT`, Google's `X-RESPONSE-COMMENT` on the
//! attendee, a `DESCRIPTION` on an answer, where calendars put "Sorry, I'm
//! away that week", or a line typed in the message's own text beside the
//! calendar part: see [`written_in_body`]), and every invitation still
//! waiting for an answer:
//! a first invitation, an update to a meeting not answered here, a
//! `PUBLISH` or a `COUNTER` proposal. Filing one of those would hide
//! something the reader has to act on.
//!
//! Pure: everything is passed in, so the rules are tested without an app.

use gtk::glib;

use crate::models::Invite;

use super::ics::unfold;

/// Why a message is a calendar notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CalendarNotice {
    /// Someone answered an invitation.
    Reply,
    /// The meeting was called off.
    Cancel,
    /// A meeting the reader already answered was changed.
    Update,
    /// Zoom's mail saying a meeting was deleted.
    ZoomDeleted,
}

/// What the rules look at, gathered from the message, its sender check
/// and the account.
pub(crate) struct NoticeFacts<'a> {
    /// The calendar part the message carries, if any.
    pub(crate) invite: Option<&'a Invite>,
    /// The From: address.
    pub(crate) from_addr: &'a str,
    pub(crate) subject: &'a str,
    /// Every address the account sends as, lowercased.
    pub(crate) own: &'a [String],
    /// The reader has answered this event (see `config::InviteAnswer`).
    pub(crate) answered: bool,
}

/// The kind of calendar notice the message is, or `None` when it is mail
/// that stays in the Inbox.
pub(crate) fn calendar_notice(f: &NoticeFacts) -> Option<CalendarNotice> {
    let is_own = |addr: &str| {
        let addr = addr.trim().to_ascii_lowercase();
        !addr.is_empty() && f.own.contains(&addr)
    };
    if is_own(f.from_addr) {
        return None;
    }
    let Some(invite) = f.invite else {
        return zoom_deleted(f.from_addr, f.subject).then_some(CalendarNotice::ZoomDeleted);
    };
    // Never read (a cached invitation) counts as written: nothing unread
    // is filed away.
    if has_human_text(invite) || invite.written_in_body != Some(false) {
        return None;
    }
    match invite.method.as_str() {
        "REPLY" => {
            // An answer carries one attendee: whoever answered. One of
            // ours sent from another device is still our own answer.
            if invite.attendees.iter().any(|a| is_own(&a.email)) {
                return None;
            }
            Some(CalendarNotice::Reply)
        }
        "CANCEL" => Some(CalendarNotice::Cancel),
        "REQUEST" if invite.cancelled => Some(CalendarNotice::Cancel),
        "REQUEST" if invite.sequence > 0 && f.answered => Some(CalendarNotice::Update),
        _ => None,
    }
}

/// Zoom's "Meeting deleted" mail: from zoom.us, and the subject says a
/// meeting was deleted. Zoom also mails "deleted" about recordings and
/// files ("Your cloud recording will be deleted in 7 days", "Action
/// required: files will be deleted"), which are warnings to act on, so
/// only the meeting's own receipt counts.
fn zoom_deleted(from_addr: &str, subject: &str) -> bool {
    let domain = from_addr
        .trim()
        .rsplit_once('@')
        .map(|(_, d)| d.to_ascii_lowercase())
        .unwrap_or_default();
    if domain != "zoom.us" && !domain.ends_with(".zoom.us") {
        return false;
    }
    let subject = subject.trim().to_lowercase();
    subject.starts_with("meeting deleted")
        || subject.contains("meeting has been deleted")
        || subject.contains("meeting was deleted")
}

/// Whole lines calendars write as headings and buttons around an event, as
/// they read once the event's own values are taken out (`~`). A line counts
/// only when it is exactly one of these and asks or exclaims nothing: a
/// heading has no `?` or `!`, so "Who?" typed on its own line is someone's
/// question, not the "Who" heading.
const TEMPLATE_LINES: &[&str] = &[
    "~",
    "when",
    "where",
    "who",
    "organizer",
    "organiser",
    "~ organizer",
    "~ organiser",
    "~ creator",
    "guests",
    "~ optional",
    "attendees",
    "calendar",
    "~ calendar",
    "joining info",
    "join with google meet",
    "join by phone",
    "more phone numbers",
    "view all guest info",
    "view all event details",
    "reply for ~",
    "reply for ~ yes no maybe more options",
    "yes no maybe more options",
    "more options",
    "microsoft teams meeting",
    "join the meeting now",
    "meeting id ~",
    "passcode ~",
    "learn more",
];

/// Sentences calendars write in the text of their mail, in English: the
/// answer line of Google, Outlook and Apple Calendar, Google's footer, and
/// the zone a time is given in. Matched as a run of whole words anywhere in
/// the text, across line breaks (a footer is wrapped), after the event's
/// own values are taken out. Whatever is left of the text after these and
/// the [`TEMPLATE_LINES`] is someone's writing: a sentence a person typed
/// is never one of these, even when each of its words is.
const TEMPLATE_PHRASES: &[&str] = &[
    // Answers.
    "~ has accepted this invitation",
    "~ has declined this invitation",
    "~ has tentatively accepted this invitation",
    "~ accepted your meeting",
    "~ declined your meeting",
    "~ tentatively accepted your meeting",
    "~ has accepted your invitation",
    "~ has declined your invitation",
    "~ has tentatively accepted your invitation",
    "~ has accepted your event invitation",
    "~ has declined your event invitation",
    "~ has tentatively accepted your event invitation",
    // Cancellations and updates.
    "this event has been cancelled and removed from your calendar",
    "this event has been canceled and removed from your calendar",
    "this event has been cancelled",
    "this event has been canceled",
    "this event has been updated",
    "this event has been changed",
    // Google's footer.
    "invitation from google calendar",
    "you are receiving this email because you are an attendee on the event",
    "you are receiving this email because you are subscribed to calendar notifications",
    "to stop receiving these emails go to calendar settings select this calendar and change other notifications",
    "to stop receiving future updates for this event decline this event",
    "forwarding this invitation could allow any recipient to send a response to the organizer be added to the guest list invite others regardless of their own invitation status or modify your rsvp",
    "forwarding this invitation could allow any recipient to send a response to the organizer and be added to the guest list or invite others regardless of their own invitation status or to modify your rsvp",
    "learn more about forwarding invitations",
    "learn more",
];

/// The zones a calendar writes on its time line, and the zone each one
/// names (an identifier the system's database knows, or a fixed offset).
/// Taken out of the line before it is read as one, and used to read the
/// event's start as that line shows it (see [`time_line`]).
const ZONES: &[(&str, &str)] = &[
    ("eastern time us canada", "America/New_York"),
    ("central time us canada", "America/Chicago"),
    ("mountain time us canada", "America/Denver"),
    ("pacific time us canada", "America/Los_Angeles"),
    ("eastern time", "America/New_York"),
    ("central time", "America/Chicago"),
    ("mountain time", "America/Denver"),
    ("pacific time", "America/Los_Angeles"),
    ("atlantic time", "America/Halifax"),
    ("eastern standard time", "-05:00"),
    ("central standard time", "-06:00"),
    ("mountain standard time", "-07:00"),
    ("pacific standard time", "-08:00"),
    ("eastern daylight time", "-04:00"),
    ("central daylight time", "-05:00"),
    ("mountain daylight time", "-06:00"),
    ("pacific daylight time", "-07:00"),
    ("central european time", "Europe/Paris"),
    ("central european standard time", "Europe/Warsaw"),
    ("central european summer time", "+02:00"),
    ("asia kolkata", "Asia/Kolkata"),
    ("australia sydney", "Australia/Sydney"),
    ("british summer time", "+01:00"),
    ("greenwich mean time", "+00:00"),
    ("coordinated universal time", "+00:00"),
];

/// Zone abbreviations, as single words, and the zone each names.
const ZONE_WORDS: &[(&str, &str)] = &[
    ("et", "America/New_York"),
    ("ct", "America/Chicago"),
    ("mt", "America/Denver"),
    ("pt", "America/Los_Angeles"),
    ("est", "-05:00"),
    ("edt", "-04:00"),
    ("cst", "-06:00"),
    ("cdt", "-05:00"),
    ("mst", "-07:00"),
    ("mdt", "-06:00"),
    ("pst", "-08:00"),
    ("pdt", "-07:00"),
    ("cet", "+01:00"),
    ("cest", "+02:00"),
    ("bst", "+01:00"),
    ("gmt", "+00:00"),
    ("utc", "+00:00"),
];

/// Words that name a time: weekdays, months, a.m./p.m. and zone
/// abbreviations. Taken out only on the event's own time line: a day or a
/// time typed on its own ("Monday", "4pm") is someone's note.
const DATE_WORDS: &[&str] = &[
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
    "mon",
    "tue",
    "tues",
    "wed",
    "thu",
    "thur",
    "thurs",
    "fri",
    "sat",
    "sun",
    "january",
    "february",
    "march",
    "april",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
    "jan",
    "feb",
    "mar",
    "apr",
    "jun",
    "jul",
    "aug",
    "sep",
    "sept",
    "oct",
    "nov",
    "dec",
    "am",
    "pm",
    "et",
    "ct",
    "mt",
    "pt",
    "gmt",
    "utc",
    "est",
    "edt",
    "cst",
    "cdt",
    "mst",
    "mdt",
    "pst",
    "pdt",
    "cet",
    "cest",
    "bst",
];

/// Whether the message's own text (`body`, already without quoted history
/// or signature) holds anything a person wrote.
///
/// A line asking or exclaiming something (`?`, `!`) is written: calendars
/// write neither, and "Thursday?" or "Budget review?" is a question even
/// though each word is the event's. Of the other lines, taken out first are
/// the event's own values (title, place, description, names, the zone it is
/// in, never a comment someone typed); then whole [`TEMPLATE_LINES`] and
/// the event's own time line ([`time_line`]); then [`TEMPLATE_PHRASES`]
/// anywhere. A word left over is written text, a bare day, time or number
/// included. Links and addresses are skipped, as are single letters (the
/// "s" of "Ann's").
pub(crate) fn written_in_body(body: &str, ics: &str) -> bool {
    let values = event_values(ics);
    let when = EventTime::read(ics);
    let lines = TEMPLATE_LINES.iter().map(|l| tokens(l)).collect::<Vec<_>>();
    let mut zones = ZONES.iter().map(|(p, _)| tokens(p)).collect::<Vec<_>>();
    zones.sort_by_key(|p| std::cmp::Reverse(p.len()));
    // The zones the message names anywhere: what a time line that names
    // none is read in (Outlook gives its zone once, on the "When" line).
    let mut named: Vec<String> = Vec::new();
    for line in body.lines() {
        for zone in zones_named(line) {
            if !named.contains(&zone) {
                named.push(zone);
            }
        }
    }
    let mut rest: Vec<String> = Vec::new();
    for line in body.lines() {
        let line = line
            .split_whitespace()
            .filter(|t| !t.contains('@') && !t.contains("://") && !t.starts_with("www."))
            .collect::<Vec<_>>()
            .join(" ");
        if line.contains(['?', '!']) {
            return true;
        }
        let toks = squeeze(take_out(tokens(&line), &values));
        if toks.is_empty() || is_template_line(&toks, &lines) {
            continue;
        }
        if when
            .as_ref()
            .is_some_and(|w| time_line(&line, &toks, &zones, w, &named))
        {
            continue;
        }
        rest.extend(toks);
    }
    let mut phrases = TEMPLATE_PHRASES
        .iter()
        .map(|p| tokens(p))
        .collect::<Vec<_>>();
    phrases.sort_by_key(|p| std::cmp::Reverse(p.len()));
    let rest = take_out(squeeze(rest), &phrases);
    rest.iter().any(|t| t != "~")
}

/// The event's own details as the calendar part gives them, as runs of
/// words: its title, place and description, the names of its organizer and
/// attendees (`CN`), and each part of a zone name ("America/New_York" gives
/// "america new york" and "new york"). Never a `COMMENT`, which someone
/// typed, nor the calendar's own fields (`METHOD:REPLY`, `STATUS`), whose
/// values are ordinary words. Longest first, so a title is taken out before
/// a word of it is.
fn event_values(ics: &str) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    for line in unfold(ics) {
        let name = line.name.to_ascii_uppercase();
        if matches!(name.as_str(), "SUMMARY" | "LOCATION" | "DESCRIPTION") {
            let value = line
                .value
                .replace("\\n", " ")
                .replace("\\N", " ")
                .replace("\\,", ",")
                .replace("\\;", ";");
            out.push(tokens(&value));
        }
        if let Some(cn) = line.param("CN") {
            out.push(tokens(cn));
        }
        if let Some(tz) = line.param("TZID").or(line
            .name
            .eq_ignore_ascii_case("TZID")
            .then_some(line.value.as_str()))
        {
            out.push(tokens(tz));
            out.extend(tz.split('/').map(tokens));
        }
    }
    out.retain(|v| !v.is_empty() && v.iter().any(|t| t != "~"));
    out.sort_by_key(|v| std::cmp::Reverse(v.len()));
    out.dedup();
    out
}

/// `text` as lowercased words: runs of letters and digits, without single
/// letters (a single digit stays: "4" is a time someone typed). A
/// template's `~` stays a word of its own.
fn tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '~')
        .filter(|w| w == &"~" || w.chars().count() > 1 || w.chars().all(|c| c.is_ascii_digit()))
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

/// Whether a line (its event values already `~`) is one of
/// [`TEMPLATE_LINES`]. A heading that carries a number ("Meeting ID 123
/// 456") reads with the number as `~`; a line that is nothing but a number
/// is not a heading.
fn is_template_line(toks: &[String], lines: &[Vec<String>]) -> bool {
    if lines.iter().any(|l| l == toks) {
        return true;
    }
    let numbered = squeeze(
        toks.iter()
            .map(|t| {
                if t.chars().all(|c| c.is_ascii_digit()) {
                    "~".to_string()
                } else {
                    t.clone()
                }
            })
            .collect(),
    );
    numbered.iter().any(|t| t != "~") && lines.contains(&numbered)
}

/// A moment as a calendar line shows it: the date, and the clock time
/// (hours and minutes).
type Shown = ((i32, u32, u32), (u32, u32));

/// When the event is, as the time line has to show it.
struct EventTime {
    /// Start and end, in unix seconds; `end` only when it differs.
    start: i64,
    end: Option<i64>,
    all_day: bool,
    /// `DTSTART` as written: the event's wall time in its own zone (or in
    /// UTC, for a `…Z` value). What a line naming no zone is read against.
    written: Shown,
}

impl EventTime {
    fn read(ics: &str) -> Option<EventTime> {
        let inv = super::parse(ics)?;
        let line = unfold(ics)
            .into_iter()
            .find(|l| l.name.eq_ignore_ascii_case("DTSTART"))?;
        let digits: String = line.value.chars().filter(|c| c.is_ascii_digit()).collect();
        let num = |a: usize, b: usize| digits.get(a..b).and_then(|v| v.parse::<u32>().ok());
        let date = (num(0, 4)? as i32, num(4, 6)?, num(6, 8)?);
        let clock = (num(8, 10).unwrap_or(0), num(10, 12).unwrap_or(0));
        if inv.start == 0 && !inv.all_day {
            return None;
        }
        Some(EventTime {
            start: inv.start,
            end: (inv.end > inv.start).then_some(inv.end),
            all_day: inv.all_day,
            written: (date, clock),
        })
    }

    /// The start and end as a line written in one of `zones` shows them;
    /// as written when no zone is known. A zone the system cannot read is
    /// left out.
    fn shown(&self, zones: &[String]) -> Vec<(Shown, Option<Shown>)> {
        if zones.is_empty() {
            let end = self.end.and_then(|end| {
                let ((y, mo, d), (h, mi)) = self.written;
                let at = chrono::NaiveDate::from_ymd_opt(y, mo, d)?.and_hms_opt(h, mi, 0)?
                    + chrono::Duration::seconds(end - self.start);
                use chrono::{Datelike, Timelike};
                Some(((at.year(), at.month(), at.day()), (at.hour(), at.minute())))
            });
            return vec![(self.written, end)];
        }
        let at = |unix: i64, tz: &glib::TimeZone| -> Option<Shown> {
            let dt = glib::DateTime::from_unix_utc(unix)
                .ok()?
                .to_timezone(tz)
                .ok()?;
            Some((
                (dt.year(), dt.month() as u32, dt.day_of_month() as u32),
                (dt.hour() as u32, dt.minute() as u32),
            ))
        };
        zones
            .iter()
            .filter_map(|id| {
                let tz = glib::TimeZone::from_identifier(Some(id))?;
                let start = at(self.start, &tz)?;
                Some((start, self.end.and_then(|e| at(e, &tz))))
            })
            .collect()
    }
}

/// The zones a line names: a zone's name ("Eastern Time"), an abbreviation
/// ("EST") or an offset ("UTC-05:00", "GMT+1"), as identifiers. Outlook
/// writes a zone's standard offset all year round ("(UTC-05:00) Eastern
/// Time" in July), so a line can name two that disagree; either may be the
/// one its times are in.
fn zones_named(line: &str) -> Vec<String> {
    let (line, mut out) = offsets(line);
    let mut toks = tokens(&line);
    let mut phrases = ZONES.to_vec();
    phrases.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
    for (phrase, id) in phrases {
        let run = tokens(phrase);
        let taken = take_out(toks.clone(), std::slice::from_ref(&run));
        if taken != toks {
            out.push(id.to_string());
            toks = taken;
        }
    }
    for (word, id) in ZONE_WORDS {
        if toks.iter().any(|t| t == word) {
            out.push(id.to_string());
        }
    }
    out.dedup();
    out
}

/// The offsets a line writes ("UTC-05:00", "GMT+1", "UTC+05:30"), as
/// `±hh:mm`, and the line without them, so they are not read as times.
fn offsets(line: &str) -> (String, Vec<String>) {
    let chars: Vec<char> = line.chars().collect();
    let lower: Vec<char> = line.to_lowercase().chars().collect();
    if lower.len() != chars.len() {
        return (line.to_string(), Vec::new());
    }
    let mut kept = String::new();
    let mut found = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let word: String = lower[i..(i + 3).min(lower.len())].iter().collect();
        let sign = lower.get(i + 3).and_then(|c| match c {
            '+' => Some('+'),
            '-' | '\u{2212}' | '\u{2013}' => Some('-'),
            _ => None,
        });
        if let (true, Some(sign)) = (word == "utc" || word == "gmt", sign) {
            let mut j = i + 4;
            let hours: String = chars[j..]
                .iter()
                .take_while(|c| c.is_ascii_digit())
                .take(2)
                .collect();
            j += hours.len();
            let mut minutes = "00".to_string();
            if chars.get(j) == Some(&':')
                && chars.get(j + 1).is_some_and(char::is_ascii_digit)
                && chars.get(j + 2).is_some_and(char::is_ascii_digit)
            {
                minutes = chars[j + 1..j + 3].iter().collect();
                j += 3;
            }
            if let Ok(h) = hours.parse::<u32>() {
                found.push(format!("{sign}{h:02}:{minutes}"));
                kept.push(' ');
                i = j;
                continue;
            }
        }
        kept.push(chars[i]);
        i += 1;
    }
    (kept, found)
}

/// The clock times a line writes, in order, as (hour, minute) on a 24-hour
/// clock: "10am", "10:00 AM", "4:30 p.m.", "16:00". A number is a time only
/// with minutes or an a.m./p.m. after it; one before a dash takes the
/// a.m./p.m. of the time after it ("10 – 11am"). A date ("2026-11-26") and
/// a bare number are not times.
fn clock_times(line: &str) -> Vec<(u32, u32)> {
    struct Item {
        h: u32,
        m: u32,
        colon: bool,
        pm: Option<bool>,
        dash_after: bool,
    }
    let s: Vec<char> = line.to_lowercase().chars().collect();
    let starts = |at: usize, word: &str| {
        let w: Vec<char> = word.chars().collect();
        s.get(at..at + w.len()) == Some(&w[..])
            && !s.get(at + w.len()).is_some_and(|c| c.is_alphabetic())
    };
    let mut items: Vec<Item> = Vec::new();
    let mut i = 0;
    while i < s.len() {
        if !s[i].is_ascii_digit() || (i > 0 && (s[i - 1].is_alphanumeric() || s[i - 1] == ':')) {
            i += 1;
            continue;
        }
        let from = i;
        while i < s.len() && s[i].is_ascii_digit() {
            i += 1;
        }
        if i - from > 2 {
            continue;
        }
        let h: u32 = s[from..i].iter().collect::<String>().parse().unwrap_or(99);
        let (mut m, mut colon) = (0, false);
        if s.get(i) == Some(&':')
            && s.get(i + 1).is_some_and(char::is_ascii_digit)
            && s.get(i + 2).is_some_and(char::is_ascii_digit)
            && !s.get(i + 3).is_some_and(char::is_ascii_digit)
        {
            m = s[i + 1..i + 3]
                .iter()
                .collect::<String>()
                .parse()
                .unwrap_or(99);
            colon = true;
            i += 3;
        }
        let mut j = i;
        while s.get(j) == Some(&' ') {
            j += 1;
        }
        let mut pm = None;
        for (word, is_pm) in [("am", false), ("a.m.", false), ("pm", true), ("p.m.", true)] {
            if starts(j, word) {
                pm = Some(is_pm);
                i = j + word.chars().count();
                break;
            }
        }
        let mut k = i;
        while s.get(k) == Some(&' ') {
            k += 1;
        }
        let dash_after = matches!(s.get(k), Some('-' | '\u{2013}' | '\u{2014}'));
        items.push(Item {
            h,
            m,
            colon,
            pm,
            dash_after,
        });
    }
    for n in 1..items.len() {
        if items[n - 1].pm.is_none() && items[n - 1].dash_after {
            items[n - 1].pm = items[n].pm;
        }
    }
    items
        .iter()
        .filter(|t| t.colon || t.pm.is_some())
        .filter_map(|t| {
            let h = match t.pm {
                Some(pm) if (1..=12).contains(&t.h) => t.h % 12 + if pm { 12 } else { 0 },
                Some(_) => return None,
                None if t.h < 24 => t.h,
                None => return None,
            };
            (t.m < 60).then_some((h, t.m))
        })
        .collect()
}

/// The month a word names, 1 to 12.
fn month_of(word: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let short = word.get(..3)?;
    let full = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    let i = MONTHS.iter().position(|m| *m == short)?;
    (word.len() == 3 || word == full[i] || (i == 8 && word == "sept")).then_some(i as u32 + 1)
}

/// Whether a line is the event's own time line, as calendars write it:
/// "Thursday Nov 26, 2026 ⋅ 10am – 11am (Eastern Time - New York)", or
/// Outlook's "When: Thursday, November 26, 2026 10:00 AM-11:00 AM (UTC-05:00)
/// Eastern Time (US & Canada)". Once its zone (and a leading "When") is out,
/// it holds only dates and times, and it shows the event's start as that
/// zone reads it: its year, month and day, and its first time is the start
/// (the second, when there is one, the end). A line naming no zone is read
/// in the zones the message names elsewhere (`named`), or as the event is
/// written when it names none. Anything else is someone's note: a day or a
/// time on its own, another time that day ("4pm – 5pm" proposed instead),
/// or the same time on another day.
fn time_line(
    line: &str,
    toks: &[String],
    zones: &[Vec<String>],
    event: &EventTime,
    named: &[String],
) -> bool {
    let own = zones_named(line);
    // Google names the zone's city too: "(Eastern Time - New York)".
    let mut places: Vec<Vec<String>> = own
        .iter()
        .filter_map(|id| id.rsplit_once('/'))
        .map(|(_, city)| tokens(city))
        .collect();
    places.extend(zones.iter().cloned());
    places.sort_by_key(|p| std::cmp::Reverse(p.len()));
    let toks = take_out(toks.to_vec(), &places);
    let toks = match toks.split_first() {
        Some((first, rest)) if first == "when" => rest,
        _ => &toks[..],
    };
    // Some calendar date lines end with "All day". Accept it only for a
    // date-only event, and only as the line's entire suffix.
    let toks = if event.all_day
        && toks.len() >= 2
        && toks[toks.len() - 2] == "all"
        && toks[toks.len() - 1] == "day"
    {
        &toks[..toks.len() - 2]
    } else {
        toks
    };
    let dated = |t: &String| {
        t == "~" || t.chars().any(|c| c.is_ascii_digit()) || DATE_WORDS.contains(&t.as_str())
    };
    if toks.is_empty() || !toks.iter().all(dated) {
        return false;
    }
    let number = |t: &String| t.parse::<u32>().ok();
    let names_date = |(year, month, day): (i32, u32, u32)| {
        toks.iter().any(|t| number(t) == Some(year as u32))
            && toks
                .iter()
                .any(|t| month_of(t) == Some(month) || number(t) == Some(month))
            && toks.iter().any(|t| number(t) == Some(day))
    };
    let times = clock_times(&offsets(line).0);
    if event.all_day {
        return times.is_empty() && names_date(event.written.0);
    }
    let zones = if own.is_empty() { named } else { &own[..] };
    event.shown(zones).into_iter().any(|(start, end)| {
        times.first() == Some(&start.1)
            && match (times.get(1), end) {
                (Some(shown), Some(end)) => *shown == end.1,
                _ => true,
            }
            && names_date(start.0)
    })
}

/// Every run of `toks` equal to one of `runs` replaced by `~`, longest
/// first. A `~` in a run matches a `~` in the text.
fn take_out(toks: Vec<String>, runs: &[Vec<String>]) -> Vec<String> {
    let mut toks = toks;
    for run in runs {
        let n = run.len();
        if n == 0 {
            continue;
        }
        let mut out = Vec::with_capacity(toks.len());
        let mut i = 0;
        while i < toks.len() {
            if i + n <= toks.len() && toks[i..i + n] == run[..] {
                out.push("~".to_string());
                i += n;
            } else {
                out.push(toks[i].clone());
                i += 1;
            }
        }
        toks = squeeze(out);
    }
    toks
}

/// Runs of `~` read as one.
fn squeeze(toks: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(toks.len());
    for t in toks {
        if t == "~" && out.last().is_some_and(|l| l == "~") {
            continue;
        }
        out.push(t);
    }
    out
}

/// Whether the event carries words a person wrote, rather than only what
/// the calendar filled in.
fn has_human_text(invite: &Invite) -> bool {
    let reply = invite.method == "REPLY";
    let mut in_event = false;
    for line in unfold(&invite.ics) {
        let name = line.name.to_ascii_uppercase();
        match name.as_str() {
            "BEGIN" if line.value.eq_ignore_ascii_case("VEVENT") => in_event = true,
            "END" if line.value.eq_ignore_ascii_case("VEVENT") => in_event = false,
            _ if !in_event => {}
            "COMMENT" if !line.value.trim().is_empty() => return true,
            // On an answer the description is the note sent with it; on
            // a cancellation or an update it is the meeting's own text.
            "DESCRIPTION" if reply && !line.value.trim().is_empty() => return true,
            "ATTENDEE"
                if line
                    .param("X-RESPONSE-COMMENT")
                    .is_some_and(|c| !c.trim().is_empty()) =>
            {
                return true
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::InvitePerson;

    const OWN: &[&str] = &["me@home.example", "alias@work.example"];

    fn own() -> Vec<String> {
        OWN.iter().map(|s| s.to_string()).collect()
    }

    fn invite(method: &str, sequence: i64, extra: &str) -> Invite {
        Invite {
            method: method.to_string(),
            uid: "u1".into(),
            sequence,
            summary: "Planning".into(),
            attendees: vec![InvitePerson {
                email: "ann@else.example".into(),
                ..Default::default()
            }],
            ics: format!(
                "BEGIN:VCALENDAR\r\nMETHOD:{method}\r\nBEGIN:VEVENT\r\nUID:u1\r\n\
                 SEQUENCE:{sequence}\r\n{extra}END:VEVENT\r\nEND:VCALENDAR\r\n"
            ),
            written_in_body: Some(false),
            ..Default::default()
        }
    }

    fn classify(
        inv: Option<&Invite>,
        from: &str,
        subject: &str,
        answered: bool,
    ) -> Option<CalendarNotice> {
        let own = own();
        calendar_notice(&NoticeFacts {
            invite: inv,
            from_addr: from,
            subject,
            own: &own,
            answered,
        })
    }

    #[test]
    fn answers_cancellations_and_answered_updates_are_notices() {
        let from = "ann@else.example";
        let reply = invite("REPLY", 0, "");
        assert_eq!(
            classify(Some(&reply), from, "Accepted: Planning", false),
            Some(CalendarNotice::Reply)
        );
        let cancel = invite("CANCEL", 2, "DESCRIPTION:The weekly planning call\r\n");
        assert_eq!(
            classify(Some(&cancel), from, "Canceled: Planning", false),
            Some(CalendarNotice::Cancel)
        );
        let mut called_off = invite("REQUEST", 1, "STATUS:CANCELLED\r\n");
        called_off.cancelled = true;
        assert_eq!(
            classify(Some(&called_off), from, "Planning", false),
            Some(CalendarNotice::Cancel)
        );
        let update = invite("REQUEST", 3, "DESCRIPTION:Moved to Thursday\r\n");
        assert_eq!(
            classify(Some(&update), from, "Updated invitation: Planning", true),
            Some(CalendarNotice::Update)
        );
    }

    #[test]
    fn zoom_deleted_mail_is_a_notice_and_other_zoom_mail_is_not() {
        assert_eq!(
            classify(None, "no-reply@zoom.us", "Meeting deleted: Planning", false),
            Some(CalendarNotice::ZoomDeleted)
        );
        assert_eq!(
            classify(
                None,
                "no-reply@eu01.zoom.us",
                "Your meeting has been deleted",
                false
            ),
            Some(CalendarNotice::ZoomDeleted)
        );
        assert_eq!(
            classify(
                None,
                "no-reply@zoom.us",
                "Meeting scheduled: Planning",
                false
            ),
            None
        );
        assert_eq!(
            classify(None, "a@notzoom.us", "Meeting deleted", false),
            None
        );
        assert_eq!(
            classify(None, "ann@else.example", "I deleted the file", false),
            None
        );
    }

    #[test]
    fn zoom_warnings_about_deleting_recordings_or_files_stay() {
        for subject in [
            "Your cloud recording will be deleted in 7 days",
            "Your recording has been deleted",
            "Action required: files will be deleted",
            "Recordings of your meeting will be deleted",
        ] {
            assert_eq!(
                classify(None, "no-reply@zoom.us", subject, false),
                None,
                "{subject}"
            );
        }
    }

    #[test]
    fn plain_invitations_stay() {
        let from = "boss@else.example";
        assert_eq!(
            classify(
                Some(&invite("REQUEST", 0, "")),
                from,
                "Invitation: Planning",
                true
            ),
            None
        );
        // An update to a meeting never answered here still asks for one.
        assert_eq!(
            classify(
                Some(&invite("REQUEST", 2, "")),
                from,
                "Updated: Planning",
                false
            ),
            None
        );
        assert_eq!(
            classify(Some(&invite("PUBLISH", 0, "")), from, "Planning", true),
            None
        );
        assert_eq!(
            classify(
                Some(&invite("COUNTER", 1, "")),
                from,
                "New time proposed",
                true
            ),
            None
        );
    }

    #[test]
    fn own_answers_are_never_filed() {
        let reply = invite("REPLY", 0, "");
        assert_eq!(
            classify(Some(&reply), "Me@Home.example", "Accepted: Planning", false),
            None
        );
        let mut mine = invite("REPLY", 0, "");
        mine.attendees[0].email = "alias@work.example".into();
        assert_eq!(
            classify(
                Some(&mine),
                "calendar-notification@google.com",
                "Accepted: Planning",
                false
            ),
            None
        );
        // Our own cancellation, as the organizer, stays too.
        assert_eq!(
            classify(
                Some(&invite("CANCEL", 1, "")),
                "alias@work.example",
                "Canceled",
                false
            ),
            None
        );
    }

    #[test]
    fn notices_with_words_someone_wrote_stay() {
        let from = "ann@else.example";
        let comment = invite("REPLY", 0, "COMMENT:Sorry\\, away that week\r\n");
        assert_eq!(
            classify(Some(&comment), from, "Declined: Planning", false),
            None
        );
        let google = invite(
            "REPLY",
            0,
            "ATTENDEE;PARTSTAT=DECLINED;X-RESPONSE-COMMENT=\"Can we move it?\":mailto:ann@else.example\r\n",
        );
        assert_eq!(
            classify(Some(&google), from, "Declined: Planning", false),
            None
        );
        let outlook = invite("REPLY", 0, "DESCRIPTION:I'll join late.\r\n");
        assert_eq!(
            classify(Some(&outlook), from, "Accepted: Planning", false),
            None
        );
        let cancel_note = invite("CANCEL", 1, "COMMENT:Rescheduling next week\r\n");
        assert_eq!(
            classify(Some(&cancel_note), from, "Canceled: Planning", false),
            None
        );
        // Empty ones are what calendars write anyway.
        let empty = invite("REPLY", 0, "COMMENT:\r\nDESCRIPTION: \r\n");
        assert_eq!(
            classify(Some(&empty), from, "Accepted: Planning", false),
            Some(CalendarNotice::Reply)
        );
    }

    #[test]
    fn a_comment_outside_the_event_is_not_the_event_s() {
        let mut inv = invite("REPLY", 0, "");
        inv.ics = format!("BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nBEGIN:VTIMEZONE\r\nCOMMENT:zone\r\nEND:VTIMEZONE\r\n{}", &inv.ics["BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\n".len()..]);
        assert_eq!(
            classify(Some(&inv), "ann@else.example", "Accepted", false),
            Some(CalendarNotice::Reply)
        );
    }

    /// A Google Calendar answer as it arrives: a text part saying who
    /// answered, the event, and Google's footer, beside the calendar part.
    fn google_reply(typed: &str) -> Vec<u8> {
        let ics = "BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nBEGIN:VEVENT\r\nUID:u1\r\n\
                   SUMMARY:Quarterly planning\r\nSEQUENCE:0\r\n\
                   DTSTART;TZID=America/New_York:20261126T100000\r\n\
                   DTEND;TZID=America/New_York:20261126T110000\r\n\
                   ORGANIZER;CN=Me:mailto:me@home.example\r\n\
                   ATTENDEE;CN=Ann Lee;PARTSTAT=ACCEPTED:mailto:ann@else.example\r\n\
                   END:VEVENT\r\nEND:VCALENDAR\r\n";
        let text = format!(
            "{typed}Ann Lee has accepted this invitation.\r\n\r\n\
             Quarterly planning\r\n\
             Thursday Nov 26, 2026 \u{22c5} 10am \u{2013} 11am (Eastern Time - New York)\r\n\r\n\
             Organizer\r\nMe\r\nme@home.example\r\n\r\n\
             Guests\r\nMe - organizer\r\nAnn Lee\r\nView all guest info\r\n\r\n\
             Invitation from Google Calendar\r\n\r\n\
             You are receiving this email because you are subscribed to calendar \
             notifications. To stop receiving these emails, go to Calendar settings, \
             select this calendar, and change \"Other notifications\".\r\n\r\n\
             Forwarding this invitation could allow any recipient to send a response \
             to the organizer, be added to the guest list, invite others regardless of \
             their own invitation status, or modify your RSVP. Learn more \
             https://support.google.com/calendar/answer/37135#forwarding\r\n"
        );
        format!(
            "From: Ann Lee <ann@else.example>\r\nTo: me@home.example\r\n\
             Subject: Accepted: Quarterly planning\r\nMIME-Version: 1.0\r\n\
             Content-Type: multipart/alternative; boundary=\"b\"\r\n\r\n\
             --b\r\nContent-Type: text/plain; charset=UTF-8\r\n\r\n{text}\r\n\
             --b\r\nContent-Type: text/calendar; charset=UTF-8; method=REPLY\r\n\r\n{ics}\r\n\
             --b--\r\n"
        )
        .into_bytes()
    }

    fn classify_raw(raw: &[u8]) -> Option<CalendarNotice> {
        let inv = crate::mail::invite::detect_raw(raw).expect("an invite");
        classify(
            Some(&inv),
            "ann@else.example",
            "Accepted: Quarterly planning",
            false,
        )
    }

    #[test]
    fn a_calendar_written_body_is_filed() {
        let inv = crate::mail::invite::detect_raw(&google_reply("")).unwrap();
        assert_eq!(inv.written_in_body, Some(false));
        assert_eq!(classify_raw(&google_reply("")), Some(CalendarNotice::Reply));
    }

    #[test]
    fn a_line_typed_in_the_body_keeps_the_notice() {
        for typed in [
            // Each of these words is in some template; the sentence is not.
            "Please change the time\r\n\r\n",
            "No, I will not join the call\r\n\r\n",
            "Yes, I will join the meeting\r\n\r\n",
            "Update the time to 11am\r\n\r\n",
            "Who?\r\n\r\n",
            // A date, a time, a number, punctuation or the event's own
            // words on their own are still someone's note.
            "Thursday?\r\n\r\n",
            "4pm?\r\n\r\n",
            "10am\r\n\r\n",
            "4pm\r\n\r\n",
            "4\r\n\r\n",
            "Monday?\r\n\r\n",
            "Monday\r\n\r\n",
            "12\r\n\r\n",
            "!!\r\n\r\n",
            "Quarterly planning?\r\n\r\n",
            "Ann Lee?\r\n\r\n",
            "Learn more about the budget first\r\n\r\n",
            "Can we start ten minutes late?\r\n\r\n",
            "Sorry\r\n\r\n",
            "\u{05e9}\u{05dc}\u{05d5}\u{05dd}\r\n\r\n",
        ] {
            let raw = google_reply(typed);
            let inv = crate::mail::invite::detect_raw(&raw).unwrap();
            assert_eq!(inv.written_in_body, Some(true), "{typed}");
            assert_eq!(classify_raw(&raw), None, "{typed}");
        }
    }

    #[test]
    fn quoted_history_and_signatures_are_not_written_text() {
        let quoted = "> Can we start late?\r\n\r\n";
        assert_eq!(
            classify_raw(&google_reply(quoted)),
            Some(CalendarNotice::Reply)
        );
    }

    #[test]
    fn an_invite_whose_body_was_never_read_stays() {
        let mut inv = invite("REPLY", 0, "");
        inv.written_in_body = None;
        assert_eq!(
            classify(Some(&inv), "ann@else.example", "Accepted: Planning", false),
            None
        );
    }

    #[test]
    fn the_event_s_own_words_are_not_written_text() {
        let ics = "BEGIN:VEVENT\r\nSUMMARY:Budget review\r\nLOCATION:Room Kestrel\r\n\
                   ATTENDEE;CN=Bo Zhang:mailto:bo@else.example\r\n\
                   COMMENT:typed here\r\nEND:VEVENT\r\n";
        assert!(!written_in_body(
            "Bo Zhang has declined this invitation.\nBudget review\nRoom Kestrel\n",
            ics
        ));
        // A comment's words are not the calendar's: typed in the body too,
        // they still count.
        assert!(written_in_body("typed here", ics));
        assert!(written_in_body("Budget looks wrong", ics));
        // The event's own words asked about are a question.
        assert!(written_in_body("Room Kestrel?", ics));
        assert!(written_in_body("Budget review?", ics));
    }

    #[test]
    fn only_the_event_s_own_time_line_is_taken_out() {
        let ics = "BEGIN:VEVENT\r\nSUMMARY:Planning\r\n\
                   DTSTART;TZID=America/New_York:20261126T100000\r\nEND:VEVENT\r\n";
        // Google's line, Outlook's line, and the day before (a UTC start
        // shown in the reader's zone).
        assert!(!written_in_body(
            "Thursday Nov 26, 2026 \u{22c5} 10am \u{2013} 11am (Eastern Time - New York)",
            ics
        ));
        assert!(!written_in_body(
            "When: Thursday, November 26, 2026 10:00 AM-11:00 AM (UTC-05:00) \
             Eastern Time (US & Canada).",
            ics
        ));
        // Another day, a bare time, a date with no year: someone's note.
        assert!(written_in_body("Thursday Dec 3, 2026 10am", ics));
        assert!(written_in_body("4pm", ics));
        assert!(written_in_body("Nov 26", ics));
        assert!(written_in_body("2026", ics));
    }

    /// An Outlook answer as it arrives: the answer sentence in plain text
    /// and HTML beside the calendar part, which Outlook sends as an
    /// alternative.
    fn outlook_reply(typed: &str) -> Vec<u8> {
        let ics = "BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nPRODID:Microsoft Exchange Server 2010\r\n\
                   BEGIN:VEVENT\r\nUID:u2\r\nSUMMARY;LANGUAGE=en-US:Accepted: Budget review\r\n\
                   SEQUENCE:0\r\nDTSTART:20261126T150000Z\r\nDTEND:20261126T160000Z\r\n\
                   ATTENDEE;PARTSTAT=ACCEPTED;CN=Bo Zhang:mailto:bo@else.example\r\n\
                   LOCATION;LANGUAGE=en-US:Microsoft Teams Meeting\r\n\
                   END:VEVENT\r\nEND:VCALENDAR\r\n";
        let text = format!(
            "{typed}Bo Zhang accepted your meeting.\r\n\r\n\
             When: Thursday, November 26, 2026 10:00 AM-11:00 AM (UTC-05:00) \
             Eastern Time (US & Canada).\r\n"
        );
        let html = format!(
            "<html><body><div>{}</div><p>Bo Zhang accepted your meeting.</p></body></html>",
            typed.trim()
        );
        format!(
            "From: Bo Zhang <bo@else.example>\r\nTo: me@home.example\r\n\
             Subject: Accepted: Budget review\r\nMIME-Version: 1.0\r\n\
             Content-Type: multipart/alternative; boundary=\"b\"\r\n\r\n\
             --b\r\nContent-Type: text/plain; charset=UTF-8\r\n\r\n{text}\r\n\
             --b\r\nContent-Type: text/html; charset=UTF-8\r\n\r\n{html}\r\n\
             --b\r\nContent-Type: text/calendar; charset=UTF-8; method=REPLY\r\n\r\n{ics}\r\n\
             --b--\r\n"
        )
        .into_bytes()
    }

    #[test]
    fn an_outlook_answer_is_filed_and_one_with_a_typed_line_stays() {
        let classify_outlook = |raw: &[u8]| {
            let inv = crate::mail::invite::detect_raw(raw).expect("an invite");
            classify(
                Some(&inv),
                "bo@else.example",
                "Accepted: Budget review",
                false,
            )
        };
        assert_eq!(
            classify_outlook(&outlook_reply("")),
            Some(CalendarNotice::Reply)
        );
        for typed in [
            "I'll dial in from the train.",
            "Please change the time",
            "No, I will not join the call",
            "Yes, I will join the meeting",
            "Update the time to 11am",
            "Thursday?",
            "4pm?",
            "10am",
            "Monday?",
            "12",
            "!!",
            "Budget review?",
            "Bo Zhang?",
        ] {
            assert_eq!(
                classify_outlook(&outlook_reply(&format!("{typed}\r\n\r\n"))),
                None,
                "{typed}"
            );
        }
    }

    /// Another time proposed in the reply, typed as a full date and time,
    /// is a note: only the event's own start (and end) is its time line.
    const COUNTER_PROPOSALS: &[&str] = &[
        "Thursday Nov 26, 2026 4pm - 5pm",
        "Friday Nov 27, 2026 10am",
        "2026-11-26 16:00",
        "Thursday Nov 26, 2026 10am \u{2013} 12pm",
        "Thursday Nov 26, 2026 10am PT",
        "Wed Nov 25, 2026 10am",
    ];

    #[test]
    fn a_reply_proposing_another_time_stays_on_google_and_outlook() {
        let classify_outlook = |raw: &[u8]| {
            let inv = crate::mail::invite::detect_raw(raw).expect("an invite");
            classify(
                Some(&inv),
                "bo@else.example",
                "Accepted: Budget review",
                false,
            )
        };
        // The calendar's own time line, with nothing typed, is still filed.
        assert_eq!(classify_raw(&google_reply("")), Some(CalendarNotice::Reply));
        assert_eq!(
            classify_outlook(&outlook_reply("")),
            Some(CalendarNotice::Reply)
        );
        for typed in COUNTER_PROPOSALS {
            let typed = format!("{typed}\r\n\r\n");
            let raw = google_reply(&typed);
            let inv = crate::mail::invite::detect_raw(&raw).unwrap();
            assert_eq!(inv.written_in_body, Some(true), "google: {typed}");
            assert_eq!(classify_raw(&raw), None, "google: {typed}");
            assert_eq!(
                classify_outlook(&outlook_reply(&typed)),
                None,
                "outlook: {typed}"
            );
        }
    }

    #[test]
    fn a_utc_start_is_read_in_the_zone_the_line_names() {
        // 04:00 UTC on the 27th is 11pm on the 26th in New York.
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nSUMMARY:Late call\r\n\
                   DTSTART:20261127T040000Z\r\nDTEND:20261127T050000Z\r\n\
                   END:VEVENT\r\nEND:VCALENDAR\r\n";
        assert!(!written_in_body(
            "Thursday Nov 26, 2026 \u{22c5} 11pm \u{2013} 12am (Eastern Time - New York)",
            ics
        ));
        // A line naming no zone, in a message naming none, reads as written.
        assert!(!written_in_body("Friday Nov 27, 2026 4am - 5am", ics));
        assert!(written_in_body("Thursday Nov 26, 2026 11pm", ics));
        // The same clock on the other day is another time.
        assert!(written_in_body(
            "Friday Nov 27, 2026 11pm \u{2013} 12am (Eastern Time - New York)",
            ics
        ));
    }

    #[test]
    fn outlook_s_standard_offset_in_summer_still_reads_as_the_event_s_line() {
        // Outlook writes (UTC-05:00) for New York in July, when it is -04:00.
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nSUMMARY:Sync\r\n\
                   DTSTART:20260716T140000Z\r\nDTEND:20260716T150000Z\r\n\
                   END:VEVENT\r\nEND:VCALENDAR\r\n";
        assert!(!written_in_body(
            "When: Thursday, July 16, 2026 10:00 AM-11:00 AM (UTC-05:00) \
             Eastern Time (US & Canada).",
            ics
        ));
        assert!(written_in_body(
            "When: Thursday, July 16, 2026 9:00 AM-10:00 AM (UTC-05:00) \
             Eastern Time (US & Canada). Maybe 2pm instead",
            ics
        ));
    }

    #[test]
    fn an_all_day_event_s_line_holds_its_date_and_no_time() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nSUMMARY:Offsite\r\n\
                   DTSTART;VALUE=DATE:20261126\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        assert!(!written_in_body("Thursday Nov 26, 2026", ics));
        assert!(written_in_body("Thursday Nov 26, 2026 10am", ics));
        assert!(written_in_body("Friday Nov 27, 2026", ics));
    }

    #[test]
    fn calendar_replies_in_additional_zones_are_filed_only_at_the_event_time() {
        let cases = [
            ("Asia/Kolkata", "3:30pm", "4:30pm", "5:30pm"),
            ("Australia/Sydney", "9pm", "10pm", "11pm"),
            ("Central European Standard Time", "11am", "12pm", "1pm"),
        ];
        for (zone, start, end, proposed) in cases {
            let mut reply = invite(
                "REPLY",
                0,
                "SUMMARY:Planning\r\nDTSTART:20261126T100000Z\r\nDTEND:20261126T110000Z\r\n",
            );
            let line = format!("Thursday Nov 26, 2026 ⋅ {start} – {end} ({zone})");
            reply.written_in_body = Some(written_in_body(&line, &reply.ics));
            assert_eq!(
                classify(
                    Some(&reply),
                    "ann@else.example",
                    "Accepted: Planning",
                    false
                ),
                Some(CalendarNotice::Reply),
                "{zone}: {line}"
            );
            let line = format!("Thursday Nov 26, 2026 ⋅ {proposed} ({zone})");
            reply.written_in_body = Some(written_in_body(&line, &reply.ics));
            assert_eq!(
                classify(
                    Some(&reply),
                    "ann@else.example",
                    "Accepted: Planning",
                    false
                ),
                None,
                "{zone}: proposed {line}"
            );
        }
    }

    #[test]
    fn an_all_day_suffix_is_filed_only_on_the_matching_all_day_date() {
        let mut reply = invite(
            "REPLY",
            0,
            "SUMMARY:Offsite\r\nDTSTART;VALUE=DATE:20261126\r\n",
        );
        for line in [
            "Thursday Nov 26, 2026 ⋅ All day",
            "When: Thursday, November 26, 2026 (All day)",
        ] {
            reply.written_in_body = Some(written_in_body(line, &reply.ics));
            assert_eq!(
                classify(Some(&reply), "ann@else.example", "Accepted: Offsite", false),
                Some(CalendarNotice::Reply),
                "{line}"
            );
        }
        for line in [
            "Friday Nov 27, 2026 ⋅ All day",
            "Thursday Nov 26, 2026 ⋅ All day maybe",
        ] {
            assert!(written_in_body(line, &reply.ics), "{line}");
        }
        let timed = invite("REPLY", 0, "DTSTART:20261126T100000Z\r\n");
        assert!(written_in_body(
            "Thursday Nov 26, 2026 ⋅ All day",
            &timed.ics
        ));
    }

    #[test]
    fn clock_times_are_read_as_calendars_and_people_write_them() {
        assert_eq!(clock_times("10am \u{2013} 11am"), [(10, 0), (11, 0)]);
        assert_eq!(clock_times("10 \u{2013} 11am"), [(10, 0), (11, 0)]);
        assert_eq!(clock_times("10:00 AM-11:00 AM"), [(10, 0), (11, 0)]);
        assert_eq!(clock_times("4:30 p.m."), [(16, 30)]);
        assert_eq!(clock_times("12am"), [(0, 0)]);
        assert_eq!(clock_times("2026-11-26 16:00"), [(16, 0)]);
        assert!(clock_times("Thursday Nov 26, 2026").is_empty());
        assert!(clock_times(&offsets("(UTC-05:00) Eastern").0).is_empty());
        assert_eq!(offsets("(UTC-05:00)").1, ["-05:00"]);
        assert_eq!(offsets("GMT+1").1, ["+01:00"]);
        assert_eq!(
            zones_named("(UTC-05:00) Eastern Time (US & Canada)"),
            ["-05:00", "America/New_York"]
        );
    }
}
