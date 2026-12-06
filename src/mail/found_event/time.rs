//! Times of day: "7am", "7:00 AM", "7:30 p.m.", "19:00", "noon", and ranges
//! such as "2–4pm", "2pm to 4pm" or "between 2 and 4 pm".

use super::{Kind, Token};
use chrono::NaiveTime;
use std::ops::Range;

/// A time found in the text: a start, and an end when it was a range.
#[derive(Debug)]
pub(super) struct TimeHit {
    pub(super) start: NaiveTime,
    pub(super) end: Option<NaiveTime>,
    /// Byte range in the text.
    pub(super) range: Range<usize>,
    /// Token indices it was read from.
    pub(super) tokens: Range<usize>,
    /// Written with no am/pm ("at 2:30"), so the hour was guessed.
    pub(super) guessed: bool,
}

/// A clock reading as written, before it is known to be a time.
#[derive(Debug, Clone, Copy)]
struct Clock {
    hour: u32,
    minute: u32,
    /// `Some(true)` for pm, `Some(false)` for am.
    pm: Option<bool>,
    /// Written as "noon" or "midnight".
    named: bool,
    colon: bool,
    /// Index of its last token.
    last: usize,
}

impl Clock {
    /// The time this reading stands for on its own, if it says so: "7am",
    /// "7:30 p.m." and "noon" do, "7" and "3:16" do not.
    fn time(&self) -> Option<NaiveTime> {
        if self.named {
            return NaiveTime::from_hms_opt(self.hour, 0, 0);
        }
        self.with_meridiem(self.pm?)
    }

    /// Whether it says am or pm itself (or is "noon").
    fn explicit(&self) -> bool {
        self.named || self.pm.is_some()
    }

    /// The hour read the US way when no am/pm is given: 1–6 are afternoon,
    /// 7–11 morning, 12 noon, and 0 or 13–23 a 24-hour clock.
    fn guess(&self) -> Option<NaiveTime> {
        let hour = match self.hour {
            h @ 1..=6 => h + 12,
            h => h,
        };
        NaiveTime::from_hms_opt(hour, self.minute, 0)
    }

    fn with_meridiem(&self, pm: bool) -> Option<NaiveTime> {
        if !(1..=12).contains(&self.hour) {
            return None;
        }
        let hour = match (self.hour, pm) {
            (12, false) => 0,
            (12, true) => 12,
            (h, true) => h + 12,
            (h, false) => h,
        };
        NaiveTime::from_hms_opt(hour, self.minute, 0)
    }
}

fn adjacent(tokens: &[Token], a: usize) -> bool {
    tokens.get(a + 1).is_some_and(|b| tokens[a].end == b.start)
}

fn word_is(t: Option<&Token>, words: &[&str]) -> bool {
    t.is_some_and(|t| t.kind == Kind::Word && words.iter().any(|w| t.text.eq_ignore_ascii_case(w)))
}

fn punct_is(t: Option<&Token>, c: &str) -> bool {
    t.is_some_and(|t| t.kind == Kind::Punct && t.text == c)
}

/// "am", "AM", "a.m." (and pm) starting at `i`: pm or not, and the last token.
fn meridiem(tokens: &[Token], i: usize) -> Option<(bool, usize)> {
    let t = tokens.get(i)?;
    if t.kind != Kind::Word {
        return None;
    }
    let lower = t.text.to_ascii_lowercase();
    match lower.as_str() {
        "am" | "pm" => Some((lower == "pm", i)),
        "a" | "p"
            if punct_is(tokens.get(i + 1), ".")
                && adjacent(tokens, i)
                && word_is(tokens.get(i + 2), &["m"])
                && adjacent(tokens, i + 1) =>
        {
            let last = if punct_is(tokens.get(i + 3), ".") && adjacent(tokens, i + 2) {
                i + 3
            } else {
                i + 2
            };
            Some((lower == "p", last))
        }
        _ => None,
    }
}

/// A clock reading starting at `i`.
fn clock(tokens: &[Token], i: usize) -> Option<Clock> {
    let t = tokens.get(i)?;
    if t.kind == Kind::Word {
        let (hour, pm) = match t.text.to_ascii_lowercase().as_str() {
            "noon" | "midday" => (12, true),
            "midnight" => (0, false),
            _ => return None,
        };
        return Some(Clock {
            hour,
            minute: 0,
            pm: Some(pm),
            named: true,
            colon: false,
            last: i,
        });
    }
    if t.kind != Kind::Num || t.text.len() > 2 {
        return None;
    }
    // Part of something else: "3/4", "v2", "$5", "10:30:15".
    if i > 0 && tokens[i - 1].end == t.start {
        let before = &tokens[i - 1];
        if before.kind != Kind::Punct || matches!(before.text, "/" | ":" | "." | "$" | "#") {
            return None;
        }
    }
    let hour: u32 = t.text.parse().ok()?;
    let mut last = i;
    let mut minute = 0;
    let mut colon = false;
    if punct_is(tokens.get(i + 1), ":") && adjacent(tokens, i) {
        let m = tokens
            .get(i + 2)
            .filter(|m| m.kind == Kind::Num && m.text.len() == 2)?;
        if !adjacent(tokens, i + 1) {
            return None;
        }
        minute = m.text.parse().ok()?;
        if minute > 59 {
            return None;
        }
        colon = true;
        last = i + 2;
    }
    // Not the head of something longer: "3/4", "10:30:15", "18.5".
    if adjacent(tokens, last) {
        let next = &tokens[last + 1];
        if next.kind == Kind::Num
            || next.kind == Kind::Punct && matches!(next.text, "/" | ":")
            || next.kind == Kind::Punct
                && next.text == "."
                && adjacent(tokens, last + 1)
                && tokens[last + 2].kind == Kind::Num
        {
            return None;
        }
    }
    let mut pm = None;
    if let Some((is_pm, end)) =
        meridiem(tokens, last + 1).filter(|_| tokens[last + 1].line == t.line)
    {
        pm = Some(is_pm);
        last = end;
    } else if adjacent(tokens, last) && tokens[last + 1].kind == Kind::Word {
        // "7th", "5k": not a clock.
        return None;
    }
    Some(Clock {
        hour,
        minute,
        pm,
        named: false,
        colon,
        last,
    })
}

/// A range connector at `i`: "-", "–", "—", "to", "until", "till", or "and"
/// after "between".
fn connector(tokens: &[Token], i: usize, between: bool) -> bool {
    let t = tokens.get(i);
    ["-", "–", "—"].iter().any(|c| punct_is(t, c))
        || word_is(t, &["to", "until", "till", "thru", "through"])
        || between && word_is(t, &["and"])
}

/// Words after which a clock with no am/pm is a time: "at 2:30", "@ 2:30",
/// "by 7:30", "from 9:15".
const CUES: &[&str] = &["at", "by", "from", "until", "till"];

/// Whether a clock with no am/pm at `i` is introduced as a time. An hour
/// with no minutes is only after "today at" or "tonight at".
fn cued(tokens: &[Token], i: usize, clock: &Clock) -> bool {
    let cue = i > 0 && (word_is(tokens.get(i - 1), CUES) || punct_is(tokens.get(i - 1), "@"));
    cue && (clock.colon || i > 1 && word_is(tokens.get(i - 2), &["today", "tonight"]))
}

/// Every time in the text, in order, skipping the tokens in `taken` (dates).
pub(super) fn find(tokens: &[Token], taken: &[bool]) -> Vec<TimeHit> {
    let mut hits = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if taken[i] {
            i += 1;
            continue;
        }
        let Some(a) = clock(tokens, i) else {
            i += 1;
            continue;
        };
        let between = i > 0 && word_is(tokens.get(i - 1), &["between"]);
        let b = (connector(tokens, a.last + 1, between)
            && !taken.get(a.last + 2).copied().unwrap_or(true))
        .then(|| clock(tokens, a.last + 2))
        .flatten()
        .filter(|b| (b.explicit() || b.colon) && tokens[b.last].line == tokens[i].line);
        // "John 3:16-3:18": with no am/pm on either side a range needs
        // "at", "from", "@" or "between" before it.
        let introduced = between
            || i > 0
                && (word_is(tokens.get(i - 1), &["at", "from"])
                    || punct_is(tokens.get(i - 1), "@"));
        let b = b.filter(|b| a.explicit() || b.explicit() || introduced);
        if let Some(b) = b {
            if let Some((start, end)) = range(&a, &b) {
                hits.push(TimeHit {
                    start,
                    end: Some(end),
                    range: tokens[i].start..tokens[b.last].end,
                    tokens: i..b.last + 1,
                    guessed: !a.explicit() && !b.explicit(),
                });
                i = b.last + 1;
                continue;
            }
        }
        let time = if a.explicit() {
            a.time()
        } else if cued(tokens, i, &a) {
            a.guess()
        } else {
            None
        };
        if let Some(start) = time {
            hits.push(TimeHit {
                start,
                end: None,
                range: tokens[i].start..tokens[a.last].end,
                tokens: i..a.last + 1,
                guessed: !a.explicit(),
            });
        }
        i = a.last + 1;
    }
    hits
}

/// The start and end of "A–B". A start with no am/pm of its own takes the
/// end's, unless that would put it after the end ("11–1pm" is 11am to 1pm).
/// With no am/pm on either side ("14:00–15:30", "2:00–4:00") both are read
/// as [`Clock::guess`] reads them.
fn range(a: &Clock, b: &Clock) -> Option<(NaiveTime, NaiveTime)> {
    let end = if b.explicit() { b.time()? } else { b.guess()? };
    let start = if a.explicit() {
        a.time()?
    } else if let Some(pm) = b.pm {
        match a.with_meridiem(pm) {
            Some(s) if s < end => s,
            _ => a.with_meridiem(!pm)?,
        }
    } else {
        a.guess()?
    };
    (start < end).then_some((start, end))
}
