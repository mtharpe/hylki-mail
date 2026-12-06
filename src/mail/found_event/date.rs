//! Dates in a message: numeric in the locale's order, written out, or
//! relative to the day the message was sent.

use super::{Kind, Token};
use chrono::{Datelike, Days, Months, NaiveDate, Weekday};
use std::ops::Range;

/// What a date is read against.
pub(super) struct Context {
    /// The day the message was sent, in local time: relative dates count
    /// from here, and a date with no year is the one nearest it.
    pub(super) anchor: NaiveDate,
    /// The locale writes numeric dates month first (en_US).
    pub(super) month_first: bool,
}

/// A date found in the text.
#[derive(Debug)]
pub(super) struct DateHit {
    pub(super) date: NaiveDate,
    /// Byte range in the text.
    pub(super) range: Range<usize>,
    /// Token indices the date was read from.
    pub(super) tokens: Range<usize>,
    /// Written as a day ("11/18/26", "Nov 18"), not as a relative word.
    pub(super) absolute: bool,
    /// Only a date with a time attached to it ("today at 3pm", "11/18 @
    /// 7am"): alone, these words and numbers are too often something else.
    pub(super) needs_time: bool,
    /// "tonight": a time with no am/pm is in the evening.
    pub(super) evening: bool,
}

/// A date read at some token.
struct Read {
    date: Option<NaiveDate>,
    /// Index of its last token.
    end: usize,
    needs_time: bool,
    evening: bool,
}

impl Read {
    fn plain(date: Option<NaiveDate>, end: usize) -> Self {
        Read {
            date,
            end,
            needs_time: false,
            evening: false,
        }
    }
}

/// Every date in the text, in order. Past and far-off dates are kept; the
/// caller decides what is worth offering.
pub(super) fn find(tokens: &[Token], ctx: &Context) -> Vec<DateHit> {
    let mut hits = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let found = written(tokens, i, ctx)
            .map(|r| (r, true))
            .or_else(|| {
                // "Thu 11/19", "Thursday, 11/19": the weekday is part of it.
                // A weekday that does not match the date makes neither a
                // date: "Sun 1/2 price" (2 January is a Saturday).
                let (named, j) = after_weekday(tokens, i)?;
                let mut r = numeric(tokens, j, ctx)?;
                r.needs_time = false;
                r.date = r.date.filter(|d| d.weekday() == named);
                Some((r, true))
            })
            .or_else(|| numeric(tokens, i, ctx).map(|r| (r, true)))
            .or_else(|| relative(tokens, i, ctx).map(|r| (r, false)));
        match found {
            Some((r, absolute)) => {
                if let Some(date) = r.date {
                    hits.push(DateHit {
                        date,
                        range: tokens[i].start..tokens[r.end].end,
                        tokens: i..r.end + 1,
                        absolute,
                        needs_time: r.needs_time,
                        evening: r.evening,
                    });
                }
                i = r.end + 1;
            }
            None => i += 1,
        }
    }
    hits
}

/// The weekday named at `i` and the token after it and its comma.
fn after_weekday(tokens: &[Token], i: usize) -> Option<(Weekday, usize)> {
    let t = tokens.get(i)?;
    if t.kind != Kind::Word {
        return None;
    }
    let named = weekday(t.text)?;
    let mut j = i + 1;
    if is_punct(tokens.get(j), ",") {
        j += 1;
    }
    Some((named, j))
}

fn month(word: &str) -> Option<u32> {
    // In any case, except the verbs "may" and "march" in lower case.
    if matches!(word, "may" | "march" | "mar") {
        return None;
    }
    let names = [
        ("january", "jan"),
        ("february", "feb"),
        ("march", "mar"),
        ("april", "apr"),
        ("may", "may"),
        ("june", "jun"),
        ("july", "jul"),
        ("august", "aug"),
        ("september", "sep"),
        ("october", "oct"),
        ("november", "nov"),
        ("december", "dec"),
    ];
    let lower = word.to_ascii_lowercase();
    names
        .iter()
        .position(|(full, short)| {
            lower == *full || lower == *short || (*short == "sep" && lower == "sept")
        })
        .map(|i| i as u32 + 1)
}

pub(super) fn weekday(word: &str) -> Option<Weekday> {
    let lower = word.to_ascii_lowercase();
    let day = match lower.as_str() {
        "monday" | "mon" => Weekday::Mon,
        "tuesday" | "tue" | "tues" => Weekday::Tue,
        "wednesday" | "wed" => Weekday::Wed,
        "thursday" | "thu" | "thur" | "thurs" => Weekday::Thu,
        "friday" | "fri" => Weekday::Fri,
        "saturday" | "sat" => Weekday::Sat,
        "sunday" | "sun" => Weekday::Sun,
        _ => return None,
    };
    Some(day)
}

fn is_punct(t: Option<&Token>, c: &str) -> bool {
    t.is_some_and(|t| t.kind == Kind::Punct && t.text == c)
}

/// Whether the number at `k` ends there: followed by space, the end of
/// the text or closing punctuation, not by more digits, letters or another
/// separator.
fn ends_cleanly(tokens: &[Token], k: usize) -> bool {
    if !adjacent(tokens, k) {
        return true;
    }
    let next = &tokens[k + 1];
    match next.kind {
        Kind::Word | Kind::Num => false,
        Kind::Punct if matches!(next.text, "/" | "-") => false,
        // "18:00" is a time; "Nov 18: market" is a heading.
        Kind::Punct if next.text == ":" => {
            !(adjacent(tokens, k + 1) && tokens[k + 2].kind == Kind::Num)
        }
        Kind::Punct if next.text == "." => {
            !adjacent(tokens, k + 1) || tokens[k + 2].kind == Kind::Punct
        }
        Kind::Punct => true,
    }
}

fn adjacent(tokens: &[Token], a: usize) -> bool {
    tokens.get(a + 1).is_some_and(|b| tokens[a].end == b.start)
}

/// A day number (1–31), with any ordinal suffix: the index of its last token.
fn day_number(tokens: &[Token], i: usize) -> Option<(u32, usize)> {
    let t = tokens.get(i)?;
    if t.kind != Kind::Num || t.text.len() > 2 {
        return None;
    }
    let day: u32 = t.text.parse().ok()?;
    if !(1..=31).contains(&day) {
        return None;
    }
    let mut end = i;
    if adjacent(tokens, i) {
        let next = &tokens[i + 1];
        let suffix = next.text.to_ascii_lowercase();
        if next.kind == Kind::Word && matches!(suffix.as_str(), "st" | "nd" | "rd" | "th") {
            end = i + 1;
        } else if !ends_cleanly(tokens, i) {
            // "18:00", "18am", "18/11": not a written day.
            return None;
        }
    }
    // "Nov 7 pm" and "Nov 7 p.m." are a time, not the 7th; "Nov 21 a
    // potluck" is the 21st.
    if let Some(next) = tokens.get(end + 1) {
        let lower = next.text.to_ascii_lowercase();
        let dotted = is_punct(tokens.get(end + 2), ".")
            && tokens
                .get(end + 3)
                .is_some_and(|m| m.text.eq_ignore_ascii_case("m"));
        if next.kind == Kind::Word
            && (matches!(lower.as_str(), "am" | "pm")
                || matches!(lower.as_str(), "a" | "p") && dotted)
        {
            return None;
        }
    }
    Some((day, end))
}

/// An optional ", 2026" after a written date: the year and its last token.
fn written_year(tokens: &[Token], after: usize) -> Option<(i32, usize)> {
    let mut j = after + 1;
    if is_punct(tokens.get(j), ",") {
        j += 1;
    }
    let t = tokens.get(j)?;
    if t.kind != Kind::Num || t.text.len() != 4 || t.line != tokens[after].line {
        return None;
    }
    let year: i32 = t.text.parse().ok()?;
    (1900..=2199).contains(&year).then_some((year, j))
}

/// "Wednesday, November 18", "Nov. 18th, 2026", "18 November", "the 18th of
/// November": `Some((date, last token))` when the words form a date, with
/// `None` for a date that does not exist.
fn written(tokens: &[Token], i: usize, ctx: &Context) -> Option<Read> {
    let (named, j) = match after_weekday(tokens, i) {
        Some((named, j)) => (Some(named), j),
        None => (None, i),
    };
    let t = tokens.get(j)?;
    let (m, d, end) = if t.kind == Kind::Word {
        let m = month(t.text)?;
        let mut k = j + 1;
        if is_punct(tokens.get(k), ".") && adjacent(tokens, j) {
            k += 1;
        }
        let (d, end) = day_number(tokens, k)?;
        (m, d, end)
    } else {
        let (d, mut k) = day_number(tokens, j)?;
        k += 1;
        if tokens
            .get(k)
            .is_some_and(|t| t.text.eq_ignore_ascii_case("of"))
        {
            k += 1;
        }
        let m = tokens
            .get(k)
            .and_then(|t| (t.kind == Kind::Word).then_some(t.text))
            .and_then(month)?;
        let mut end = k;
        if is_punct(tokens.get(k + 1), ".") && adjacent(tokens, k) {
            end = k + 1;
        }
        (m, d, end)
    };
    let (date, end) = match written_year(tokens, end) {
        Some((year, end)) => (NaiveDate::from_ymd_opt(year, m, d), end),
        None => (yearless(m, d, ctx.anchor), end),
    };
    // "Friday, November 18" when the 18th is a Wednesday is no date.
    let date = date.filter(|d| named.is_none_or(|w| d.weekday() == w));
    Some(Read::plain(date, end))
}

/// Days a yearless date may lie before the message and still be read as
/// that recent day (so past) rather than next year's.
const RECENT_DAYS: i64 = 92;

/// A day and month with no year, read against the day the message was
/// sent: the latest occurrence before it when that was at most
/// [`RECENT_DAYS`] ago ("placed Nov 10" in a message of Nov 12, which is
/// past), otherwise the next occurrence within twelve months ("Save the
/// date: June 5" in November is next June).
fn yearless(m: u32, d: u32, anchor: NaiveDate) -> Option<NaiveDate> {
    let years = [anchor.year() - 1, anchor.year(), anchor.year() + 1];
    let on = |y: i32| NaiveDate::from_ymd_opt(y, m, d);
    let recent = years
        .into_iter()
        .filter_map(on)
        .filter(|date| *date < anchor)
        .max()
        .filter(|date| (anchor - *date).num_days() <= RECENT_DAYS);
    recent.or_else(|| {
        years
            .into_iter()
            .filter_map(on)
            .find(|date| *date >= anchor && *date <= horizon(anchor))
    })
}

/// "11/18/26", "11/18/2026", "11/18", "18.11.2026", "2026-11-18".
fn numeric(tokens: &[Token], i: usize, ctx: &Context) -> Option<Read> {
    let num = |k: usize| tokens.get(k).filter(|t| t.kind == Kind::Num);
    let a = num(i)?;
    // Not the tail of something longer: "v2/3", "a/1/2", "3:1/2".
    if i > 0 && tokens[i - 1].end == a.start {
        let before = &tokens[i - 1];
        if before.kind != Kind::Punct || matches!(before.text, "/" | "-" | "." | ":" | "$" | "#") {
            return None;
        }
    }
    let sep = tokens
        .get(i + 1)
        .filter(|t| t.kind == Kind::Punct && adjacent(tokens, i))?;
    // Dots only where the locale writes dates day first: in en_US "1.2.27"
    // is a version number.
    if !matches!(sep.text, "/" | "-") && !(sep.text == "." && !ctx.month_first) {
        return None;
    }
    let b = num(i + 2).filter(|_| adjacent(tokens, i + 1))?;
    let three = is_punct(tokens.get(i + 3), sep.text)
        && adjacent(tokens, i + 2)
        && num(i + 4).is_some()
        && adjacent(tokens, i + 3);
    let end = if three { i + 4 } else { i + 2 };
    // Not the head of something longer either: "1/2/3/4", "11/18am".
    if !ends_cleanly(tokens, end) {
        return None;
    }
    let parse = |t: &Token| t.text.parse::<u32>().ok();
    if three {
        let c = num(i + 4)?;
        if a.text.len() == 4 && sep.text == "-" {
            // ISO 8601.
            if b.text.len() > 2 || c.text.len() > 2 {
                return None;
            }
            let date = NaiveDate::from_ymd_opt(a.text.parse().ok()?, parse(b)?, parse(c)?);
            return Some(Read::plain(date, end));
        }
        if a.text.len() > 2 || b.text.len() > 2 || !matches!(c.text.len(), 2 | 4) {
            return None;
        }
        let mut year: i32 = c.text.parse().ok()?;
        if c.text.len() == 2 {
            year += 2000;
        }
        let (m, d) = order(parse(a)?, parse(b)?, ctx.month_first);
        return Some(Read::plain(NaiveDate::from_ymd_opt(year, m, d), end));
    }
    // A day and month alone only with a slash: "1-2" and "1.5" are not dates.
    if sep.text != "/" || a.text.len() > 2 || b.text.len() > 2 {
        return None;
    }
    // Alone, "3/4", "4/5" and "10/10" are fractions and ratings: it takes a
    // weekday before it or a time after it (see `find`, `DateHit`).
    let (m, d) = order(parse(a)?, parse(b)?, ctx.month_first);
    Some(Read {
        needs_time: true,
        ..Read::plain(yearless(m, d, ctx.anchor), end)
    })
}

fn order(a: u32, b: u32, month_first: bool) -> (u32, u32) {
    if month_first {
        (a, b)
    } else {
        (b, a)
    }
}

fn number_word(word: &str) -> Option<u64> {
    let n = match word.to_ascii_lowercase().as_str() {
        "a" | "an" | "one" => 1,
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        "ten" => 10,
        "eleven" => 11,
        "twelve" => 12,
        "fourteen" => 14,
        _ => return None,
    };
    Some(n)
}

/// "today", "tonight", "tomorrow", "in 5 days", "in two weeks", "this
/// Friday", "next Tuesday", counted from the day the message was sent.
/// "today" and "tonight" count only with a time attached.
fn relative(tokens: &[Token], i: usize, ctx: &Context) -> Option<Read> {
    let t = tokens.get(i)?;
    if t.kind != Kind::Word {
        return None;
    }
    let anchor = ctx.anchor;
    match t.text.to_ascii_lowercase().as_str() {
        word @ ("today" | "tonight") => Some(Read {
            needs_time: true,
            evening: word == "tonight",
            ..Read::plain(Some(anchor), i)
        }),
        "tomorrow" => Some(Read::plain(anchor.checked_add_days(Days::new(1)), i)),
        "in" => {
            let n = tokens.get(i + 1)?;
            let count = match n.kind {
                Kind::Num if n.text.len() <= 3 => n.text.parse().ok()?,
                Kind::Word => number_word(n.text)?,
                _ => return None,
            };
            let unit = tokens.get(i + 2).filter(|u| u.kind == Kind::Word)?;
            let days = match unit.text.to_ascii_lowercase().as_str() {
                "day" | "days" => count,
                "week" | "weeks" => count * 7,
                _ => return None,
            };
            Some(Read::plain(anchor.checked_add_days(Days::new(days)), i + 2))
        }
        word @ ("this" | "next") => {
            let day = tokens
                .get(i + 1)
                .filter(|d| d.kind == Kind::Word)
                .and_then(|d| weekday(d.text))?;
            let ahead =
                (7 + day.num_days_from_monday() - anchor.weekday().num_days_from_monday()) % 7;
            let date = if word == "this" {
                anchor.checked_add_days(Days::new(ahead.into()))
            } else {
                // The named day of next week: the first one after the
                // message, a week later when it still falls in this week.
                let ahead = if ahead == 0 { 7 } else { ahead };
                anchor
                    .checked_add_days(Days::new(ahead.into()))
                    .and_then(|d| {
                        if d.iso_week() == anchor.iso_week() {
                            d.checked_add_days(Days::new(7))
                        } else {
                            Some(d)
                        }
                    })
            };
            Some(Read::plain(date, i + 1))
        }
        _ => None,
    }
}

/// Twelve months on from `today`: the last day a suggestion may fall on.
pub(super) fn horizon(today: NaiveDate) -> NaiveDate {
    today
        .checked_add_months(Months::new(12))
        .unwrap_or(NaiveDate::MAX)
}
