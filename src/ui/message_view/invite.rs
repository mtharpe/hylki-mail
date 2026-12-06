//! A card's invitation banner (#223): the meeting, the answer given, and
//! the buttons to give one.

use std::collections::HashMap;

use adw::prelude::*;

use super::html::attr_escape;
use super::snippets::inline_icon_svg;
use super::MessageView;
use crate::encoding::escape_html;
use crate::i18n::{i18n, i18n_f, ni18n_f};
use crate::models::{Message, SenderCheck};
use webkit6::prelude::WebViewExt;

fn invite_focus_target(selected: &[(u32, u32)], opened: Option<(u32, u32)>) -> Option<(u32, u32)> {
    let opened = opened?;
    match selected {
        [] => Some(opened),
        [key] => Some(*key),
        _ => None,
    }
}

// Join comes first in the card's tab order. The shortcut skips it so
// opening an invitation starts at RSVP, or Add to Calendar when offered alone.
fn invite_focus_script(account_id: u32, id: u32) -> String {
    format!(
        r#"(() => {{
            const row = document.querySelector('.hylki-inv[data-key="{account_id}:{id}"]');
            if (!row || window.__hylkiMailMenu) return false;
            for (const button of row.querySelectorAll('button.hylki-inv-btn:not(.join):not(:disabled)')) {{
                if (!button.getClientRects().length) continue;
                button.focus();
                if (document.activeElement === button) return true;
            }}
            return false;
        }})()"#
    )
}

/// A card's invitation banner (#223): the container, always emitted so a
/// meeting read after the paint can be patched into it (empty, it is hidden
/// by the stylesheet). `inner` is what [`MessageView::invite_inner_html`]
/// rendered.
pub(super) fn invite_row_html(key: (u32, u32), inner: &str) -> String {
    format!(
        "<div class=\"hylki-inv\" data-key=\"{}:{}\">{inner}</div>",
        key.0, key.1
    )
}

/// "Repeats weekly", from the event's `RRULE`. Only the frequency and the
/// interval are said: a rule can describe "the last Thursday of every other
/// month until June", and a banner that tried to spell that out would be a
/// paragraph. Anyone who needs the detail has the event in their calendar.
pub(super) fn repeat_text(rrule: &str) -> Option<String> {
    if rrule.trim().is_empty() {
        return None;
    }
    let mut freq = "";
    let mut interval: u32 = 1;
    for part in rrule.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        match k.trim().to_ascii_uppercase().as_str() {
            "FREQ" => freq = v.trim(),
            "INTERVAL" => interval = v.trim().parse().unwrap_or(1),
            _ => {}
        }
    }
    let n = &interval.to_string();
    Some(match (freq.to_ascii_uppercase().as_str(), interval) {
        ("DAILY", 1) => i18n("Repeats daily"),
        ("DAILY", _) => ni18n_f("Repeats every {n} day", "Repeats every {n} days", interval, &[("n", n)]),
        ("WEEKLY", 1) => i18n("Repeats weekly"),
        ("WEEKLY", _) => ni18n_f("Repeats every {n} week", "Repeats every {n} weeks", interval, &[("n", n)]),
        ("MONTHLY", 1) => i18n("Repeats monthly"),
        ("MONTHLY", _) => ni18n_f("Repeats every {n} month", "Repeats every {n} months", interval, &[("n", n)]),
        ("YEARLY", 1) => i18n("Repeats yearly"),
        ("YEARLY", _) => ni18n_f("Repeats every {n} year", "Repeats every {n} years", interval, &[("n", n)]),
        _ => i18n("Repeats"),
    })
}

/// What a `METHOD:REPLY` message says: one attendee answering, so the line
/// names them and what they said.
pub(super) fn reply_note(inv: &crate::models::Invite) -> String {
    use crate::models::Rsvp;
    let Some(who) = inv
        .attendees
        .iter()
        .find(|a| Rsvp::from_partstat(&a.status).is_some())
    else {
        return i18n("Somebody answered this invitation.");
    };
    let name = who.label();
    match Rsvp::from_partstat(&who.status) {
        Some(Rsvp::Accepted) => i18n_f("{name} accepted this invitation.", &[("name", name)]),
        Some(Rsvp::Tentative) => i18n_f(
            "{name} answered maybe to this invitation.",
            &[("name", name)],
        ),
        Some(Rsvp::Declined) => i18n_f("{name} declined this invitation.", &[("name", name)]),
        None => i18n("Somebody answered this invitation."),
    }
}

/// An answer the reader has already given: with the date when this app is
/// the one that sent it, without when the answer was only read off the
/// invitation (which records the standing, not the day).
pub(super) fn answer_note(plain: String, dated: String, at: i64) -> String {
    if at > 0 {
        dated
    } else {
        plain
    }
}

impl MessageView {
    pub(super) fn focus_invite_actions(&self) {
        if self.loading || !self.webview_ready || !self.webview.is_mapped() {
            return;
        }
        let opened = self.current.as_ref().map(|m| (m.account_id, m.id));
        let Some((account_id, id)) = invite_focus_target(&self.selected_cards, opened) else {
            return;
        };
        let Some(root) = self.webview.root() else {
            return;
        };
        let previous_focus = root.focus();
        let view = self.webview.downgrade();
        let swap = self.swap.clone();
        let generation = swap.generation();
        let js = invite_focus_script(account_id, id);
        self.webview.evaluate_javascript(
            &js,
            None,
            None,
            None::<&gtk::gio::Cancellable>,
            move |result| {
                if let Some(view) = view.upgrade() {
                    if swap.generation() == generation
                        && view.is_mapped()
                        && view
                            .root()
                            .is_some_and(|root| root.focus() == previous_focus)
                        && result.is_ok_and(|focused| focused.to_boolean())
                    {
                        view.grab_focus();
                    }
                }
            },
        );
    }

    /// What a card's invitation banner holds right now (#223): nothing for
    /// an ordinary message; otherwise the meeting — what, when, where and
    /// who — with the answer buttons when the sender is asking for one, and
    /// a line saying where the answer stands.
    pub(super) fn invite_inner_html(&self, m: &Message) -> String {
        let key = (m.account_id, m.id);
        let Some(inv) = self
            .member_checks
            .get(&key)
            .and_then(|c| c.invite.as_deref())
        else {
            return String::new();
        };
        let row = |text: &str| {
            if text.trim().is_empty() {
                String::new()
            } else {
                format!("<div class=\"hylki-inv-row\">{}</div>", escape_html(text))
            }
        };
        // The heading: the meeting's name, and what this message does to it.
        let title = if inv.summary.trim().is_empty() {
            i18n("Meeting")
        } else {
            inv.summary.clone()
        };
        let kind = invite_kind(inv);
        let when = invite_when(inv);
        let who = invite_who(inv);

        let answered = self.invite_answer_of(inv, m.account_id);
        let note = invite_note(inv, answered);

        let buttons = invite_buttons(key, inv, answered);

        format!(
            "<div class=\"hylki-inv-icon\">{icon}</div>\
             <div class=\"hylki-inv-body\">\
               <div class=\"hylki-inv-head\">\
                 <span class=\"hylki-inv-title{struck}\">{title}</span>{kind}\
               </div>{when}{where_}{who}{note}{acts}\
             </div>",
            icon = inline_icon_svg("x-office-calendar-symbolic"),
            struck = if inv.cancelled || inv.method == "CANCEL" {
                " off"
            } else {
                ""
            },
            title = escape_html(&title),
            kind = if kind.is_empty() {
                String::new()
            } else {
                format!(
                    "<span class=\"hylki-inv-kind\">{}</span>",
                    escape_html(&kind)
                )
            },
            when = row(&when),
            where_ = row(&inv.location),
            who = row(&who),
            note = if note.is_empty() {
                String::new()
            } else {
                format!("<div class=\"hylki-inv-note\">{}</div>", escape_html(&note))
            },
            acts = if buttons.is_empty() {
                String::new()
            } else {
                format!("<div class=\"hylki-inv-acts\">{buttons}</div>")
            },
        )
    }

    /// The answer already given to an invitation: the one this app sent and
    /// remembered, else whatever the organizer's own copy says about the
    /// reader's attendee line (a meeting answered in another client, or
    /// re-sent after the answer).
    fn invite_answer_of(
        &self,
        inv: &crate::models::Invite,
        account_id: u32,
    ) -> Option<(crate::models::Rsvp, i64)> {
        if let Some((status, at)) = self.invite_answers.get(&inv.key()) {
            if let Some(rsvp) = crate::models::Rsvp::from_partstat(status) {
                return Some((rsvp, *at));
            }
        }
        let mine = self.identities.get(&account_id)?;
        let me = inv.me(mine)?;
        // No date: the invitation says where the answer stands, not when it
        // was given.
        crate::models::Rsvp::from_partstat(&me.status).map(|r| (r, 0))
    }

    pub(super) fn on_join_invite(&self, key: (u32, u32)) {
        join_invite(&self.thread, &self.member_checks, key, |url, account_id| {
            let parent = self.webview.root().and_downcast::<gtk::Window>();
            crate::ui::launch::open_link_for_account(url, parent.as_ref(), account_id);
        });
    }

    /// Redraw one card's invitation banner in the live document.
    pub(super) fn patch_invite(&self, account_id: u32, id: u32) {
        if !self.webview_ready || self.current.is_none() {
            return;
        }
        let Some(m) = self
            .thread
            .iter()
            .find(|m| m.account_id == account_id && m.id == id)
        else {
            return;
        };
        let html = self.invite_inner_html(m);
        let js = format!(
            "(function(){{var d=document.querySelector('.hylki-inv[data-key=\"{account_id}:{id}\"]');\
             if(!d)return;const focused=d.contains(document.activeElement)?document.activeElement.dataset.inv:null;\
             d.innerHTML={};if(focused){{for(const button of d.querySelectorAll('.hylki-inv-btn')){{\
             if(button.dataset.inv===focused){{button.focus({{preventScroll:true}});break;}}}}}}}})()",
            serde_json::to_string(&html).unwrap_or_else(|_| "''".into()),
        );
        self.run_js(&js);
    }
}

fn join_invite(
    thread: &[Message],
    checks: &HashMap<(u32, u32), SenderCheck>,
    key: (u32, u32),
    open: impl FnOnce(&str, u32),
) {
    if !thread.iter().any(|m| (m.account_id, m.id) == key) {
        return;
    }
    if let Some(url) = checks
        .get(&key)
        .and_then(|check| check.invite.as_deref())
        .and_then(crate::mail::invite::join_url)
    {
        open(url.as_str(), key.0);
    }
}

/// What this message does to the meeting, for the banner's heading.
fn invite_kind(inv: &crate::models::Invite) -> String {
    if inv.cancelled || inv.method == "CANCEL" {
        i18n("Canceled")
    } else if inv.method == "REPLY" {
        i18n("Reply")
    } else if inv.sequence > 0 {
        i18n("Updated invitation")
    } else if inv.method == "REQUEST" || inv.method == "COUNTER" {
        i18n("Invitation")
    } else {
        String::new()
    }
}

/// When the meeting is, and how it repeats.
fn invite_when(inv: &crate::models::Invite) -> String {
    if inv.start == 0 {
        String::new()
    } else {
        let span = crate::mail::invite::display_span(inv);
        match repeat_text(&inv.repeats) {
            Some(repeat) => format!("{span} · {repeat}"),
            None => span,
        }
    }
}

/// Who is behind the meeting, and how many are invited.
fn invite_who(inv: &crate::models::Invite) -> String {
    // Who is behind it, and how many are invited. The rooms on the
    // attendee list are not people and are not counted.
    let guests = inv.guests().count() as u32;
    match (&inv.organizer, guests) {
        (Some(o), 0) => i18n_f("Organized by {name}", &[("name", o.label())]),
        (Some(o), n) => format!(
            "{} · {}",
            i18n_f("Organized by {name}", &[("name", o.label())]),
            ni18n_f("{n} guest", "{n} guests", n, &[("n", &n.to_string())]),
        ),
        (None, 0) => String::new(),
        (None, n) => ni18n_f("{n} guest", "{n} guests", n, &[("n", &n.to_string())]),
    }
}

/// Where the answer stands: called off, someone else's reply, or the
/// reader's own answer.
fn invite_note(
    inv: &crate::models::Invite,
    answered: Option<(crate::models::Rsvp, i64)>,
) -> String {
    if inv.cancelled || inv.method == "CANCEL" {
        i18n("This meeting has been called off.")
    } else if inv.method == "REPLY" {
        // A reply from someone else: say who answered and how.
        reply_note(inv)
    } else {
        match answered {
            Some((crate::models::Rsvp::Accepted, at)) => answer_note(
                i18n("You accepted this invitation."),
                i18n_f(
                    "You accepted this invitation on {date}.",
                    &[("date", &crate::datefmt::day_month_year(at))],
                ),
                at,
            ),
            Some((crate::models::Rsvp::Tentative, at)) => answer_note(
                i18n("You answered maybe to this invitation."),
                i18n_f(
                    "You answered maybe to this invitation on {date}.",
                    &[("date", &crate::datefmt::day_month_year(at))],
                ),
                at,
            ),
            Some((crate::models::Rsvp::Declined, at)) => answer_note(
                i18n("You declined this invitation."),
                i18n_f(
                    "You declined this invitation on {date}.",
                    &[("date", &crate::datefmt::day_month_year(at))],
                ),
                at,
            ),
            None => String::new(),
        }
    }
}

/// The answer buttons, when the sender asks for one, and Add to
/// Calendar for anything that is still an event.
fn invite_buttons(
    key: (u32, u32),
    inv: &crate::models::Invite,
    answered: Option<(crate::models::Rsvp, i64)>,
) -> String {
    // The buttons. An invitation that has been called off, and an
    // answer from someone else, are not things to answer.
    let mut buttons = String::new();
    if let Some(url) = crate::mail::invite::join_url(inv) {
        let host = url.host_str().unwrap_or_default();
        let template = i18n("Join · {host}");
        let label = template.replace("{host}", host);
        // Prefer breaks between labels and keep the trailing pair together
        // when it fits. CSS can still wrap an unusually long individual label.
        let wrap_at = if host.split('.').count() > 3 {
            host.rmatch_indices('.').nth(1).map_or(0, |(i, _)| i + 1)
        } else {
            0
        };
        let (prefix, suffix) = host.split_at(wrap_at);
        let prefix = escape_html(prefix).replace('.', ".<wbr>");
        let visible_host = format!("<bdi dir=\"ltr\">{prefix}{}</bdi>", escape_html(suffix));
        let visible_label = escape_html(&template).replace("{host}", &visible_host);
        buttons.push_str(&format!(
            "<button type=\"button\" class=\"hylki-inv-btn join\" data-key=\"{}:{}\" \
             data-inv=\"join\" title=\"{}\" aria-label=\"{}\">{}</button>",
            key.0,
            key.1,
            attr_escape(host),
            attr_escape(&label),
            visible_label,
        ));
    }
    if inv.asks_for_an_answer() {
        use crate::models::Rsvp;
        let answer = |rsvp: Rsvp, verb: &str, label: String, title: String| {
            let pressed = answered.is_some_and(|(value, _)| value == rsvp);
            let title = if pressed {
                i18n("This answer is selected. If the invitation remains in Inbox, click again to retry archiving.")
            } else {
                title
            };
            format!(
                "<button type=\"button\" class=\"hylki-inv-btn {verb}{on}\" \
                 data-key=\"{}:{}\" data-inv=\"{verb}\" aria-pressed=\"{pressed}\" title=\"{}\">{}</button>",
                key.0,
                key.1,
                attr_escape(&title),
                escape_html(&label),
                on = if pressed { " on" } else { "" },
            )
        };
        buttons.push_str(&answer(
            Rsvp::Accepted,
            "yes",
            i18n("Accept"),
            i18n("Tells the organizer you will be there"),
        ));
        buttons.push_str(&answer(
            Rsvp::Tentative,
            "maybe",
            i18n("Maybe"),
            i18n("Tells the organizer you might be there"),
        ));
        buttons.push_str(&answer(
            Rsvp::Declined,
            "no",
            i18n("Decline"),
            i18n("Tells the organizer you will not be there"),
        ));
    }
    // Handing the event to a calendar is worth offering for anything
    // that is still an event — including a published one nobody is
    // asking about.
    if !inv.cancelled && inv.method != "CANCEL" && inv.method != "REPLY" && !inv.ics.is_empty() {
        buttons.push_str(&format!(
            "<button type=\"button\" class=\"hylki-inv-btn cal\" data-key=\"{}:{}\" \
             data-inv=\"cal\" title=\"{}\">{}</button>",
            key.0,
            key.1,
            attr_escape(&i18n("Opens the meeting in your calendar application")),
            escape_html(&i18n("Add to Calendar")),
        ));
    }
    buttons
}

#[cfg(test)]
mod join_tests {
    use super::*;

    #[test]
    fn selected_answer_remains_a_recoverable_archive_retry() {
        let invite = crate::models::Invite {
            method: "REQUEST".into(),
            uid: "synthetic-38".into(),
            organizer: Some(crate::models::InvitePerson {
                email: "organizer@example.invalid".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let html = invite_buttons((2, 7), &invite, Some((crate::models::Rsvp::Declined, 0)));
        assert!(html.contains("data-inv=\"no\" aria-pressed=\"true\""));
        assert!(html.contains("retry archiving"), "{html}");
        assert!(!html.contains("data-inv=\"no\" disabled"));
    }
    use crate::models::Invite;

    #[test]
    fn invitation_join_click_uses_the_clicked_card_and_its_account() {
        let first = super::super::tests::msg_for_print();
        let mut second = first.clone();
        second.account_id += 1;
        let first_key = (first.account_id, first.id);
        let second_key = (second.account_id, second.id);
        let check = |room: &str| {
            SenderCheck {
            invite: Some(Box::new(Invite {
                method: "REQUEST".into(),
                ics: format!("BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:u\nCONFERENCE:https://video.example/{room}\nEND:VEVENT\nEND:VCALENDAR\n"),
                ..Default::default()
            })),
            ..Default::default()
        }
        };
        let checks = HashMap::from([(first_key, check("first")), (second_key, check("second"))]);
        let inv = checks[&second_key].invite.as_deref().unwrap();
        let html = invite_buttons(second_key, inv, None);
        assert!(html.contains(r#"data-key="2:1" data-inv="join""#));
        assert!(html.contains(r#"class="hylki-inv-btn join""#));
        assert!(html.contains(r#"title="video.example" aria-label="Join · video.example">Join · <bdi dir="ltr">video.example</bdi></button>"#));
        assert!(!html.contains(r#"data-inv="yes""#));
        assert!(!html.contains("video.example/second"));

        use super::super::{bridge, MessageViewInput};
        let Some(bridge::Bridge::Input(MessageViewInput::JoinInvite { account_id, id })) =
            bridge::parse_bridge("invite:2:1:join")
        else {
            panic!("Join should route through the invitation bridge");
        };
        let mut opened = Vec::new();
        let mut open = |uri: &str, account| opened.push((uri.to_owned(), account));
        join_invite(
            &[first.clone(), second],
            &checks,
            (account_id, id),
            &mut open,
        );
        // A stale click from a card that has left the reader is ignored even
        // if its status remains in the map.
        join_invite(&[first], &checks, (account_id, id), &mut open);
        assert_eq!(opened, [("https://video.example/second".into(), 2)]);
    }

    #[test]
    #[ignore = "requires a display for WebKit rendering"]
    fn narrow_join_buttons_show_the_complete_destination() {
        use gtk::glib;
        use webkit6::prelude::*;

        gtk::init().expect("GTK display for reader layout test");
        let css = super::super::wrapper_css::wrapper_css(
            "light",
            "#fff",
            "#fff",
            "#fafafa",
            "#3584e4",
            &super::super::frame::ThemeColors::stock(false),
            "",
            "",
        );
        let buttons = [
            "meet.google.com.secure-join.verify-session.attacker.example",
            "meet.google.com",
        ]
        .map(|host| {
            let invite = Invite {
                method: "REQUEST".into(),
                ics: format!(
                    "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:u\nCONFERENCE:https://{host}/room\nEND:VEVENT\nEND:VCALENDAR\n"
                ),
                ..Default::default()
            };
            invite_buttons((1, 2), &invite, None)
        });
        let html = format!(
            "<!doctype html><meta charset=\"utf-8\">             <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'\">             <style>{css}</style><div style=\"width:172px;padding:8px\">             <div class=\"hylki-inv-acts\">{}</div><div class=\"hylki-inv-acts\">{}</div></div>",
            buttons[0], buttons[1],
        );
        let webview = webkit6::WebView::builder()
            .network_session(&webkit6::NetworkSession::new_ephemeral())
            .build();
        let window = gtk::Window::builder()
            .default_width(188)
            .default_height(300)
            .child(&webview)
            .build();
        let (loaded, ready) = futures::channel::oneshot::channel();
        let loaded = std::cell::RefCell::new(Some(loaded));
        webview.connect_load_changed(move |_, event| {
            if event == webkit6::LoadEvent::Finished {
                if let Some(loaded) = loaded.borrow_mut().take() {
                    let _ = loaded.send(());
                }
            }
        });
        window.present();
        webview.load_html(&html, None);
        glib::MainContext::default().block_on(async {
            ready.await.expect("synthetic reader loaded");
            let result = webview
                .evaluate_javascript_future(
                    r#"(() => {
                        const buttons = [...document.querySelectorAll('button.join')];
                        return JSON.stringify(buttons.map((button, index) => {
                            const host = button.querySelector('bdi');
                            const suffix = index === 0 ? 'attacker.example' : 'meet.google.com';
                            const labelMatches = host.textContent.endsWith(suffix)
                                && button.title === host.textContent
                                && button.getAttribute('aria-label').includes(host.textContent);
                            const range = document.createRange();
                            const rects = [...host.childNodes].filter(node => node.nodeType === 3)
                                .flatMap(node => {
                                    range.selectNodeContents(node);
                                    return [...range.getClientRects()];
                                });
                            const box = button.getBoundingClientRect();
                            const lines = new Set(rects.map(rect => rect.top));
                            range.selectNodeContents(host.lastChild);
                            const suffixLines = range.getClientRects().length;
                            const fits = rects.filter(rect => rect.width > 0).every(rect =>
                                rect.left >= box.left && rect.right <= box.right &&
                                rect.top >= box.top && rect.bottom <= box.bottom);
                            return { host: host.textContent, labelMatches, width: box.width,
                                lines: lines.size, suffixLines, fits };
                        }));
                    })()"#,
                    None,
                    None,
                )
                .await
                .expect("measure rendered destination");
            if let Some(path) = std::env::var_os("HYLKI_TEST_JOIN_SCREENSHOT") {
                webview
                    .snapshot_future(
                        webkit6::SnapshotRegion::Visible,
                        webkit6::SnapshotOptions::NONE,
                    )
                    .await
                    .expect("snapshot the narrow reader")
                    .save_to_png(path)
                    .expect("save reader snapshot");
            }
            let layout: Vec<serde_json::Value> =
                serde_json::from_str(&result.to_string()).expect("reader geometry");
            assert_eq!(layout.len(), 2, "{layout:?}");
            for (index, button) in layout.iter().enumerate() {
                assert!(
                    button["labelMatches"] == true
                        && button["width"].as_f64().is_some_and(|width| width <= 172.0)
                        && button["fits"] == true
                        && button["suffixLines"] == 1
                        && if index == 0 {
                            button["lines"].as_u64().unwrap_or_default() > 1
                        } else {
                            button["lines"] == 1
                        },
                    "{layout:?}"
                );
            }
        });
        window.close();
    }

    #[test]
    fn invitation_without_a_trusted_link_has_no_join_button() {
        let invite = Invite {
            method: "REQUEST".into(),
            ics: "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:u\nCONFERENCE:file:///tmp/event\nEND:VEVENT\nEND:VCALENDAR\n".into(),
            ..Default::default()
        };
        let html = invite_buttons((1, 2), &invite, None);
        assert!(!html.contains(r#"data-inv="join""#));
        assert!(html.contains(r#"data-inv="cal""#));
    }
}

#[cfg(test)]
mod keyboard_tests {
    use super::*;

    #[test]
    fn invitation_focus_uses_the_selected_account_and_message() {
        let opened = (1, 42);
        let selected = (2, 42);
        assert_eq!(invite_focus_target(&[], Some(opened)), Some(opened));
        assert_eq!(
            invite_focus_target(&[selected], Some(opened)),
            Some(selected),
        );
        assert_eq!(invite_focus_target(&[opened, selected], Some(opened)), None);
        assert_eq!(invite_focus_target(&[], None), None);
        assert_eq!(invite_focus_target(&[selected], None), None);
    }

    #[test]
    fn invitation_buttons_keep_join_before_the_rsvp_and_calendar_tab_stops() {
        let invite = crate::models::Invite {
            method: "REQUEST".into(),
            uid: "keyboard-check".into(),
            organizer: Some(crate::models::InvitePerson {
                email: "organizer@example.com".into(),
                ..Default::default()
            }),
            ics: "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:keyboard-check\nCONFERENCE:https://meeting.example/room\nEND:VEVENT\nEND:VCALENDAR\n".into(),
            ..Default::default()
        };
        let html = invite_buttons((2, 42), &invite, None);
        let actions: Vec<_> = html
            .split("data-inv=\"")
            .skip(1)
            .filter_map(|button| button.split('\"').next())
            .collect();
        assert_eq!(actions, ["join", "yes", "maybe", "no", "cal"]);
    }
}
