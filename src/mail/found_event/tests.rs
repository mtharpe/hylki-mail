//! Detection tests. "Now" is Friday 13 November 2026, 10:00 local time, and
//! a message was sent at 09:00 the same morning unless a test says otherwise.
//! Every name and address is invented.

use super::{find_event, scan_text, FoundEvent};
use chrono::{DateTime, FixedOffset, Local, NaiveDate, NaiveTime, TimeZone};

fn now() -> DateTime<Local> {
    Local
        .with_ymd_and_hms(2026, 11, 13, 10, 0, 0)
        .single()
        .unwrap()
}

/// A message sent at 09:00 local time on the given day.
fn sent_on(y: i32, m: u32, d: u32) -> DateTime<FixedOffset> {
    Local
        .with_ymd_and_hms(y, m, d, 9, 0, 0)
        .single()
        .unwrap()
        .fixed_offset()
}

fn sent() -> DateTime<FixedOffset> {
    sent_on(2026, 11, 13)
}

fn find(text: &str) -> Option<FoundEvent> {
    find_event(text, sent(), now(), true)
}

fn day(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

fn at(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).unwrap()
}

fn date_of(text: &str) -> Option<NaiveDate> {
    find(text).map(|e| e.date)
}

fn start_of(text: &str) -> Option<NaiveTime> {
    find(text).and_then(|e| e.start)
}

fn location_of(text: &str) -> Option<String> {
    find(text).and_then(|e| e.location)
}

const BIN_SCRUB: &str = "Hi there,\n\
\n\
Good news! Your bin cleaning is booked. We will be there in 5 days on 11/18/26. \
Please have your bins out by the curb by 7am that day.\n\
\n\
📍 123 Example Ave., Springfield, IL 62701\n\
\n\
Thanks,\n\
Example Bin Wash";

#[test]
fn bin_scrub_example() {
    let event = find(BIN_SCRUB).expect("an event");
    assert_eq!(event.date, day(2026, 11, 18));
    assert_eq!(event.start, Some(at(7, 0)));
    assert_eq!(event.end, None);
    assert_eq!(
        event.location.as_deref(),
        Some("123 Example Ave., Springfield, IL 62701")
    );
}

#[test]
fn written_out_dates() {
    assert_eq!(
        date_of("See you Wednesday, November 18."),
        Some(day(2026, 11, 18))
    );
    assert_eq!(date_of("The fair is Nov 18."), Some(day(2026, 11, 18)));
    assert_eq!(date_of("Nov. 18 works for us."), Some(day(2026, 11, 18)));
    assert_eq!(date_of("Join us on 18 November."), Some(day(2026, 11, 18)));
    assert_eq!(
        date_of("Join us on the 18th of November."),
        Some(day(2026, 11, 18))
    );
    assert_eq!(
        date_of("Recital: December 3rd, 2026"),
        Some(day(2026, 12, 3))
    );
    assert_eq!(
        date_of("Opening night is Sept 9, 2027."),
        Some(day(2027, 9, 9))
    );
    // A month word in lower case is an ordinary word.
    // Names in any case, but "may" and "march" in lower case are verbs.
    assert_eq!(date_of("see you nov 18 at 7pm"), Some(day(2026, 11, 18)));
    assert_eq!(
        date_of("wednesday, november 18 at 7pm"),
        Some(day(2026, 11, 18))
    );
    assert_eq!(date_of("SEE YOU NOV 18 AT 7PM"), Some(day(2026, 11, 18)));
    assert_eq!(date_of("You may 5 times try."), None);
    assert_eq!(date_of("We march 5 miles."), None);
    // A month and a year with no day is not a day.
    assert_eq!(date_of("Coming in December 2026."), None);
}

#[test]
fn relative_words() {
    // Sent Friday 13 November.
    assert_eq!(date_of("See you tomorrow!"), Some(day(2026, 11, 14)));
    assert_eq!(date_of("We'll come in 5 days."), Some(day(2026, 11, 18)));
    assert_eq!(date_of("We'll come in five days."), Some(day(2026, 11, 18)));
    assert_eq!(date_of("Back in 2 weeks."), Some(day(2026, 11, 27)));
    assert_eq!(date_of("Lunch this Friday?"), Some(day(2026, 11, 13)));
    assert_eq!(date_of("Lunch this Saturday?"), Some(day(2026, 11, 14)));
    // "next" is the named day of next week.
    assert_eq!(date_of("Lunch next Saturday?"), Some(day(2026, 11, 21)));
    assert_eq!(date_of("Lunch next Tuesday?"), Some(day(2026, 11, 17)));
    assert_eq!(date_of("Lunch next Friday?"), Some(day(2026, 11, 20)));
    // Anchored to the message, not to today.
    let old = find_event("See you tomorrow!", sent_on(2026, 11, 12), now(), true);
    assert_eq!(old.map(|e| e.date), Some(day(2026, 11, 13)));
}

#[test]
fn time_formats() {
    assert_eq!(start_of("Nov 18 at 7am"), Some(at(7, 0)));
    assert_eq!(start_of("Nov 18, 7:00 AM"), Some(at(7, 0)));
    assert_eq!(start_of("Nov 18 at 7:30 p.m."), Some(at(19, 30)));
    assert_eq!(start_of("Nov 18 at 19:00"), Some(at(19, 0)));
    assert_eq!(start_of("Nov 18 at noon"), Some(at(12, 0)));
    assert_eq!(start_of("Nov 18 at 12 noon"), Some(at(12, 0)));
    assert_eq!(start_of("Nov 18 at 12pm"), Some(at(12, 0)));
    assert_eq!(start_of("Nov 18 from 9 AM"), Some(at(9, 0)));
    // A time may come before its date.
    assert_eq!(start_of("At 6pm on Nov 18 we meet."), Some(at(18, 0)));
    // A clock with no am/pm only after at/by/from/until, read the US way.
    assert_eq!(start_of("Pickup Nov 18 at 2:30"), Some(at(14, 30)));
    assert_eq!(start_of("Pickup Nov 18 at 9:15"), Some(at(9, 15)));
    assert_eq!(start_of("Pickup Nov 18 at 12:30"), Some(at(12, 30)));
    assert_eq!(start_of("Pickup Nov 18 by 07:30"), Some(at(7, 30)));
    assert_eq!(start_of("Pickup Nov 18 @ 6:45"), Some(at(18, 45)));
    let sermon = find("Nov 18 sermon on John 3:16").expect("an event");
    assert_eq!((sermon.date, sermon.start), (day(2026, 11, 18), None));
    // "a" after a day is an article unless ".m." follows.
    assert_eq!(
        start_of("Saturday, Nov 21 a potluck at 6pm"),
        Some(at(18, 0))
    );
}

#[test]
fn ranges_set_end() {
    let span = |text: &str| find(text).map(|e| (e.start, e.end));
    assert_eq!(
        span("Nov 18, 2–4pm"),
        Some((Some(at(14, 0)), Some(at(16, 0))))
    );
    assert_eq!(
        span("Nov 18 from 2pm to 4pm"),
        Some((Some(at(14, 0)), Some(at(16, 0))))
    );
    assert_eq!(
        span("Nov 18 9:30-11am"),
        Some((Some(at(9, 30)), Some(at(11, 0))))
    );
    assert_eq!(
        span("Nov 18 11-1pm"),
        Some((Some(at(11, 0)), Some(at(13, 0))))
    );
    assert_eq!(
        span("Nov 18 from 14:00 - 15:30"),
        Some((Some(at(14, 0)), Some(at(15, 30))))
    );
    // With no am/pm on either side, a range needs at/from/@/between.
    assert_eq!(span("Nov 18. Read John 3:16-3:18"), Some((None, None)));
    assert_eq!(span("Nov 18 score 2:30 to 3:15"), Some((None, None)));
    assert_eq!(
        span("Nov 18 between 2 and 4 pm"),
        Some((Some(at(14, 0)), Some(at(16, 0))))
    );
    // A single time sets no end.
    assert_eq!(span("Nov 18 at 2pm"), Some((Some(at(14, 0)), None)));
}

#[test]
fn date_without_time_is_all_day() {
    let event = find("The book sale is on Saturday, November 21.").expect("an event");
    assert_eq!(event.date, day(2026, 11, 21));
    assert_eq!(event.start, None);
    assert_eq!(event.end, None);
    assert_eq!(event.location, None);
}

#[test]
fn time_without_date_is_none() {
    assert!(find("Call me at 7pm.").is_none());
    assert!(find("The shop is open 9am-5pm at 456 Oak Street.").is_none());
    assert!(find("Nothing to see here.").is_none());
}

#[test]
fn yearless_rolls_forward() {
    assert_eq!(date_of("Pickup on Jan 5"), Some(day(2027, 1, 5)));
    // A day and month alone in numbers needs a weekday or a time beside it.
    assert_eq!(date_of("Pickup Thu 11/19"), Some(day(2026, 11, 19)));
    assert_eq!(date_of("Pickup Thursday, 11/19"), Some(day(2026, 11, 19)));
    assert_eq!(date_of("Pickup 11/20 at 9am"), Some(day(2026, 11, 20)));
    assert_eq!(date_of("Pickup 11/20 @ 9am"), Some(day(2026, 11, 20)));
    assert_eq!(date_of("Pickup on 11/20"), None);
    assert_eq!(date_of("Pickup on Nov 13"), Some(day(2026, 11, 13)));
    // Two-digit years are this century.
    assert_eq!(date_of("Pickup on 1/5/27"), Some(day(2027, 1, 5)));
    // Day first when the locale says so.
    assert_eq!(
        find_event("Pickup on 18/11/26", sent(), now(), false).map(|e| e.date),
        Some(day(2026, 11, 18))
    );
    assert_eq!(
        find_event("Pickup on 18.11.2026", sent(), now(), false).map(|e| e.date),
        Some(day(2026, 11, 18))
    );
    assert_eq!(date_of("Pickup on 2026-11-18"), Some(day(2026, 11, 18)));
}

#[test]
fn ambiguous_past_numeric_dropped() {
    // Month first, 11/12/26 is 12 November: past. It is not read as 11 December.
    assert!(find("Pickup on 11/12/26 at 9am").is_none());
    // Day first, 12/11/26 is 12 November: past. It is not read as 11 December.
    assert!(find_event("Pickup on 12/11/26 at 9am", sent(), now(), false).is_none());
    // Not a date in the locale's order at all.
    assert!(find("Pickup on 18/11/26 at 9am").is_none());
}

#[test]
fn newsletter_offers_at_most_one_future_date() {
    let newsletter = "Our fall sale ended 10/31/26, and last year's ran to 11/20/25.\n\
        Save the date: the 2028 gala is Jan 15, 2028.\n\
        Sale ends 11/30! Offer valid through Dec 5. Expires 12/1/26.\n\
        Doors open for the craft fair on Nov 27 at 6am.\n\
        The winter market is on Dec 12 at 10am.";
    let event = find(newsletter).expect("one event");
    assert_eq!(event.date, day(2026, 11, 27));
    assert_eq!(event.start, Some(at(6, 0)));

    // Only deadlines, past dates and far-off dates: nothing to offer.
    let deadlines = "Sale ends 11/30! Offer valid through Dec 5. Expires 12/1/26.\n\
        Last chance until Nov 20. Our 2025 sale was 11/20/25.\n\
        Members' week returns January 4, 2028.";
    assert!(find(deadlines).is_none());
}

#[test]
fn quoted_and_signature_dates_ignored() {
    let reply = "Sounds good to me.\n\
        \n\
        On Thu, Nov 12, 2026 at 9:00 AM Ann Example <ann@example.com> wrote:\n\
        > Let's meet Nov 20 at 3pm at 456 Oak Street.\n";
    let text = scan_text(reply);
    assert!(text.contains("Sounds good"));
    assert!(find(&text).is_none(), "{text:?}");

    let wrapped_attribution = "Fine.\n\
        On Thu, Nov 12, 2026 at 9:00 AM Ann Example\n\
        <ann@example.com> wrote:\n\
        > Let's meet Nov 20 at 3pm.\n";
    assert!(find(&scan_text(wrapped_attribution)).is_none());

    let bare_quote = "Yes please.\n> Shall we say Nov 20 at 3pm?\n";
    assert!(find(&scan_text(bare_quote)).is_none());

    let signed = "Thanks!\n-- \nJo Example\nOffice hours Dec 1, 9am-5pm\n";
    assert!(find(&scan_text(signed)).is_none());

    let outlook = "Works for me.\n\
        \n\
        -----Original Message-----\n\
        From: Ann Example\n\
        Sent: Thursday, November 12, 2026 9:00 AM\n\
        Let's meet Nov 20 at 3pm.\n";
    assert!(find(&scan_text(outlook)).is_none());

    let html = "<html><body><div>Sounds good.</div>\
        <div class=\"gmail_quote\"><div class=\"gmail_attr\">On Thu, Nov 12, 2026 Ann Example wrote:<br></div>\
        <blockquote class=\"gmail_quote\">Let's meet Nov 20 at 3pm.</blockquote></div>\
        <div class=\"gmail_signature\">Jo Example, office hours Dec 1 9am</div></body></html>";
    let text = scan_text(html);
    assert!(text.contains("Sounds good"));
    assert!(find(&text).is_none(), "{text:?}");

    // The reader's own document around a plain-text message keeps its lines.
    let plain_doc = "<!doctype html><html><head><style>body{margin:0;white-space:pre-wrap}</style>\
        </head><body>Meet Nov 20 at 3pm.\n\n&gt; Or Nov 21 at 4pm?\n</body></html>";
    let text = scan_text(plain_doc);
    assert_eq!(text, "Meet Nov 20 at 3pm.");

    // The message's own text still counts.
    let own = scan_text("Let's meet Nov 20 at 3pm.\n\nOn Thu, Ann wrote:\n> ok\n");
    assert_eq!(find(&own).map(|e| e.start), Some(Some(at(15, 0))));
}

#[test]
fn relative_date_from_old_message_is_past() {
    let three_weeks_ago = sent_on(2026, 10, 23);
    assert!(find_event("We will be there in 5 days.", three_weeks_ago, now(), true).is_none());
    assert!(find_event("See you tomorrow at 9am.", three_weeks_ago, now(), true).is_none());
    // Earlier today is past too.
    assert!(find("Today at 8am in the hall.").is_none());
    assert_eq!(start_of("Today at 4pm in the hall."), Some(at(16, 0)));
    // More than twelve months away.
    assert!(find("Reunion on 11/20/27.").is_none());
    assert!(find("Reunion on Nov 14, 2027.").is_none());
}

#[test]
fn address_patterns_us_only() {
    assert_eq!(
        location_of("Nov 18 at 9am at 123 Example Ave., Springfield, IL 62701."),
        Some("123 Example Ave., Springfield, IL 62701".into())
    );
    assert_eq!(
        location_of("Nov 18 at 9am, 456 Oak Street"),
        Some("456 Oak Street".into())
    );
    assert_eq!(
        location_of("Nov 18 at 9am\n789 N. Maple Dr. Suite 200, Lakeview, Ohio 43000"),
        Some("789 N. Maple Dr. Suite 200, Lakeview, Ohio 43000".into())
    );
    assert_eq!(
        location_of("Nov 18 at 9am: 16 Example Blvd, Fairview Indiana 46000-1234"),
        Some("16 Example Blvd, Fairview Indiana 46000-1234".into())
    );
    assert_eq!(
        location_of("Nov 18 at 9am at 22 W 5th St, New York, NY 10001"),
        Some("22 W 5th St, New York, NY 10001".into())
    );
    assert_eq!(
        location_of("Nov 18 at 9am\n📍 The Example Community Hall"),
        Some("The Example Community Hall".into())
    );
    // A place name alone, or a street with no suffix, is no location.
    assert_eq!(
        location_of("Nov 18 at 9am in The Example Hall, Room 12"),
        None
    );
    assert_eq!(location_of("Nov 18 at 9am at 123 Main"), None);
    assert_eq!(location_of("Nov 18 at 9am, bring 3 Big Dogs"), None);
    assert_eq!(
        location_of("Nov 18 at 9am, Musterstraße 5, 10115 Berlin"),
        None
    );
}

#[test]
fn spans_cover_matched_text() {
    let event = find(BIN_SCRUB).expect("an event");
    let covered: Vec<&str> = event.spans.iter().map(|r| &BIN_SCRUB[r.clone()]).collect();
    assert_eq!(
        covered,
        ["11/18/26", "7am", "123 Example Ave., Springfield, IL 62701"]
    );

    let text = "Tour: Wednesday, November 18, 2–4pm";
    let event = find(text).expect("an event");
    let covered: Vec<&str> = event.spans.iter().map(|r| &text[r.clone()]).collect();
    assert_eq!(covered, ["Wednesday, November 18", "2–4pm"]);

    let text = "Pickup Thu 11/19 at 3pm";
    let event = find(text).expect("an event");
    let covered: Vec<&str> = event.spans.iter().map(|r| &text[r.clone()]).collect();
    assert_eq!(covered, ["Thu 11/19", "3pm"]);

    let text = "Coffee tomorrow at 7:30 a.m.?";
    let event = find(text).expect("an event");
    let covered: Vec<&str> = event.spans.iter().map(|r| &text[r.clone()]).collect();
    assert_eq!(covered, ["tomorrow", "7:30 a.m."]);
}

#[test]
fn a_forwarded_notice_is_still_scanned() {
    let forward = "FYI\n\n---------- Forwarded message ---------\n\
        From: Example Bin Wash <hello@example.com>\n\
        Date: Thu, Nov 12, 2026\n\n\
        We will be there on 11/18/26 by 7am.\n";
    let event = find(&scan_text(forward)).expect("an event");
    assert_eq!(
        (event.date, event.start),
        (day(2026, 11, 18), Some(at(7, 0)))
    );
}

#[test]
fn today_and_tonight_need_a_time() {
    assert!(find("Thanks for shopping with us today!").is_none());
    assert!(find("Order today and save. Store opens 9am.").is_none());
    assert!(find("Dinner tonight?").is_none());
    assert_eq!(start_of("Dinner tonight at 7"), Some(at(19, 0)));
    assert_eq!(start_of("Dinner tonight at 7:30"), Some(at(19, 30)));
    assert_eq!(start_of("Call today at 3pm"), Some(at(15, 0)));
    assert_eq!(start_of("Party 8pm tonight"), Some(at(20, 0)));
}

#[test]
fn yearless_dates_are_nearest_the_sent_date() {
    let sent_nov_12 = sent_on(2026, 11, 12);
    assert!(find_event(
        "Your order placed Nov 10 has shipped.",
        sent_nov_12,
        now(),
        true
    )
    .is_none());
    assert!(find_event(
        "Statement for Thu 11/5 at 9am is ready.",
        sent_nov_12,
        now(),
        true
    )
    .is_none());
    // An invitation from Nov 1 to Nov 7, read on Nov 13: past, not next year.
    assert!(find_event("Party Nov 7 at 7pm", sent_on(2026, 11, 1), now(), true).is_none());
    // Early next year from a November message.
    assert_eq!(date_of("Recital on Feb 2 at 6pm"), Some(day(2027, 2, 2)));
}

#[test]
fn fractions_ratings_and_versions_are_not_dates() {
    assert!(find("Add 3/4 cup of sugar.").is_none());
    assert!(find("Rated 4/5 stars by readers").is_none());
    assert!(find("We give it a 10/10.").is_none());
    assert!(find_event("Support 24/7 for you", sent(), now(), false).is_none());
    assert!(find("Firefox 1.2.27 is out").is_none());
    assert!(find("Release 12.1.26 notes").is_none());
}

#[test]
fn a_colon_after_a_date_is_a_heading() {
    let event = find("Sat, Nov 21: market, 6pm").expect("an event");
    assert_eq!(
        (event.date, event.start),
        (day(2026, 11, 21), Some(at(18, 0)))
    );
    let event = find("Nov 18: call (555) 123-4567").expect("an event");
    assert_eq!((event.date, event.start), (day(2026, 11, 18), None));
    assert_eq!(start_of("11/18/26: pickup at 7am"), Some(at(7, 0)));
}

#[test]
fn a_pin_in_mid_line_marks_the_address() {
    assert_eq!(
        location_of("Nov 18 at 7pm 📍12 Example St"),
        Some("12 Example St".into())
    );
}

#[test]
fn relative_dates_count_from_the_sent_day_in_local_time() {
    let pacific = FixedOffset::west_opt(8 * 3600).unwrap();
    let sent = pacific
        .with_ymd_and_hms(2026, 11, 12, 23, 30, 0)
        .single()
        .unwrap();
    let expected = sent.with_timezone(&Local).date_naive().succ_opt().unwrap();
    let event = find_event("See you tomorrow at 9pm", sent, now(), true).expect("an event");
    assert_eq!((event.date, event.start), (expected, Some(at(21, 0))));
}

#[test]
fn a_line_ending_in_wrote_is_not_always_an_attribution() {
    let body = "Here's what the coach wrote:\nPractice Nov 18 at 5pm.\n";
    assert_eq!(start_of(&scan_text(body)), Some(at(17, 0)));
}

#[test]
fn only_the_head_of_a_huge_message_is_scanned() {
    let filler = "é filler line with nothing in it\n".repeat(3000);
    assert!(filler.len() > super::SCAN_LIMIT);
    assert!(find(&format!("{filler}Nov 18 at 7pm")).is_none());
    let event = find(&format!("Nov 18 at 7pm\n{filler}")).expect("an event");
    assert_eq!(event.start, Some(at(19, 0)));
}

#[test]
fn a_weekday_must_match_its_date() {
    assert!(find("Sun 1/2 price brunch").is_none());
    assert!(find("Sat & Sun 1/2 off everything").is_none());
    assert!(find("We sat 3/4 of the way back at 7am").is_none());
    // 18 November 2026 is a Wednesday.
    assert!(find("Friday, November 18 at 7pm").is_none());
    let event = find("Thu 11/19 at 7pm").expect("an event");
    assert_eq!(
        (event.date, event.start),
        (day(2026, 11, 19), Some(at(19, 0)))
    );
}

#[test]
fn a_deadline_before_an_attached_time_is_no_event() {
    assert!(find("Sale ends at 11:59pm tonight!").is_none());
    assert!(find("Order by 2pm today for same-day shipping.").is_none());
    assert!(find(BIN_SCRUB).is_some());
    // "by" is a deadline only for today and tonight.
    assert_eq!(
        start_of("Bins out by 7am tomorrow, please."),
        Some(at(7, 0))
    );
}

#[test]
fn tonight_at_twelve_is_midnight() {
    let event = find("Party tonight at 12").expect("an event");
    assert_eq!(
        (event.date, event.start),
        (day(2026, 11, 14), Some(at(0, 0)))
    );
}

#[test]
fn a_yearless_date_long_gone_this_year_is_next_years() {
    // Sent in November: June and August are months ago, so next year's.
    assert_eq!(
        find("Save the date: June 5 at 6pm").map(|e| (e.date, e.start)),
        Some((day(2027, 6, 5), Some(at(18, 0))))
    );
    assert_eq!(date_of("Aug 5 at 7pm"), Some(day(2027, 8, 5)));
    // A few days ago is just past.
    let sent_nov_12 = sent_on(2026, 11, 12);
    assert!(find_event(
        "Your order placed Nov 10 has shipped.",
        sent_nov_12,
        now(),
        true
    )
    .is_none());
    // A time may follow a heading's colon a few words on.
    assert_eq!(start_of("11/18: pickup at 7am"), Some(at(7, 0)));
}
