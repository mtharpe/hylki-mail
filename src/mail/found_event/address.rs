//! US street addresses ("123 Example Ave., Springfield, IL 62701") and 📍
//! lines. A place name with no street address is not a location.

use super::{Kind, Token};
use std::ops::Range;

/// An address found in the text.
#[derive(Debug)]
pub(super) struct AddressHit {
    /// Byte range in the text: the address as written.
    pub(super) range: Range<usize>,
}

const PIN: char = '📍';

const SUFFIXES: &[&str] = &[
    "street",
    "st",
    "avenue",
    "ave",
    "av",
    "boulevard",
    "blvd",
    "road",
    "rd",
    "drive",
    "dr",
    "lane",
    "ln",
    "court",
    "ct",
    "way",
    "place",
    "pl",
    "parkway",
    "pkwy",
    "circle",
    "cir",
    "terrace",
    "ter",
    "highway",
    "hwy",
    "trail",
    "trl",
    "square",
    "sq",
    "pike",
    "loop",
    "row",
    "alley",
    "crossing",
    "xing",
    "plaza",
];

const DIRECTIONS: &[&str] = &[
    "n", "s", "e", "w", "ne", "nw", "se", "sw", "north", "south", "east", "west",
];

const UNITS: &[&str] = &[
    "suite", "ste", "apt", "unit", "floor", "fl", "room", "rm", "bldg", "building",
];

const STATES: &[(&str, &str)] = &[
    ("AL", "Alabama"),
    ("AK", "Alaska"),
    ("AZ", "Arizona"),
    ("AR", "Arkansas"),
    ("CA", "California"),
    ("CO", "Colorado"),
    ("CT", "Connecticut"),
    ("DE", "Delaware"),
    ("DC", "District of Columbia"),
    ("FL", "Florida"),
    ("GA", "Georgia"),
    ("HI", "Hawaii"),
    ("ID", "Idaho"),
    ("IL", "Illinois"),
    ("IN", "Indiana"),
    ("IA", "Iowa"),
    ("KS", "Kansas"),
    ("KY", "Kentucky"),
    ("LA", "Louisiana"),
    ("ME", "Maine"),
    ("MD", "Maryland"),
    ("MA", "Massachusetts"),
    ("MI", "Michigan"),
    ("MN", "Minnesota"),
    ("MS", "Mississippi"),
    ("MO", "Missouri"),
    ("MT", "Montana"),
    ("NE", "Nebraska"),
    ("NV", "Nevada"),
    ("NH", "New Hampshire"),
    ("NJ", "New Jersey"),
    ("NM", "New Mexico"),
    ("NY", "New York"),
    ("NC", "North Carolina"),
    ("ND", "North Dakota"),
    ("OH", "Ohio"),
    ("OK", "Oklahoma"),
    ("OR", "Oregon"),
    ("PA", "Pennsylvania"),
    ("RI", "Rhode Island"),
    ("SC", "South Carolina"),
    ("SD", "South Dakota"),
    ("TN", "Tennessee"),
    ("TX", "Texas"),
    ("UT", "Utah"),
    ("VT", "Vermont"),
    ("VA", "Virginia"),
    ("WA", "Washington"),
    ("WV", "West Virginia"),
    ("WI", "Wisconsin"),
    ("WY", "Wyoming"),
];

/// Every address in the text, in order: 📍 lines, and street addresses that
/// are not already inside one.
pub(super) fn find(text: &str, tokens: &[Token]) -> Vec<AddressHit> {
    let mut hits = pins(text);
    let mut i = 0;
    while i < tokens.len() {
        match street(tokens, i) {
            Some(last) => {
                let range = tokens[i].start..tokens[last].end;
                if !hits
                    .iter()
                    .any(|h| h.range.start <= range.start && range.end <= h.range.end)
                {
                    hits.push(AddressHit { range });
                }
                i = last + 1;
            }
            None => i += 1,
        }
    }
    hits.sort_by_key(|h| h.range.start);
    hits
}

/// Lines that start with 📍: the rest of the line is the place.
fn pins(text: &str) -> Vec<AddressHit> {
    let lead = |c: char| c.is_whitespace() || c == ':' || c == '\u{fe0f}';
    text.lines()
        .filter_map(|line| line.trim_start().strip_prefix(PIN))
        .map(|rest| rest.trim_start_matches(lead).trim_end())
        .filter(|place| !place.is_empty())
        .map(|place| {
            // `place` is a slice of `text`, so its offset is where it starts.
            let start = place.as_ptr() as usize - text.as_ptr() as usize;
            AddressHit {
                range: start..start + place.len(),
            }
        })
        .collect()
}

fn word_in(t: &Token, list: &[&str]) -> bool {
    t.kind == Kind::Word && list.iter().any(|w| t.text.eq_ignore_ascii_case(w))
}

fn capitalized(t: &Token) -> bool {
    t.kind == Kind::Word && t.text.starts_with(|c: char| c.is_uppercase())
}

fn punct(t: Option<&Token>, c: &str) -> bool {
    t.is_some_and(|t| t.kind == Kind::Punct && t.text == c)
}

fn adjacent(tokens: &[Token], a: usize) -> bool {
    tokens.get(a + 1).is_some_and(|b| tokens[a].end == b.start)
}

/// A "." straight after the word at `k` (an abbreviation): the last index.
fn with_period(tokens: &[Token], k: usize) -> usize {
    if punct(tokens.get(k + 1), ".") && adjacent(tokens, k) {
        k + 1
    } else {
        k
    }
}

/// A street address starting at `i`: the index of its last token.
///
/// House number, an optional direction, one to four capitalized name words
/// (or an ordinal such as "5th"), a street suffix; then optionally a unit,
/// and a city with a state (abbreviated or in full) and ZIP code.
fn street(tokens: &[Token], i: usize) -> Option<usize> {
    let number = tokens.get(i)?;
    if number.kind != Kind::Num || number.text.len() > 6 || adjacent(tokens, i) {
        return None;
    }
    // Not the tail of something ("A12", "#12"), but "📍12 Example St" is fine.
    if i > 0 && tokens[i - 1].end == number.start && !tokens[i - 1].text.starts_with(PIN) {
        return None;
    }
    let line = number.line;
    let on_line = |k: usize| tokens.get(k).filter(|t| t.line == line);
    let mut k = i + 1;
    if on_line(k).is_some_and(|t| word_in(t, DIRECTIONS) && capitalized(t)) {
        k = with_period(tokens, k) + 1;
    }
    let mut names = 0;
    let mut suffix = None;
    while names <= 4 {
        let t = on_line(k)?;
        if names > 0 && capitalized(t) && word_in(t, SUFFIXES) {
            suffix = Some(with_period(tokens, k));
            break;
        }
        if capitalized(t) {
            k += 1;
        } else if t.kind == Kind::Num
            && adjacent(tokens, k)
            && on_line(k + 1).is_some_and(|s| word_in(s, &["st", "nd", "rd", "th"]))
        {
            k += 2;
        } else {
            return None;
        }
        names += 1;
    }
    let mut last = suffix?;
    // A unit: "Suite 200", "Apt. 3B", "#4".
    let mut k = last + 1;
    if punct(on_line(k), ",") {
        k += 1;
    }
    if on_line(k).is_some_and(|t| word_in(t, UNITS)) {
        let n = with_period(tokens, k) + 1;
        if on_line(n).is_some_and(|t| t.kind != Kind::Punct) {
            last = if adjacent(tokens, n) && on_line(n + 1).is_some_and(|t| t.kind != Kind::Punct) {
                n + 1
            } else {
                n
            };
        }
    } else if punct(on_line(k), "#") && on_line(k + 1).is_some_and(|t| t.kind == Kind::Num) {
        last = k + 1;
    }
    Some(city_state_zip(tokens, last).unwrap_or(last))
}

/// ", Springfield, IL 62701" after the street: the index of its last token,
/// when a city and a state are there.
fn city_state_zip(tokens: &[Token], street_end: usize) -> Option<usize> {
    let line = tokens[street_end].line;
    let on_line = |k: usize| tokens.get(k).filter(|t| t.line == line);
    let mut k = street_end + 1;
    if punct(on_line(k), ",") {
        k += 1;
    }
    // The capitalized words that follow, commas between them allowed.
    let mut words = Vec::new();
    while words.len() < 6 {
        match on_line(k) {
            Some(t) if capitalized(t) => words.push(k),
            Some(t) if t.kind == Kind::Punct && t.text == "," && !words.is_empty() => {}
            _ => break,
        }
        k += 1;
    }
    // The city is at least one word; the state is what follows it.
    let state_end = (1..words.len()).find_map(|w| state_at(tokens, &words[w..]))?;
    let mut last = state_end;
    let zip = on_line(last + 1).filter(|t| t.kind == Kind::Num && t.text.len() == 5);
    if zip.is_some() {
        last += 1;
        if punct(on_line(last + 1), "-")
            && adjacent(tokens, last)
            && on_line(last + 2).is_some_and(|t| t.kind == Kind::Num && t.text.len() == 4)
        {
            last += 2;
        }
    }
    Some(last)
}

/// A state starting at the first of `words`: the index of its last token.
fn state_at(tokens: &[Token], words: &[usize]) -> Option<usize> {
    let first = &tokens[words[0]];
    if first.text.len() == 2 && first.text.chars().all(|c| c.is_ascii_uppercase()) {
        return STATES
            .iter()
            .any(|(abbr, _)| *abbr == first.text)
            .then_some(words[0]);
    }
    STATES.iter().find_map(|(_, name)| {
        let parts: Vec<&str> = name.split(' ').collect();
        let matched = parts.len() <= words.len()
            && parts
                .iter()
                .zip(words)
                .all(|(p, &w)| tokens[w].text.eq_ignore_ascii_case(p));
        // Consecutive tokens only: "New, York" is not a state.
        let consecutive = words[..parts.len().min(words.len())]
            .windows(2)
            .all(|w| w[1] == w[0] + 1);
        (matched && consecutive).then(|| words[parts.len() - 1])
    })
}
