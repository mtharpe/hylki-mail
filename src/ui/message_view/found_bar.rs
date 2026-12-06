//! The bar a card wears when its message mentions an event, the way Mac
//! Mail's "Found an event" does: the day, what and when, where, and
//! **Add to Calendar** with a ✕. The date, time and address in the text get
//! a dotted underline that does the same as the button (best effort: the
//! text has to be found in the message as it is drawn).
//!
//! The detection itself is `crate::mail::found_event`, run off the UI
//! thread once a body is in. The bar is drawn here; what the buttons do is
//! the app's (`crate::app::found_events`).

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use super::html::attr_escape;
use super::snippets::inline_icon_svg;
use super::types::MessageViewInput;
use super::MessageView;
use crate::config::FoundMark;
use crate::encoding::escape_html;
use crate::i18n::{i18n, i18n_f};
use crate::mail::found_event::FoundEvent;
use crate::models::Message;

/// What the app tells every reader about found events: the Settings
/// switch, the choices made so far (by [`found_key`]), and the folders whose
/// mail never gets a suggestion (Spam, Trash, Sent and Drafts).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FoundContext {
    pub(crate) on: bool,
    pub(crate) marks: HashMap<String, FoundMark>,
    pub(crate) quiet_folders: HashSet<(u32, u32)>,
}

/// A found-event bar's button, or one of its underlines, was pressed.
#[derive(Debug)]
pub(crate) enum FoundAction {
    /// Open the event dialog filled in with `found`.
    Add {
        message: Box<Message>,
        found: Box<FoundEvent>,
    },
    /// ✕: no suggestion for this message again.
    Dismiss { message: Box<Message> },
}

/// The key a message's found-event choice is remembered under: its
/// Message-ID, or where it is kept when it has none.
pub(crate) fn found_key(m: &Message) -> String {
    let id = m.message_id.trim();
    if id.is_empty() {
        format!("uid:{}:{}:{}", m.account_id, m.folder_id, m.uid)
    } else {
        id.trim_start_matches('<').trim_end_matches('>').to_string()
    }
}

/// Which card a found-event bar belongs to: account, folder and the
/// message's number (its IMAP UID). A UID is only unique inside its
/// folder, and a conversation can be expanded across folders, so the
/// folder is part of the key: two cards with the same UID in different
/// folders keep their own bar, scan and click.
pub(crate) type FoundId = (u32, u32, u32);

/// The [`FoundId`] of a message's card.
pub(crate) fn found_id(m: &Message) -> FoundId {
    (m.account_id, m.folder_id, m.id)
}

/// A [`FoundId`] as the page carries it: `account:folder:uid`, in the
/// bar's `data-key` and in the `fev` message a click posts.
pub(super) fn found_attr(key: FoundId) -> String {
    format!("{}:{}:{}", key.0, key.1, key.2)
}

/// Which card a found-event click names. The page posts
/// `account:folder:uid`; a page drawn by an older build posted
/// `account:uid` alone (`folder: None`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FoundClick {
    pub(crate) account_id: u32,
    pub(crate) folder_id: Option<u32>,
    pub(crate) id: u32,
}

/// What a found-event click resolves to among the cards on screen.
#[derive(Debug, PartialEq)]
pub(super) enum Resolved<'a> {
    /// The one card it names.
    One(&'a Message),
    /// An old-format click (no folder) that more than one card answers to:
    /// acting on either could open or dismiss the other's event, so it is
    /// not acted on and the bars are drawn again with their full keys.
    Ambiguous,
    /// No card on screen.
    Missing,
}

/// The card a found-event click is for. A full key names one card; an
/// old-format key is taken when only one card on screen has that UID.
pub(super) fn resolve_click(thread: &[Message], click: FoundClick) -> Resolved<'_> {
    let mut hits = thread.iter().filter(|m| {
        m.account_id == click.account_id
            && m.id == click.id
            && click.folder_id.is_none_or(|f| m.folder_id == f)
    });
    match (hits.next(), hits.next()) {
        (Some(m), None) => Resolved::One(m),
        (Some(_), Some(_)) => Resolved::Ambiguous,
        (None, _) => Resolved::Missing,
    }
}

/// What a found event is called: the sender's display name ("Bin Scrub"),
/// else the subject.
pub(crate) fn found_title(m: &Message) -> String {
    let name = m.from_name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    let subject = m.subject.trim();
    if !subject.is_empty() {
        return subject.to_string();
    }
    i18n("Event")
}

/// Whether the message is worth scanning at all: the switch is on, it is
/// not in a folder that never gets suggestions, and its event was not put
/// away. An invitation is only known later, so it is not asked here.
pub(super) fn wants_scan(ctx: &FoundContext, m: &Message, sent: bool) -> bool {
    ctx.on
        && !sent
        && !ctx.quiet_folders.contains(&(m.account_id, m.folder_id))
        && ctx.marks.get(&found_key(m)) != Some(&FoundMark::Dismissed)
}

/// Whether a card's message is known not to be an invitation, so its
/// found-event bar may show. The sender check says so once it arrives (it
/// reads the message's `text/calendar` part). Without one, the message
/// itself has to rule an invitation out: it has no attachments at all, or
/// its attachments are known and none is a calendar file (a calendar part
/// always arrives as one, named `.ics` when it has no name).
pub(super) fn not_an_invite(
    check: Option<bool>,
    has_attachment: bool,
    atts: Option<&[super::types::CardAttachment]>,
) -> bool {
    if let Some(invite) = check {
        return !invite;
    }
    let calendar = |a: &super::types::CardAttachment| {
        let name = a.name.to_ascii_lowercase();
        name.ends_with(".ics") || name.ends_with(".vcs")
    };
    !has_attachment || atts.is_some_and(|a| !a.is_empty() && !a.iter().any(calendar))
}

/// Whether the card offers its found event: as [`wants_scan`], and not
/// for an invitation, which has its own card.
pub(crate) fn offered(ctx: &FoundContext, m: &Message, invite: bool, sent: bool) -> bool {
    !invite && wants_scan(ctx, m, sent)
}

/// The text to underline in the message as drawn, from the spans the
/// detection found in its scanned text: each span's lines, trimmed, with a
/// 📍 marker left off. The scanned text is the plain view of the message,
/// so these are the words to look for in what the card shows.
pub(crate) fn needles(text: &str, spans: &[Range<usize>]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for span in spans {
        let Some(found) = text.get(span.clone()) else {
            continue;
        };
        for line in found.lines() {
            let line = line.trim().trim_start_matches('📍').trim();
            let words = line.split_whitespace().collect::<Vec<_>>().join(" ");
            if words.chars().count() >= 2 && !out.contains(&words) {
                out.push(words);
            }
        }
    }
    out
}

/// The bar's first line: "Bin Scrub · Wed, Nov 18, 7:00 AM".
pub(crate) fn bar_line(title: &str, found: &FoundEvent) -> String {
    let when = crate::datefmt::weekday_day_month(found.date, found.start);
    i18n_f("{title} · {when}", &[("title", title), ("when", &when)])
}

/// A card's found-event bar: the container, always emitted so an event
/// found after the paint can be patched into it (empty, it is hidden by the
/// stylesheet).
pub(super) fn found_row_html(key: FoundId, inner: &str) -> String {
    format!(
        "<div class=\"hylki-fev\" data-key=\"{}\">{inner}</div>",
        found_attr(key)
    )
}

/// The bar itself: the day, the line, the place, and either the button or
/// what became of the event.
fn bar_html(key: FoundId, m: &Message, found: &FoundEvent, mark: Option<FoundMark>) -> String {
    use chrono::Datelike;
    let line = bar_line(&found_title(m), found);
    let place = found
        .location
        .as_deref()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| format!("<div class=\"hylki-fev-where\">{}</div>", escape_html(l)))
        .unwrap_or_default();
    let action =
        match mark {
            Some(FoundMark::Added) => format!(
                "<span class=\"hylki-fev-note\">{}</span>",
                escape_html(&i18n("Added to Calendar"))
            ),
            Some(FoundMark::Opened) => format!(
                "<span class=\"hylki-fev-note\">{}</span>",
                escape_html(&i18n("Opened in Calendar"))
            ),
            _ => format!(
            "<button type=\"button\" class=\"hylki-fev-btn\" data-key=\"{}\" data-fev=\"add\" \
             title=\"{}\">{}</button>",
            found_attr(key),
            attr_escape(&i18n("Opens the event, filled in, to check before it is saved")),
            escape_html(&i18n("Add to Calendar")),
        ),
        };
    format!(
        "<div class=\"hylki-fev-day\">{day}</div>\
         <div class=\"hylki-fev-body\"><div class=\"hylki-fev-title\">{line}</div>{place}</div>\
         {action}\
         <button type=\"button\" class=\"hylki-fev-x\" data-key=\"{key}\" data-fev=\"x\" \
         title=\"{x_title}\" aria-label=\"{x_title}\">{x}</button>",
        day = found.date.day(),
        line = escape_html(&line),
        key = found_attr(key),
        x_title = attr_escape(&i18n("Don't suggest this event again")),
        x = inline_icon_svg("window-close-symbolic"),
    )
}

/// What a card shows for its found event: the bar's inner HTML (empty for
/// none) and the text to underline in the message (none once the event
/// was added, so a click can't add it twice).
pub(crate) fn found_view(
    ctx: &FoundContext,
    m: &Message,
    found: Option<&FoundEvent>,
    needles: &[String],
    invite: bool,
    sent: bool,
) -> (String, Vec<String>) {
    let Some(found) = found.filter(|_| offered(ctx, m, invite, sent)) else {
        return (String::new(), Vec::new());
    };
    let mark = ctx.marks.get(&found_key(m)).copied();
    let html = bar_html(found_id(m), m, found, mark);
    let underline = if mark.is_none() {
        needles.to_vec()
    } else {
        Vec::new()
    };
    (html, underline)
}

/// Scan one body: the event found in its own text, and the words to
/// underline for it. Blocking; run off the UI thread.
pub(super) fn scan(
    body: &str,
    sent: chrono::DateTime<chrono::FixedOffset>,
    now: chrono::DateTime<chrono::Local>,
    month_first: bool,
) -> (Option<Box<FoundEvent>>, Vec<String>) {
    let text = crate::mail::found_event::scan_text(body);
    match crate::mail::found_event::find_event(&text, sent, now, month_first) {
        Some(found) => {
            let words = needles(&text, &found.spans);
            (Some(Box::new(found)), words)
        }
        None => (None, Vec::new()),
    }
}

/// The message's Date header as the detection wants it; now for a message
/// with none.
fn sent_at(timestamp: i64) -> chrono::DateTime<chrono::FixedOffset> {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(timestamp, 0)
        .single()
        .filter(|_| timestamp > 0)
        .unwrap_or_else(chrono::Local::now)
        .fixed_offset()
}

fn body_hash(body: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    body.hash(&mut h);
    h.finish()
}

/// One card's scan: which body it was for, and what it found.
#[derive(Debug, Default)]
pub(super) struct Scan {
    hash: u64,
    event: Option<Box<FoundEvent>>,
    needles: Vec<String>,
}

/// The reader's found events: what the app said, what was scanned, and
/// where scans report back.
#[derive(Debug, Default)]
pub(super) struct Found {
    pub(super) ctx: FoundContext,
    scans: HashMap<FoundId, Scan>,
    pub(super) input: Option<relm4::Sender<MessageViewInput>>,
}

/// One body to scan: which card, and which body (by hash).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Job {
    pub(super) key: FoundId,
    pub(super) hash: u64,
}

impl Found {
    /// Which of `thread`'s bodies want a scan now, noted as on their way;
    /// scans of cards no longer shown are let go. `sent` says whether a
    /// card's message was filed in Sent.
    pub(super) fn plan(
        &mut self,
        thread: &[Message],
        sent: impl Fn(&Message) -> bool,
    ) -> Vec<Job> {
        // Only what is on screen is kept: a message opened again is scanned
        // again, which costs less than keeping every scan of the session.
        let shown: HashSet<FoundId> = thread.iter().map(found_id).collect();
        self.scans.retain(|key, _| shown.contains(key));
        let mut jobs = Vec::new();
        for m in thread {
            let key = found_id(m);
            if m.body.trim().is_empty() || !wants_scan(&self.ctx, m, sent(m)) {
                continue;
            }
            let hash = body_hash(&m.body);
            if self.scans.get(&key).is_some_and(|s| s.hash == hash) {
                continue;
            }
            self.scans.insert(
                key,
                Scan {
                    hash,
                    ..Default::default()
                },
            );
            jobs.push(Job { key, hash });
        }
        jobs
    }

    /// A scan came back: kept when it is still for the body `key`'s card
    /// shows. Whether it was.
    pub(super) fn land(
        &mut self,
        key: FoundId,
        hash: u64,
        event: Option<Box<FoundEvent>>,
        needles: Vec<String>,
    ) -> bool {
        let Some(scan) = self.scans.get_mut(&key).filter(|s| s.hash == hash) else {
            return false;
        };
        scan.event = event;
        scan.needles = needles;
        true
    }

    /// The event found for `key`'s card, and its underlines.
    pub(super) fn scanned(&self, key: FoundId) -> (Option<&FoundEvent>, &[String]) {
        let scan = self.scans.get(&key);
        (
            scan.and_then(|s| s.event.as_deref()),
            scan.map_or(&[][..], |s| s.needles.as_slice()),
        )
    }
}

impl MessageView {
    /// Scan each message on screen whose body is in and has not been
    /// scanned yet, off the UI thread. Each answer is patched in as it
    /// comes (`FoundScanned`).
    pub(super) fn look_for_events(&mut self) {
        let Some(input) = self.found.input.clone() else {
            return;
        };
        let sent = &self.sent;
        let jobs = self.found.plan(&self.thread, |m| sent.contains(&(m.account_id, m.id)));
        for Job { key, hash } in jobs {
            let Some(m) = self.thread.iter().find(|m| found_id(m) == key) else {
                continue;
            };
            let body = m.body.clone();
            let sent = sent_at(m.timestamp);
            let month_first = crate::datefmt::numeric_month_first();
            let input = input.clone();
            std::thread::spawn(move || {
                let (event, needles) = scan(&body, sent, chrono::Local::now(), month_first);
                let _ = input.send(MessageViewInput::FoundScanned {
                    account_id: key.0,
                    folder_id: key.1,
                    id: key.2,
                    hash,
                    event,
                    needles,
                });
            });
        }
    }

    /// A scan came back: keep it if it is still for the body on screen,
    /// and patch the card.
    pub(super) fn on_found_scanned(
        &mut self,
        key: FoundId,
        hash: u64,
        event: Option<Box<FoundEvent>>,
        needles: Vec<String>,
    ) {
        if self.found.land(key, hash, event, needles) && self.webview_ready {
            self.patch_found(key);
        }
    }

    /// What a card shows for its found event (see [`found_view`]).
    pub(super) fn found_parts(&self, m: &Message) -> (String, Vec<String>) {
        // The checks, attachments and Sent filing are still the card's by
        // account and UID; the scan is the card's own.
        let card = (m.account_id, m.id);
        let (event, needles) = self.found.scanned(found_id(m));
        let invite = !not_an_invite(
            self.member_checks.get(&card).map(|c| c.invite.is_some()),
            m.has_attachment,
            self.card_atts.get(&card).map(Vec::as_slice),
        );
        found_view(
            &self.found.ctx,
            m,
            event,
            needles,
            invite,
            self.sent.contains(&card),
        )
    }

    /// Redraw one card's found-event bar, and its underlines, in the live
    /// document.
    pub(super) fn patch_found(&self, key: FoundId) {
        if !self.webview_ready || self.current.is_none() {
            return;
        }
        let Some(m) = self.thread.iter().find(|m| found_id(m) == key) else {
            return;
        };
        let (html, words) = self.found_parts(m);
        let words = serde_json::to_string(&words).unwrap_or_else(|_| "[]".into());
        // The card's frame is found from its own bar (the frame's key has no
        // folder), so the underlines land on this card's text alone.
        let js = format!(
            "(function(){{var d=document.querySelector('.hylki-fev[data-key=\"{}\"]');\
             if(!d)return;d.innerHTML={};\
             var s=d.closest('.hylki-msg');var f=s&&s.querySelector('iframe.hylki-frame');\
             if(f){{f.setAttribute('data-hylki-hl',{});if(window.vfHl)window.vfHl(f);}}}})()",
            found_attr(key),
            serde_json::to_string(&html).unwrap_or_else(|_| "''".into()),
            serde_json::to_string(&words).unwrap_or_else(|_| "'[]'".into()),
        );
        self.run_js(&js);
    }

    /// Redraw the found-event bar of every card with this account and UID,
    /// in whichever folder: what changed (a sender check) is known by
    /// account and UID alone.
    pub(super) fn patch_found_uid(&self, account_id: u32, id: u32) {
        for key in self
            .thread
            .iter()
            .filter(|m| (m.account_id, m.id) == (account_id, id))
            .map(found_id)
            .collect::<Vec<_>>()
        {
            self.patch_found(key);
        }
    }

    /// Every card's found-event bar again: the app's context changed, or
    /// the document is new.
    pub(super) fn patch_all_found(&self) {
        for key in self.thread.iter().map(found_id).collect::<Vec<_>>() {
            self.patch_found(key);
        }
    }

    /// The app's found-event context changed: draw the bars again, and
    /// scan what is now wanted.
    pub(super) fn on_set_found_events(&mut self, ctx: FoundContext) {
        if self.found.ctx == ctx {
            return;
        }
        self.found.ctx = ctx;
        self.look_for_events();
        self.patch_all_found();
    }

    /// The bar's button or an underline (`add`), or its ✕.
    pub(super) fn found_action(&mut self, click: FoundClick, add: bool) -> Option<FoundAction> {
        let m = match resolve_click(&self.thread, click) {
            Resolved::One(m) => m.clone(),
            Resolved::Ambiguous => {
                tracing::warn!(
                    "found-event click without a folder matches more than one card; \
                     redrawing the bars"
                );
                self.patch_all_found();
                return None;
            }
            Resolved::Missing => return None,
        };
        let key = found_id(&m);
        if add {
            let found = self.found.scans.get(&key)?.event.clone()?;
            Some(FoundAction::Add {
                message: Box::new(m),
                found,
            })
        } else {
            // Gone at once; the app makes it stick.
            self.found
                .ctx
                .marks
                .insert(found_key(&m), FoundMark::Dismissed);
            self.patch_found(key);
            Some(FoundAction::Dismiss {
                message: Box::new(m),
            })
        }
    }
}

#[cfg(test)]
mod tests;
