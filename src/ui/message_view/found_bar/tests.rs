use super::*;
use crate::config::{ClockStyle, DateStyle};
use chrono::{NaiveDate, NaiveTime, TimeZone};

fn message() -> Message {
    let mut m = crate::ui::message_view::tests::msg_for_print();
    m.account_id = 1;
    m.id = 7;
    m.folder_id = 2;
    m.from_name = "Bin Scrub".into();
    m.from_addr = "notices@binscrub.example".into();
    m.subject = "Your service visit".into();
    m.message_id = "visit-1@binscrub.example".into();
    m
}

fn event(start: Option<(u32, u32)>) -> FoundEvent {
    FoundEvent {
        date: NaiveDate::from_ymd_opt(2026, 11, 18).unwrap(),
        start: start.map(|(h, m)| NaiveTime::from_hms_opt(h, m, 0).unwrap()),
        end: None,
        location: Some("4821 Example Ave., Springfield, IL 62704".into()),
        spans: Vec::new(),
    }
}

fn on() -> FoundContext {
    FoundContext {
        on: true,
        ..Default::default()
    }
}

#[test]
fn bar_text_formats() {
    let _style = crate::datefmt::TEST_STYLE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    crate::datefmt::set_style(DateStyle::MonthFirst, ClockStyle::Twelve);
    let m = message();
    assert_eq!(found_title(&m), "Bin Scrub");
    assert_eq!(
        bar_line(&found_title(&m), &event(Some((7, 0)))),
        "Bin Scrub · Wed, Nov 18, 7:00 AM"
    );
    // No time: an all-day event, the day alone.
    assert_eq!(
        bar_line(&found_title(&m), &event(None)),
        "Bin Scrub · Wed, Nov 18"
    );
    crate::datefmt::set_style(DateStyle::DayFirst, ClockStyle::TwentyFour);
    assert_eq!(
        bar_line("Bin Scrub", &event(Some((19, 30)))),
        "Bin Scrub · Wed, 18 Nov, 19:30"
    );
    crate::datefmt::set_style(DateStyle::System, ClockStyle::System);

    // No display name: the subject names the event.
    let mut nameless = message();
    nameless.from_name = "  ".into();
    assert_eq!(found_title(&nameless), "Your service visit");

    // The bar: the day number, the line, the address under it, the button
    // and the ✕, the sender's words escaped.
    let mut odd = message();
    odd.from_name = "Bins <&> Co".into();
    let (html, _) = found_view(&on(), &odd, Some(&event(Some((7, 0)))), &[], false, false);
    assert!(
        html.contains("<div class=\"hylki-fev-day\">18</div>"),
        "{html}"
    );
    assert!(html.contains("Bins &lt;&amp;&gt; Co"), "{html}");
    assert!(
        html.contains("4821 Example Ave., Springfield, IL 62704"),
        "{html}"
    );
    assert!(html.contains("data-fev=\"add\""), "{html}");
    assert!(html.contains("Add to Calendar"), "{html}");
    assert!(html.contains("data-fev=\"x\""), "{html}");
    // Keyed by account, folder and UID, on both buttons.
    assert_eq!(html.matches("data-key=\"1:2:7\"").count(), 2, "{html}");
    assert!(!html.contains("data-key=\"1:7\""), "{html}");
}

/// Two messages with the same UID in different folders of one account,
/// both shown in one expanded conversation: each card keeps its own scan,
/// its own bar (under its own key) and its own click. A UID is only unique
/// inside its folder, so a key without the folder mixed them up.
#[test]
fn same_uid_in_two_folders_keeps_two_bars() {
    let mut inbox = message();
    inbox.folder_id = 2;
    inbox.body = "Bin Scrub comes on 11/18/26 by 7am.".into();
    let mut archive = message();
    archive.folder_id = 9;
    archive.message_id = "dentist-4@clinic.example".into();
    archive.from_name = "Dr Molar".into();
    archive.body = "Your cleaning is on 12/02/26 at 3pm.".into();
    assert_eq!((inbox.account_id, inbox.id), (archive.account_id, archive.id));
    let thread = vec![inbox.clone(), archive.clone()];

    let mut found = Found {
        ctx: on(),
        ..Default::default()
    };
    let jobs = found.plan(&thread, |_| false);
    assert_eq!(
        jobs.iter().map(|j| j.key).collect::<Vec<_>>(),
        [(1, 2, 7), (1, 9, 7)],
        "both bodies are scanned"
    );
    // Planned again with nothing new: neither is scanned twice.
    assert!(found.plan(&thread, |_| false).is_empty());

    // The answers come back in either order; each lands on its own card.
    let bins = event(Some((7, 0)));
    let mut dentist = event(Some((15, 0)));
    dentist.date = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
    dentist.location = None;
    assert!(found.land(
        jobs[1].key,
        jobs[1].hash,
        Some(Box::new(dentist)),
        vec!["3pm".into()]
    ));
    assert!(found.land(jobs[0].key, jobs[0].hash, Some(Box::new(bins)), vec!["7am".into()]));
    // An answer for a body no longer shown is let go.
    assert!(!found.land((1, 9, 7), 0xdead, None, Vec::new()));

    let bar = |m: &Message| {
        let (event, needles) = found.scanned(found_id(m));
        found_view(&found.ctx, m, event, needles, false, false)
    };
    let (inbox_html, inbox_words) = bar(&inbox);
    let (archive_html, archive_words) = bar(&archive);
    assert!(inbox_html.contains("Bin Scrub · "), "{inbox_html}");
    assert!(!inbox_html.contains("Dr Molar"), "{inbox_html}");
    assert!(inbox_html.contains("data-key=\"1:2:7\""), "{inbox_html}");
    assert!(archive_html.contains("Dr Molar · "), "{archive_html}");
    assert!(!archive_html.contains("Bin Scrub"), "{archive_html}");
    assert!(archive_html.contains("data-key=\"1:9:7\""), "{archive_html}");
    assert_eq!(inbox_words, ["7am"]);
    assert_eq!(archive_words, ["3pm"]);

    // Each card's container carries its own key, so a patch finds its own.
    assert_eq!(
        found_row_html(found_id(&archive), ""),
        "<div class=\"hylki-fev\" data-key=\"1:9:7\"></div>"
    );

    // A click names its card by its full key.
    let click = |folder_id| FoundClick {
        account_id: 1,
        folder_id,
        id: 7,
    };
    assert_eq!(resolve_click(&thread, click(Some(9))), Resolved::One(&archive));
    assert_eq!(resolve_click(&thread, click(Some(2))), Resolved::One(&inbox));
    assert_eq!(resolve_click(&thread, click(Some(4))), Resolved::Missing);
    // An old-format click (a page from an older build) is not guessed at
    // when two cards answer to it...
    assert_eq!(resolve_click(&thread, click(None)), Resolved::Ambiguous);
    // ...and is taken when only one does.
    assert_eq!(
        resolve_click(std::slice::from_ref(&inbox), click(None)),
        Resolved::One(&inbox)
    );

    // One card leaves the conversation: its scan goes, the other's stays.
    let only = vec![inbox.clone()];
    assert!(found.plan(&only, |_| false).is_empty());
    assert!(found.scanned((1, 9, 7)).0.is_none());
    assert!(found.scanned((1, 2, 7)).0.is_some());
}

#[test]
fn skips_invites_and_special_folders() {
    let m = message();
    let found = event(Some((7, 0)));
    let words = vec!["11/18/26".to_string()];
    assert!(offered(&on(), &m, false, false));
    let (html, under) = found_view(&on(), &m, Some(&found), &words, false, false);
    assert!(!html.is_empty());
    assert_eq!(under, words);

    // An invitation has its own card.
    assert!(!offered(&on(), &m, true, false));
    assert_eq!(
        found_view(&on(), &m, Some(&found), &words, true, false),
        (String::new(), Vec::new())
    );
    // Mail filed in Sent.
    assert!(!offered(&on(), &m, false, true));
    assert!(!wants_scan(&on(), &m, true));
    // Spam, Trash, Sent or Drafts, as the app names them.
    let mut ctx = on();
    ctx.quiet_folders.insert((1, 2));
    assert!(!offered(&ctx, &m, false, false));
    assert!(!wants_scan(&ctx, &m, false));
    assert_eq!(
        found_view(&ctx, &m, Some(&found), &words, false, false),
        (String::new(), Vec::new())
    );
    // The same folder number in another account is not quiet.
    let mut other = message();
    other.account_id = 3;
    assert!(offered(&ctx, &other, false, false));
    // Nothing found: no bar.
    assert_eq!(
        found_view(&on(), &m, None, &words, false, false),
        (String::new(), Vec::new())
    );
}

#[test]
fn setting_off_hides_everything() {
    let m = message();
    let off = FoundContext::default();
    assert!(!off.on);
    assert!(!wants_scan(&off, &m, false), "nothing is scanned");
    assert!(!offered(&off, &m, false, false));
    assert_eq!(
        found_view(
            &off,
            &m,
            Some(&event(Some((7, 0)))),
            &["7am".to_string()],
            false,
            false
        ),
        (String::new(), Vec::new()),
        "no bar and no underlines"
    );
}

#[test]
fn highlight_spans_map_to_plain_text_view() {
    let sent = chrono::FixedOffset::west_opt(5 * 3600)
        .unwrap()
        .with_ymd_and_hms(2026, 11, 13, 9, 0, 0)
        .unwrap();
    let now = chrono::Local
        .with_ymd_and_hms(2026, 11, 13, 10, 0, 0)
        .unwrap();

    // A plain-text message: each underline is text the card shows.
    let plain = "Bin Scrub will be there in 5 days on 11/18/26. Please leave your bins \
                 by the curb by 7am that day, thanks!\n\n📍 4821 Example Ave., Springfield, IL 62704\n";
    let (found, words) = scan(plain, sent, now, true);
    let found = found.expect("an event");
    assert_eq!(found.date, NaiveDate::from_ymd_opt(2026, 11, 18).unwrap());
    assert!(words.iter().any(|w| w == "11/18/26"), "{words:?}");
    assert!(words.iter().any(|w| w == "7am"), "{words:?}");
    assert!(
        words.iter().any(|w| w.contains("Example Ave.")),
        "{words:?}"
    );
    let shown = crate::mail::quote::message_text(plain);
    for w in &words {
        assert!(shown.contains(w.as_str()), "{w:?} not in the plain view");
        assert!(!w.starts_with('📍'), "{w:?}");
    }

    // HTML: the words are those of a text node the card draws.
    let html = "<html><body><p>Your pickup is on <b>11/18/26</b> at 2pm.</p>\
                <p>Questions? Reply to this message.</p></body></html>";
    let (found, words) = scan(html, sent, now, true);
    assert!(found.is_some());
    assert_eq!(words, ["11/18/26", "2pm"]);
    for w in &words {
        assert!(html.contains(w.as_str()), "{w:?}");
    }

    // Spans straight: a span over two lines gives each line, trimmed, and
    // a span out of range gives nothing.
    let text = "on 11/18/26 by 7am\n📍 1 Example Rd\n  Springfield  IL\n";
    let addr = text.find('📍').unwrap()..text.len() - 1;
    assert_eq!(
        needles(text, &[3..11, 15..18, addr, 400..410]),
        ["11/18/26", "7am", "1 Example Rd", "Springfield IL"]
    );
}

#[test]
fn the_bar_waits_for_the_sender_check() {
    use crate::ui::message_view::CardAttachment;
    let file = |name: &str| CardAttachment {
        name: name.into(),
        size: 10,
    };
    // An invitation before its check is in: the body is there, the check
    // is not, the calendar part not listed yet. No bar.
    assert!(!not_an_invite(None, true, None));
    // Its check arrives and says invitation: still none.
    assert!(!not_an_invite(Some(true), true, None));
    // Its calendar part is listed: none, check or not.
    assert!(!not_an_invite(None, true, Some(&[file("invite.ics")])));
    assert!(!not_an_invite(
        None,
        true,
        Some(&[file("report.pdf"), file("Meeting.ICS")])
    ));
    // The check says it is no invitation: the bar.
    assert!(not_an_invite(Some(false), true, None));
    assert!(not_an_invite(Some(false), false, None));
    // No check ever (an old cache row): decided from the message itself.
    assert!(not_an_invite(None, false, None), "nothing attached");
    assert!(
        not_an_invite(None, true, Some(&[file("report.pdf")])),
        "no calendar file"
    );
    assert!(
        !not_an_invite(None, true, Some(&[])),
        "attachments not known"
    );

    // Through the card: found_view gets the verdict as `invite`.
    let m = message();
    let found = event(Some((7, 0)));
    let invite = !not_an_invite(None, true, None);
    assert_eq!(
        found_view(&on(), &m, Some(&found), &[], invite, false),
        (String::new(), Vec::new())
    );
}

/// The underlines are laid over the text in the page script, which has no
/// harness here: read it. A press that moves (a drag, a selection) opens
/// nothing, and no overlay grows past its text's line, however large the
/// message sets its type.
#[test]
fn underlines_open_on_a_plain_click_and_stay_line_sized() {
    let script = include_str!("../size_script.rs");
    let hl = &script[script.find("function hl(f)").unwrap()..];
    let hl = &hl[..hl.find("window.vfHl").unwrap()];
    assert!(
        hl.contains("b._at=[e.clientX,e.clientY]"),
        "the press is noted"
    );
    assert!(
        hl.contains("Math.min(q.height,HL_LINE)"),
        "no taller than a line"
    );
    assert!(
        hl.contains("Math.min(q.width,f.clientWidth)"),
        "no wider than the frame"
    );
    let click = &script[script.find(".hylki-fev-hl'):null").unwrap()..];
    let click = &click[..click.find("postMessage").unwrap()];
    assert!(click.contains("moved(b,e)"), "a moved press opens nothing");
    assert!(script.contains("function moved(b,e){"));
}
