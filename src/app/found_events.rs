//! What the reader's found-event bar asks for (see
//! `crate::ui::message_view::found_bar`): Add to Calendar opens the event
//! dialog filled in, ✕ puts the suggestion away for good, and what became
//! of each event (put away, added, opened in the calendar application) is
//! remembered by Message-ID and handed back to every reader.

use std::collections::HashSet;

use gtk::prelude::*;
use relm4::prelude::*;

use crate::calendar::ItemKind;
use crate::config::{self, FoundEventMark, FoundMark};
use crate::i18n::i18n_f;
use crate::mail::found_event::FoundEvent;
use crate::models::{FolderKind, Message};
use crate::ui::message_view::{
    found_key, found_title, FoundAction, FoundContext, MessageViewInput,
};
use crate::ui::message_window::MessageWindowInput;

use super::model::AppModel;
use super::to_calendar::ToCalendar;

/// The folders whose mail never gets a suggestion.
const QUIET: [FolderKind; 4] = [
    FolderKind::Junk,
    FolderKind::Trash,
    FolderKind::Sent,
    FolderKind::Drafts,
];

impl AppModel {
    /// What the readers are told about found events.
    pub(super) fn found_context(&self) -> FoundContext {
        let quiet = self
            .folders
            .iter()
            .flat_map(|(account_id, fs)| {
                fs.iter()
                    .filter(|f| QUIET.contains(&f.kind))
                    .map(move |f| (*account_id, f.id))
            })
            .collect();
        found_context(self.suggest_events, &self.found_marks, quiet)
    }

    /// Tell the reader and every pop-out what they need about found
    /// events: after the switch moves, a choice is made, or the folders
    /// are listed.
    pub(super) fn push_found_events(&self) {
        let ctx = self.found_context();
        self.message_view
            .emit(MessageViewInput::SetFoundEvents(Box::new(ctx.clone())));
        self.popouts_emit(|| MessageWindowInput::SetFoundEvents(Box::new(ctx.clone())));
    }

    /// A found-event bar was answered.
    pub(super) fn on_found_event(&mut self, action: FoundAction, sender: ComponentSender<Self>) {
        match action {
            FoundAction::Add { message, found } => {
                let key = found_key(&message);
                match self
                    .found_dialogs
                    .begin(&key, |w| w.upgrade().is_some_and(|d| d.is_visible()))
                {
                    Begin::Open => {}
                    Begin::Wait => return,
                    Begin::Focus(w) => {
                        if let Some(dialog) = w.upgrade() {
                            dialog.present();
                        }
                        return;
                    }
                }
                let mut prefill = found_prefill(&message, &found);
                prefill.account = self
                    .account_config(message.account_id)
                    .map(|cfg| cfg.email.trim().to_lowercase())
                    .filter(|e| !e.is_empty());
                self.on_to_calendar(ToCalendar::Prefilled(Box::new(prefill)), sender);
            }
            FoundAction::Dismiss { message } => {
                self.mark_found(found_key(&message), FoundMark::Dismissed)
            }
        }
    }

    /// Remember what became of a message's event, and show it.
    pub(super) fn mark_found(&mut self, key: String, mark: FoundMark) {
        record_mark(&mut self.found_marks, key, mark, crate::datefmt::now());
        config::save_found_marks(&self.found_marks);
        self.push_found_events();
    }

    /// The event dialog has reported back: a found event's save or hand-off
    /// is marked on its message's bar. Cancel and failure leave the bar
    /// as it was.
    pub(super) fn found_saved(&mut self, msg: &ToCalendar) {
        if let Some((key, mark)) = mark_for(msg) {
            if mark == FoundMark::Added {
                self.notice(crate::i18n::i18n("Added to Calendar"));
            }
            self.mark_found(key, mark);
        }
    }
}

/// The event dialogs open (or about to open) for found events, by
/// [`found_key`], so a second Add or underline click brings the open one
/// forward instead of opening another, which could add the event twice.
#[derive(Debug)]
pub(crate) struct FoundDialogs<W> {
    open: std::collections::HashMap<String, Option<W>>,
}

impl<W> Default for FoundDialogs<W> {
    fn default() -> Self {
        FoundDialogs {
            open: Default::default(),
        }
    }
}

/// What a found event's Add should do.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Begin<W> {
    /// No dialog for it: open one (it is now on its way).
    Open,
    /// Its dialog is on its way already: nothing.
    Wait,
    /// Its dialog is open: bring it forward.
    Focus(W),
}

impl<W: Clone> FoundDialogs<W> {
    /// A found event's Add was pressed. `alive` says whether a dialog is
    /// still open.
    pub(crate) fn begin(&mut self, key: &str, alive: impl Fn(&W) -> bool) -> Begin<W> {
        match self.open.get(key) {
            Some(None) => Begin::Wait,
            Some(Some(w)) if alive(w) => Begin::Focus(w.clone()),
            _ => {
                self.open.insert(key.to_string(), None);
                Begin::Open
            }
        }
    }

    /// The dialog for `key` is open.
    pub(crate) fn opened(&mut self, key: &str, dialog: W) {
        self.open.insert(key.to_string(), Some(dialog));
    }
}

/// `marks` with `key`'s choice set to `mark`, as the newest.
pub(super) fn record_mark(marks: &mut Vec<FoundEventMark>, key: String, mark: FoundMark, at: i64) {
    marks.retain(|m| m.key != key);
    marks.push(FoundEventMark { key, mark, at });
}

/// The readers' context from the switch, the remembered choices and the
/// quiet folders.
pub(super) fn found_context(
    on: bool,
    marks: &[FoundEventMark],
    quiet_folders: HashSet<(u32, u32)>,
) -> FoundContext {
    FoundContext {
        on,
        marks: marks.iter().map(|m| (m.key.clone(), m.mark)).collect(),
        quiet_folders,
    }
}

/// What a calendar result means for a found event's bar: added on a save
/// that worked, opened on the `.ics` hand-off, nothing otherwise (and
/// nothing for an event that was not found in a message).
pub(super) fn mark_for(msg: &ToCalendar) -> Option<(String, FoundMark)> {
    match msg {
        ToCalendar::Saved {
            kind: ItemKind::Event,
            message_id: Some(key),
            result: Ok(()),
        } => Some((key.clone(), FoundMark::Added)),
        ToCalendar::Opened {
            kind: ItemKind::Event,
            message_id: Some(key),
        } => Some((key.clone(), FoundMark::Opened)),
        _ => None,
    }
}

/// The event dialog's start for an event found in `m`: called after the
/// sender, with the subject and a link back to the message in its notes.
fn found_prefill(m: &Message, found: &FoundEvent) -> crate::calendar::Prefill {
    let found = crate::calendar::PrefillFound {
        date: found.date,
        start: found.start,
        end: found.end,
        location: found.location.clone(),
    };
    crate::calendar::prefill_for(
        &found,
        &found_title(m),
        &found_notes(m),
        Some(&found_key(m)),
    )
}

/// The subject, and the `mid:` link (RFC 2392) that opens the message in
/// Hylki again.
fn found_notes(m: &Message) -> String {
    let mut notes = Vec::new();
    if !m.subject.trim().is_empty() {
        notes.push(i18n_f(
            "Subject: {subject}",
            &[("subject", m.subject.trim())],
        ));
    }
    let id = m
        .message_id
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>');
    if !id.is_empty() {
        notes.push(mid_link(id));
    }
    notes.join("\n")
}

/// A `mid:` URI for a bare Message-ID, with anything that would end or
/// break the URI percent-encoded.
fn mid_link(id: &str) -> String {
    let mut out = String::from("mid:");
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~!$&'*+=@^`{|}".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::message_view::{found_view, offered};
    use chrono::{NaiveDate, NaiveTime};

    fn message() -> Message {
        Message {
            id: 7,
            account_id: 1,
            folder_id: 2,
            uid: 70,
            from_name: "Bin Scrub".into(),
            from_addr: "notices@binscrub.example".into(),
            reply_to: String::new(),
            reply_to_name: String::new(),
            to: "pat@example.org".into(),
            cc: String::new(),
            bcc: String::new(),
            subject: "Your service visit".into(),
            preview: String::new(),
            body: String::new(),
            date: String::new(),
            timestamp: 0,
            unread: false,
            starred: false,
            answered: false,
            forwarded: false,
            keywords: Vec::new(),
            has_attachment: false,
            message_id: "visit/1@binscrub.example".into(),
            references: String::new(),
            importance: Default::default(),
            due: 0,
            labels: Vec::new(),
        }
    }

    fn event() -> FoundEvent {
        FoundEvent {
            date: NaiveDate::from_ymd_opt(2026, 11, 18).unwrap(),
            start: Some(NaiveTime::from_hms_opt(7, 0, 0).unwrap()),
            end: None,
            location: Some("4821 Example Ave., Springfield, IL 62704".into()),
            spans: Vec::new(),
        }
    }

    #[test]
    fn dismissed_bar_stays_hidden_after_reload() {
        let dir = std::env::temp_dir().join(format!("hylki-found-dismiss-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = Some(dir.join("found_events.toml"));
        let m = message();

        // ✕ on the bar.
        let mut marks = Vec::new();
        record_mark(&mut marks, found_key(&m), FoundMark::Dismissed, 100);
        config::save_found_marks_at(path.clone(), &marks);

        // A restart: the file is all there is.
        let back = config::load_found_marks_at(path);
        assert_eq!(back, marks);
        let ctx = found_context(true, &back, HashSet::new());
        assert!(!offered(&ctx, &m, false, false));
        assert_eq!(
            found_view(&ctx, &m, Some(&event()), &["7am".into()], false, false),
            (String::new(), Vec::new())
        );
        // Another message from the same sender still gets its bar.
        let mut other = message();
        other.message_id = "visit-2@binscrub.example".into();
        assert!(offered(&ctx, &other, false, false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn added_state_after_save() {
        let m = message();
        let key = found_key(&m);
        let saved = |result: Result<(), String>| ToCalendar::Saved {
            kind: ItemKind::Event,
            message_id: Some(key.clone()),
            result,
        };
        assert_eq!(
            mark_for(&saved(Ok(()))),
            Some((key.clone(), FoundMark::Added))
        );
        // A failure, an event not found in a message: the bar stays.
        assert_eq!(mark_for(&saved(Err("offline".into()))), None);
        assert_eq!(
            mark_for(&ToCalendar::Saved {
                kind: ItemKind::Event,
                message_id: None,
                result: Ok(()),
            }),
            None
        );
        // No EDS: handed to the calendar application.
        assert_eq!(
            mark_for(&ToCalendar::Opened {
                kind: ItemKind::Event,
                message_id: Some(key.clone()),
            }),
            Some((key.clone(), FoundMark::Opened))
        );

        let mut marks = Vec::new();
        record_mark(&mut marks, key.clone(), FoundMark::Added, 5);
        let ctx = found_context(true, &marks, HashSet::new());
        let (html, under) = found_view(&ctx, &m, Some(&event()), &["7am".into()], false, false);
        assert!(html.contains("Added to Calendar"), "{html}");
        assert!(
            !html.contains("data-fev=\"add\""),
            "the button goes: {html}"
        );
        assert!(under.is_empty(), "no underline to add it twice");

        record_mark(&mut marks, key, FoundMark::Opened, 6);
        assert_eq!(marks.len(), 1, "one choice per message");
        let ctx = found_context(true, &marks, HashSet::new());
        let (html, _) = found_view(&ctx, &m, Some(&event()), &[], false, false);
        assert!(html.contains("Opened in Calendar"), "{html}");
    }

    #[test]
    fn found_prefill_names_the_sender_and_links_back() {
        let p = found_prefill(&message(), &event());
        assert_eq!(p.summary, "Bin Scrub");
        assert_eq!(p.message_id.as_deref(), Some("visit/1@binscrub.example"));
        assert_eq!(
            p.location.as_deref(),
            Some("4821 Example Ave., Springfield, IL 62704")
        );
        assert!(p.notes.contains("Your service visit"), "{}", p.notes);
        assert!(
            p.notes.contains("mid:visit%2F1@binscrub.example"),
            "{}",
            p.notes
        );
    }

    #[test]
    fn a_second_add_brings_the_open_dialog_forward() {
        use std::cell::Cell;
        use std::rc::Rc;
        let alive = |w: &Rc<Cell<bool>>| w.get();
        let mut dialogs: FoundDialogs<Rc<Cell<bool>>> = FoundDialogs::default();
        assert_eq!(dialogs.begin("a@x", alive), Begin::Open);
        // Clicked again while the calendars are being looked up.
        assert_eq!(dialogs.begin("a@x", alive), Begin::Wait);
        // Another message is its own.
        assert_eq!(dialogs.begin("b@x", alive), Begin::Open);
        let shown = Rc::new(Cell::new(true));
        dialogs.opened("a@x", shown.clone());
        assert!(matches!(dialogs.begin("a@x", alive), Begin::Focus(w) if Rc::ptr_eq(&w, &shown)));
        // Closed: the next Add opens a new one.
        shown.set(false);
        assert_eq!(dialogs.begin("a@x", alive), Begin::Open);
    }

    /// The glue that has no harness, read from the source: every reader is
    /// told about found events when it can need them, calendar results
    /// reach the bar, detection runs off the UI thread, and the page routes
    /// the bar's buttons and the underlines.
    #[test]
    fn the_readers_are_wired_to_the_bar() {
        let store = include_str!("settings_store.rs");
        assert!(store.contains("self.push_found_events();"), "at start");
        let folders = include_str!("events_folders.rs");
        assert!(
            folders.contains("self.push_found_events();"),
            "on folder lists"
        );
        let prefs = include_str!("prefs_reader.rs");
        let switch = &prefs[prefs.find("PrefOutput::SetSuggestEvents").unwrap()..];
        assert!(
            switch[..200].contains("self.push_found_events()"),
            "on the switch"
        );
        let popout = include_str!("popout.rs");
        assert!(
            popout.contains("MessageWindowInput::SetFoundEvents("),
            "pop-outs"
        );
        assert!(popout
            .contains("MessageWindowOutput::FoundEvent(action) => AppMsg::FoundEvent(action)"));
        let children = include_str!("children.rs");
        assert!(children
            .contains("MessageViewOutput::FoundEvent(action) => AppMsg::FoundEvent(action)"));
        let calendar = include_str!("to_calendar.rs");
        assert!(calendar.contains("self.found_saved(&msg)"));

        let reader = include_str!("../ui/message_view/found_bar.rs");
        let scan = &reader[reader.find("fn look_for_events").unwrap()..];
        assert!(scan[..scan.find("fn on_found_scanned").unwrap()].contains("std::thread::spawn"));
        let render = include_str!("../ui/message_view/render.rs");
        assert!(render.contains("self.look_for_events();"));
        let shown = include_str!("../ui/message_view/on_show.rs");
        assert!(
            shown.contains("self.patch_all_found();"),
            "after each document"
        );
        let script = include_str!("../ui/message_view/size_script.rs");
        assert!(script.contains("postMessage('fev:'+b.dataset.key+':'+b.dataset.fev)"));
        assert!(
            script.contains("b.dataset.key=fk(f);"),
            "underlines carry their card's account:folder:uid key"
        );
        assert!(
            script.contains("quote(f);s(f);hl(f);"),
            "underlines as a frame opens"
        );
        assert!(
            script.contains("if(f._hp)f._hp();"),
            "and follow its reflow"
        );
    }
}
