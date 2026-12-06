//! An event mentioned in an ordinary message, the way Mac Mail finds one: a
//! date, perhaps a time and a US address, offered as one calendar event.
//!
//! Everything here is local text matching. Nothing leaves the machine.
//!
//! The rules (spec `2026-11-13-found-events-design.md`, "What counts" and
//! "Settled" 4, 5 and 9):
//! - Dates: numeric in the locale's order, written out, or relative to the
//!   day the message was sent. A relative date on the same line as a written
//!   one gives way to it ("in 5 days on 11/18/26" is 11/18/26).
//! - Two-digit years are 20xx; a date with no year is its next occurrence.
//! - Past dates, dates more than twelve months ahead and deadline dates
//!   ("sale ends 11/30", "valid through Dec 5") are never offered.
//! - The suggestion is the first date with a time near it, otherwise the
//!   first date. Its time and address come from the same line or the lines
//!   just around it. "by 7am", "at 7am" and "from 7am" all start at 7am; a
//!   range ("2–4pm") also gives an end.
//! - Times with no zone are local.

mod address;
mod date;
mod time;

use chrono::{DateTime, FixedOffset, Local, NaiveDate, NaiveTime};
use std::ops::Range;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FoundEvent {
    pub date: NaiveDate,
    /// `None` for an all-day event.
    pub start: Option<NaiveTime>,
    /// From a range such as "2–4pm".
    pub end: Option<NaiveTime>,
    pub location: Option<String>,
    /// Byte ranges in the scanned text of the date, time and address found,
    /// in order, for highlighting.
    pub spans: Vec<Range<usize>>,
}

/// The text of a message body worth scanning: its own words, without the
/// quoted history of a reply or the signature.
pub(crate) fn scan_text(body: &str) -> String {
    crate::mail::quote::own_text(body)
}

/// The likely event in `text` (from [`scan_text`]), if there is one.
///
/// `sent` is the message's Date header, which relative dates count from;
/// `now` decides what is past; `month_first` is the locale's numeric date
/// order.
pub(crate) fn find_event(
    text: &str,
    sent: DateTime<FixedOffset>,
    now: DateTime<Local>,
    month_first: bool,
) -> Option<FoundEvent> {
    let text = head(text, SCAN_LIMIT);
    let tokens = tokenize(text);
    let today = now.date_naive();
    let ctx = date::Context {
        anchor: sent.with_timezone(&Local).date_naive(),
        month_first,
    };
    let dates = date::find(&tokens, &ctx);
    let mut taken = vec![false; tokens.len()];
    for hit in &dates {
        taken[hit.tokens.clone()].iter_mut().for_each(|t| *t = true);
    }
    let times = time::find(&tokens, &taken);
    let addresses = address::find(text, &tokens);
    let lines = LineIndex::new(text);
    let horizon = date::horizon(today);

    let offered = dates.iter().filter(|d| {
        let line = lines.line_of(d.range.start);
        // A written date on the same line wins over a relative one.
        let outranked = !d.absolute
            && dates
                .iter()
                .any(|o| o.absolute && lines.line_of(o.range.start) == line);
        !outranked
            && d.date >= today
            && d.date <= horizon
            && !is_deadline(&tokens, d.tokens.start, &[])
    });

    let mut first_without_time = None;
    let mut chosen = None;
    for d in offered {
        let time = if d.needs_time {
            attached(&tokens, &times, d)
        } else {
            let window = lines.window(d.range.start);
            nearest(
                &times,
                |t| t.range.clone(),
                d,
                &window,
                |t| !dates.iter().any(|o| between(&o.range, &d.range, &t.range)),
            )
        };
        match time.map(|t| (t, clock_of(d, t))) {
            // A time written before its date can carry the deadline word:
            // "Sale ends at 11:59pm tonight", "Order by 2pm today".
            Some((t, _))
                if t.tokens.start < d.tokens.start
                    && is_deadline(
                        &tokens,
                        t.tokens.start,
                        if d.needs_time && !d.absolute {
                            &["by"]
                        } else {
                            &[]
                        },
                    ) =>
            {
                continue
            }
            // Earlier today is past too.
            Some((_, clock)) if clock.date == today && clock.start < now.time() => continue,
            Some((t, clock)) => {
                chosen = Some((d, Some((t, clock))));
                break;
            }
            None if d.needs_time => {}
            None => {
                first_without_time.get_or_insert(d);
            }
        }
    }
    let (d, t) = chosen.or_else(|| first_without_time.map(|d| (d, None)))?;
    let place = nearest(
        &addresses,
        |a| a.range.clone(),
        d,
        &lines.window(d.range.start),
        |_| true,
    );

    let mut spans = vec![d.range.clone()];
    spans.extend(t.map(|(t, _)| t.range.clone()));
    spans.extend(place.map(|a| a.range.clone()));
    spans.sort_by_key(|r| r.start);
    Some(FoundEvent {
        date: t.map_or(d.date, |(_, clock)| clock.date),
        start: t.map(|(_, clock)| clock.start),
        end: t.and_then(|(_, clock)| clock.end),
        location: place.map(|a| text[a.range.clone()].to_string()),
        spans,
    })
}

/// How much of a message is scanned. Real notices put their date near the
/// top; this keeps a huge message from costing dates × times.
const SCAN_LIMIT: usize = 64 * 1024;

/// The first `limit` bytes of `text`, cut at a character boundary.
fn head(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// A time written right beside date `d`: after it with at most "at", "@",
/// "from", "by", "," or a dash between ("11/18 @ 7am", "today at 3pm"), a
/// few words after a heading's colon ("11/18: pickup at 7am"), or just
/// before it ("8pm tonight", "7pm on Thu 11/19").
fn attached<'a>(
    tokens: &[Token],
    times: &'a [time::TimeHit],
    d: &date::DateHit,
) -> Option<&'a time::TimeHit> {
    let glue = |range: Range<usize>, words: &[&str]| {
        range.len() <= 2
            && tokens[range]
                .iter()
                .all(|t| words.iter().any(|w| t.text.eq_ignore_ascii_case(w)))
    };
    // "11/18: pickup at" — a colon, then up to four words.
    let heading = |gap: Range<usize>| {
        gap.len() <= 5
            && tokens.get(gap.start).is_some_and(|t| t.text == ":")
            && tokens[gap.start + 1..gap.end]
                .iter()
                .all(|t| t.kind == Kind::Word || t.text == "@")
    };
    let line = tokens[d.tokens.start].line;
    times.iter().find(|t| {
        tokens[t.tokens.start].line == line
            && (t.tokens.start >= d.tokens.end
                && (glue(
                    d.tokens.end..t.tokens.start,
                    &["at", "@", "from", "by", ",", "-", "–", ":"],
                ) || heading(d.tokens.end..t.tokens.start))
                || t.tokens.end <= d.tokens.start
                    && glue(t.tokens.end..d.tokens.start, &["on", ","]))
    })
}

/// When an event found with a time happens.
#[derive(Debug, Clone, Copy)]
struct Clock {
    date: NaiveDate,
    start: NaiveTime,
    end: Option<NaiveTime>,
}

/// The day, start and end a time gives on date `d`. "tonight" moves a time
/// written with no am/pm into the evening: "tonight at 7" is 7pm, and
/// "tonight at 12" is midnight, 00:00 of the next day.
fn clock_of(d: &date::DateHit, t: &time::TimeHit) -> Clock {
    use chrono::Timelike;
    let late = d.evening && t.guessed;
    let evening = |time: NaiveTime| match time.hour() {
        h if late && h < 12 => time + chrono::Duration::hours(12),
        12 if late => time - chrono::Duration::hours(12),
        _ => time,
    };
    let start = evening(t.start);
    let past_midnight = late && t.start.hour() == 12;
    Clock {
        date: if past_midnight {
            d.date.succ_opt().unwrap_or(d.date)
        } else {
            d.date
        },
        start,
        end: t.end.map(evening).filter(|end| *end > start),
    }
}

/// The hit in `window` that belongs to date `d`: the first after it,
/// otherwise the last before it, among those `ok` accepts.
fn nearest<'a, T>(
    hits: &'a [T],
    range: impl Fn(&T) -> Range<usize>,
    d: &date::DateHit,
    window: &Range<usize>,
    ok: impl Fn(&T) -> bool,
) -> Option<&'a T> {
    let near = |h: &&T| {
        let r = range(h);
        window.start <= r.start && r.end <= window.end && ok(h)
    };
    hits.iter()
        .filter(near)
        .find(|h| range(h).start >= d.range.end)
        .or_else(|| {
            hits.iter()
                .filter(near)
                .filter(|h| range(h).end <= d.range.start)
                .last()
        })
}

/// Whether `other` lies between `a` and `b`, so `b` belongs to it, not `a`.
fn between(other: &Range<usize>, a: &Range<usize>, b: &Range<usize>) -> bool {
    if other == a {
        return false;
    }
    let (lo, hi) = if a.start < b.start {
        (a.end, b.start)
    } else {
        (b.end, a.start)
    };
    lo <= other.start && other.end <= hi
}

/// Words that make the date after them a deadline rather than an event.
const DEADLINE_WORDS: &[&str] = &[
    "end",
    "ends",
    "ended",
    "ending",
    "expire",
    "expires",
    "expired",
    "expiring",
    "expiration",
    "through",
    "thru",
    "until",
    "till",
    "valid",
    "before",
    "deadline",
    "due",
];

/// A deadline word (or one of `more`) just before token `first` on its
/// line: "Sale ends 11/30", "Offer valid through Dec 5", "Expires 12/1/26".
fn is_deadline(tokens: &[Token], first: usize, more: &[&str]) -> bool {
    let line = tokens[first].line;
    tokens[first.saturating_sub(3)..first]
        .iter()
        .filter(|t| t.line == line && t.kind == Kind::Word)
        .any(|t| {
            DEADLINE_WORDS
                .iter()
                .chain(more)
                .any(|w| t.text.eq_ignore_ascii_case(w))
        })
}

/// Line starts in the text, for "the same line or the lines around it".
struct LineIndex {
    /// Byte offset of each line's start.
    starts: Vec<usize>,
    /// Whether each line has anything on it.
    filled: Vec<bool>,
    len: usize,
}

/// Lines before a date that its time or address may be on.
const LINES_BEFORE: usize = 2;
/// Lines after a date that its time or address may be on.
const LINES_AFTER: usize = 3;

impl LineIndex {
    fn new(text: &str) -> Self {
        let mut starts = Vec::new();
        let mut filled = Vec::new();
        let mut at = 0;
        for line in text.split_inclusive('\n') {
            starts.push(at);
            filled.push(!line.trim().is_empty());
            at += line.len();
        }
        LineIndex {
            starts,
            filled,
            len: text.len(),
        }
    }

    fn line_of(&self, offset: usize) -> usize {
        self.starts
            .partition_point(|&s| s <= offset)
            .saturating_sub(1)
    }

    /// The byte range from [`LINES_BEFORE`] non-blank lines before the one
    /// at `offset` to the end of [`LINES_AFTER`] non-blank lines after it.
    fn window(&self, offset: usize) -> Range<usize> {
        let line = self.line_of(offset);
        let mut first = line;
        let mut seen = 0;
        while first > 0 && seen < LINES_BEFORE {
            first -= 1;
            seen += usize::from(self.filled[first]);
        }
        let mut last = line;
        let mut seen = 0;
        while last + 1 < self.starts.len() && seen < LINES_AFTER {
            last += 1;
            seen += usize::from(self.filled[last]);
        }
        let end = self.starts.get(last + 1).copied().unwrap_or(self.len);
        self.starts.get(first).copied().unwrap_or(0)..end
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Letters.
    Word,
    /// ASCII digits.
    Num,
    /// Any other single character that is not white space.
    Punct,
}

/// A piece of the text: a run of letters, a run of digits, or one other
/// character. White space separates tokens and is not one.
#[derive(Debug)]
struct Token<'a> {
    kind: Kind,
    text: &'a str,
    start: usize,
    end: usize,
    /// Which line of the text it is on.
    line: usize,
}

fn tokenize(text: &str) -> Vec<Token<'_>> {
    let kind_of = |c: char| {
        if c.is_ascii_digit() {
            Some(Kind::Num)
        } else if c.is_alphabetic() {
            Some(Kind::Word)
        } else if c.is_whitespace() {
            None
        } else {
            Some(Kind::Punct)
        }
    };
    let mut tokens: Vec<Token> = Vec::new();
    let mut line = 0;
    for (at, c) in text.char_indices() {
        if c == '\n' {
            line += 1;
        }
        let Some(kind) = kind_of(c) else { continue };
        let end = at + c.len_utf8();
        match tokens.last_mut() {
            Some(t) if t.end == at && t.kind == kind && kind != Kind::Punct => {
                t.end = end;
                t.text = &text[t.start..end];
            }
            _ => tokens.push(Token {
                kind,
                text: &text[at..end],
                start: at,
                end,
                line,
            }),
        }
    }
    tokens
}

#[cfg(test)]
mod tests;
