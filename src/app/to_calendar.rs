//! Create Event and Create Task (#564): a message made into an event or a
//! task, written to a calendar in Evolution Data Server, or handed to the
//! calendar application as an `.ics` file where EDS has none. Made from
//! text selected in the reader (#637), the item starts from the date and
//! the times written in it.

use adw::prelude::*;
use relm4::prelude::*;

use crate::calendar::{Found, Item, ItemKind, Prefill, Source, Words};
use crate::i18n::i18n_f;
use crate::models::Message;
use crate::worker::MailRequest;

use super::demo::demo_mode;
use super::model::AppModel;
use super::msg::AppMsg;
use super::prefill::sender_lines;

/// The steps of Create Event and Create Task, each back on the UI thread.
#[derive(Debug)]
pub(crate) enum ToCalendar {
    /// The calendars or task lists EDS offers, asked for off the UI thread;
    /// `None` with no EDS to ask.
    Sources {
        message: Box<Message>,
        kind: ItemKind,
        selection: Option<String>,
        sources: Option<Vec<Source>>,
    },
    /// Open the event dialog filled in with an event found in a message.
    /// Nothing is saved until the dialog is confirmed.
    Prefilled(Box<Prefill>),
    /// The calendars EDS offers for a pre-filled event.
    PrefilledSources {
        prefill: Box<Prefill>,
        sources: Option<Vec<Source>>,
    },
    /// Create Event or Create Task from text selected in a message (#637).
    FromSelection {
        message: Box<Message>,
        kind: ItemKind,
        text: String,
    },
    /// Writing the item to EDS finished. `message_id` is the found event's
    /// message, if it came from one.
    Saved {
        kind: ItemKind,
        message_id: Option<String>,
        result: Result<(), String>,
    },
    /// With no EDS, the item was handed to the calendar application as an
    /// `.ics` file: opened there, not saved yet.
    Opened {
        kind: ItemKind,
        message_id: Option<String>,
    },
}

impl AppModel {
    /// Start making `m` into an event or a task: its body first, if it is
    /// still on the server and no `selection` stands in for it, then where
    /// the item can go.
    pub(super) fn make_calendar_item(
        &mut self,
        m: Message,
        kind: ItemKind,
        selection: Option<String>,
        sender: &ComponentSender<Self>,
    ) {
        let mut m = self.with_cached_body(m);
        if let Some(subject) = self.decrypted_subject(&m) {
            m.subject = subject;
        }
        if m.body.is_empty() && selection.is_none() {
            if let Some(path) = self.resolve_folder_path(&m) {
                self.send_to(
                    m.account_id,
                    MailRequest::LoadBody {
                        message_id: m.id,
                        path,
                        uid: m.uid,
                    },
                );
                self.pending_to_calendar = Some((m, kind));
                return;
            }
        }
        let names = self.calendar_account_names();
        let input = sender.input_sender().clone();
        std::thread::spawn(move || {
            // The demo's mail is made up: nothing of it goes to a real
            // calendar.
            let sources = if demo_mode() {
                None
            } else {
                crate::calendar::sources(kind, names)
            };
            let _ = input.send(AppMsg::ToCalendar(ToCalendar::Sources {
                message: Box::new(m),
                kind,
                selection,
                sources,
            }));
        });
    }

    /// The mail accounts' nicknames by address, for the calendars of the
    /// same accounts in EDS. An address two mail accounts share names
    /// neither.
    fn calendar_account_names(&self) -> crate::calendar::AccountNames {
        let mut names = crate::calendar::AccountNames::default();
        let mut shared = Vec::new();
        for cfg in self.effective_config() {
            let email = cfg.email.trim().to_lowercase();
            if names
                .nicknames
                .insert(email.clone(), cfg.display_label())
                .is_some()
            {
                shared.push(email);
            }
        }
        for email in shared {
            names.nicknames.remove(&email);
        }
        names
    }

    /// A body fetched for Create Event or Create Task has arrived.
    pub(super) fn resume_to_calendar(
        &mut self,
        account_id: u32,
        message_id: u32,
        body: &str,
        sender: &ComponentSender<Self>,
    ) {
        match self.pending_to_calendar.take() {
            Some((mut m, kind)) if m.account_id == account_id && m.id == message_id => {
                m.body = body.to_string();
                self.make_calendar_item(m, kind, None, sender);
            }
            other => self.pending_to_calendar = other,
        }
    }

    /// Open the event dialog with `prefill`, once EDS has said where the
    /// event can go.
    fn make_prefilled_event(&mut self, prefill: Box<Prefill>, sender: &ComponentSender<Self>) {
        let names = self.calendar_account_names();
        let input = sender.input_sender().clone();
        std::thread::spawn(move || {
            let sources = if demo_mode() {
                None
            } else {
                crate::calendar::sources(ItemKind::Event, names)
            };
            let _ = input.send(AppMsg::ToCalendar(ToCalendar::PrefilledSources {
                prefill,
                sources,
            }));
        });
    }

    /// The messages the router sends here (see `AppModel::route`).
    pub(super) fn on_to_calendar(&mut self, msg: ToCalendar, sender: ComponentSender<Self>) {
        match msg {
            ToCalendar::Sources {
                message,
                kind,
                selection,
                sources,
            } => {
                let start = match selection {
                    Some(text) => selection_start(&message, kind, &text),
                    None => message_start(&message, kind),
                };
                self.calendar_dialog(start, None, sources.unwrap_or_default(), &sender)
            }
            ToCalendar::Prefilled(prefill) => self.make_prefilled_event(prefill, &sender),
            ToCalendar::PrefilledSources { prefill, sources } => {
                let message_id = prefill.message_id.clone();
                let sources = sources.unwrap_or_default();
                let start = prefill_start(*prefill, &sources);
                self.calendar_dialog(start, message_id, sources, &sender)
            }
            ToCalendar::FromSelection {
                message,
                kind,
                text,
            } => self.make_calendar_item(*message, kind, Some(text), &sender),
            msg @ (ToCalendar::Saved { result: Ok(()), .. } | ToCalendar::Opened { .. }) => {
                self.found_saved(&msg)
            }
            ToCalendar::Saved {
                kind,
                result: Err(e),
                ..
            } => self.notice_error(match kind {
                ItemKind::Event => i18n_f("Could not add the event: {e}", &[("e", &e)]),
                ItemKind::Task => i18n_f("Could not add the task: {e}", &[("e", &e)]),
            }),
        }
    }

    /// Show the dialog. `message_id` is the message a found event came
    /// from; such an event leaves the remembered alarms alone, as it never
    /// used them.
    fn calendar_dialog(
        &mut self,
        start: crate::ui::calendar_item::Start,
        message_id: Option<String>,
        sources: Vec<Source>,
        sender: &ComponentSender<Self>,
    ) {
        let kind = start.kind;
        let found = start.when.is_some();
        // A pop-out's menu opens the dialog over the pop-out.
        let parent = relm4::main_application()
            .active_window()
            .unwrap_or_else(|| self.window.clone().upcast());
        let input = sender.input_sender().clone();
        let owner = parent.clone();
        let key = message_id.clone().filter(|_| found);
        let dialog = crate::ui::calendar_item::show(&owner, start, sources, move |item, source| {
            if kind == ItemKind::Event && !found {
                crate::config::save_event_alarms(&item.alarms);
            }
            let message_id = message_id.clone();
            match source {
                Some(uid) => {
                    // A found event's calendar is its message's account's,
                    // not a choice for the next Create Event.
                    if !found {
                        crate::config::save_calendar_choice(kind == ItemKind::Task, &uid);
                    }
                    let input = input.clone();
                    std::thread::spawn(move || {
                        let saved = save_to(&uid, &item, message_id, crate::calendar::create);
                        let _ = input.send(AppMsg::ToCalendar(saved));
                    });
                }
                None => {
                    // Opened only once the calendar application has the
                    // file: a failed hand-off leaves the bar as it was.
                    let input = input.clone();
                    open_in_calendar(&item, &parent, move |result| {
                        if let Some(msg) = handed_off(kind, message_id, result) {
                            let _ = input.send(AppMsg::ToCalendar(msg));
                        }
                    });
                }
            }
        });
        if let Some(key) = key {
            self.found_dialogs.opened(&key, dialog.downgrade());
        }
    }
}

/// The dialog's start for Create Event or Create Task on `m`.
fn message_start(m: &Message, kind: ItemKind) -> crate::ui::calendar_item::Start {
    let body = crate::mail::quote::message_text(&m.body);
    crate::ui::calendar_item::Start {
        kind,
        summary: m.subject.clone(),
        notes: format!("{}\n\n{}", sender_lines(m), body.trim()),
        found: Found::default(),
        last_source: crate::config::load_calendar_choice(kind == ItemKind::Task),
        last_alarms: crate::config::load_event_alarms(),
        when: None,
        location: None,
    }
}

/// The dialog's start for Create Event or Create Task made from `text`
/// selected in `m` (#637): the date and the times written in it.
fn selection_start(m: &Message, kind: ItemKind, text: &str) -> crate::ui::calendar_item::Start {
    let found = crate::calendar::find(text, &Words::system(), sent_on(m));
    let summary = crate::calendar::title(text, &found.spans).unwrap_or_else(|| m.subject.clone());
    crate::ui::calendar_item::Start {
        kind,
        summary,
        notes: format!("{}\n\n{}", sender_lines(m), text.trim()),
        found,
        last_source: crate::config::load_calendar_choice(kind == ItemKind::Task),
        last_alarms: crate::config::load_event_alarms(),
        when: None,
        location: None,
    }
}

/// The dialog's start for a found event: its own alarms, not the last
/// event's, and its message's own account's calendar.
fn prefill_start(prefill: Prefill, sources: &[Source]) -> crate::ui::calendar_item::Start {
    let last = crate::config::load_calendar_choice(false);
    crate::ui::calendar_item::Start {
        kind: ItemKind::Event,
        last_source: pick_source(sources, prefill.account.as_deref(), &last),
        summary: prefill.summary,
        notes: prefill.notes,
        found: Found::default(),
        last_alarms: prefill.alarms,
        when: Some(prefill.start),
        location: prefill.location,
    }
}

/// The calendar a found event is offered in: the one last used when it
/// belongs to the account the message came to, else that account's first
/// writable calendar, else the one last used (the dialog's own choice).
fn pick_source(sources: &[Source], account: Option<&str>, last: &str) -> String {
    let own: Vec<&Source> = match account {
        Some(a) => sources
            .iter()
            .filter(|s| s.account.as_deref() == Some(a))
            .collect(),
        None => Vec::new(),
    };
    if own.is_empty() || own.iter().any(|s| s.uid == last) {
        return last.to_string();
    }
    own[0].uid.clone()
}

/// Write `item` to the calendar `uid` with `create`, and say how it went,
/// with the Message-ID it was found under.
fn save_to(
    uid: &str,
    item: &Item,
    message_id: Option<String>,
    create: impl FnOnce(&str, &Item) -> Result<(), String>,
) -> ToCalendar {
    let result = create(uid, item);
    if let Err(e) = &result {
        tracing::warn!("calendar: adding to {uid} failed: {e}");
    }
    ToCalendar::Saved {
        kind: item.kind,
        message_id,
        result,
    }
}
/// What the `.ics` hand-off came to, as the bar and the notices take it:
/// opened when the calendar application got the file; the error notice
/// when it failed and nobody was told (`Err(Some)`); nothing when the
/// user cancelled the chooser or was already shown why (`Err(None)`).
fn handed_off(
    kind: ItemKind,
    message_id: Option<String>,
    result: Result<(), Option<String>>,
) -> Option<ToCalendar> {
    match result {
        Ok(()) => Some(ToCalendar::Opened { kind, message_id }),
        Err(Some(e)) => Some(ToCalendar::Saved {
            kind,
            message_id,
            result: Err(e),
        }),
        Err(None) => None,
    }
}

/// The day `m` was sent, which its "tomorrow" and "Friday" count from.
fn sent_on(m: &Message) -> chrono::NaiveDate {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(m.timestamp, 0)
        .single()
        .filter(|_| m.timestamp > 0)
        .unwrap_or_else(chrono::Local::now)
        .date_naive()
}

/// No EDS: the item goes to whatever opens calendar files, as an
/// invitation's Add to Calendar does.
fn open_in_calendar(
    item: &Item,
    parent: &gtk::Window,
    done: impl FnOnce(Result<(), Option<String>>) + 'static,
) {
    let ics =
        crate::calendar::calendar_file(item, &crate::calendar::new_uid(), crate::datefmt::now());
    let stem: String = item
        .summary
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .take(60)
        .collect();
    let name = match (stem.trim(), item.kind) {
        ("", ItemKind::Event) => "event.ics".to_string(),
        ("", ItemKind::Task) => "task.ics".to_string(),
        (s, _) => format!("{s}.ics"),
    };
    crate::ui::attachment_io::open_bytes_then(&name, ics.as_bytes(), Some(parent), done);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::When;

    fn item() -> Item {
        Item {
            kind: ItemKind::Event,
            summary: "Open house".into(),
            notes: String::new(),
            when: When::Timed {
                start: 1_793_606_400,
                end: 1_793_608_200,
            },
            alarms: vec![15],
            location: Some("123 Example Ave., Springfield, IL 62701".into()),
        }
    }

    #[test]
    fn a_found_event_goes_to_its_own_accounts_calendar() {
        let source = |uid: &str, account: Option<&str>| Source {
            uid: uid.into(),
            name: uid.into(),
            account: account.map(str::to_string),
        };
        let sources = [
            source("local", None),
            source("work-1", Some("pat@work.example")),
            source("home-1", Some("pat@home.example")),
            source("home-2", Some("pat@home.example")),
        ];
        let home = Some("pat@home.example");
        // The account's first calendar, over the last one used elsewhere.
        assert_eq!(pick_source(&sources, home, "work-1"), "home-1");
        // The last one used, when it is the account's own.
        assert_eq!(pick_source(&sources, home, "home-2"), "home-2");
        // An account with no calendar here, or none known: the last one.
        assert_eq!(
            pick_source(&sources, Some("pat@other.example"), "work-1"),
            "work-1"
        );
        assert_eq!(pick_source(&sources, None, "local"), "local");
    }

    #[test]
    fn a_failed_hand_off_leaves_the_bar() {
        let id = || Some("visit-1@example.org".to_string());
        assert!(matches!(
            handed_off(ItemKind::Event, id(), Ok(())),
            Some(ToCalendar::Opened { kind: ItemKind::Event, message_id: Some(m) })
                if m == "visit-1@example.org"
        ));
        // Failed quietly: the existing error notice, and no mark.
        let failed = handed_off(ItemKind::Event, id(), Err(Some("no file".into())));
        assert!(
            matches!(&failed, Some(ToCalendar::Saved { result: Err(e), .. }) if e == "no file"),
            "{failed:?}"
        );
        assert_eq!(
            failed
                .as_ref()
                .and_then(super::super::found_events::mark_for),
            None
        );
        // Cancelled, or the failure was already shown: nothing.
        assert!(handed_off(ItemKind::Event, id(), Err(None)).is_none());
    }

    #[test]
    fn saved_carries_message_id() {
        let mut asked = None;
        let saved = save_to(
            "cal-1",
            &item(),
            Some("abc@example.com".into()),
            |uid, it| {
                asked = Some((uid.to_string(), it.location.clone()));
                Ok(())
            },
        );
        assert!(
            matches!(
                &saved,
                ToCalendar::Saved { kind: ItemKind::Event, message_id: Some(id), result: Ok(()) }
                    if id == "abc@example.com"
            ),
            "{saved:?}"
        );
        assert_eq!(
            asked,
            Some((
                "cal-1".to_string(),
                Some("123 Example Ave., Springfield, IL 62701".to_string())
            ))
        );
        let failed = save_to("cal-1", &item(), Some("abc@example.com".into()), |_, _| {
            Err("offline".into())
        });
        assert!(
            matches!(
                &failed,
                ToCalendar::Saved { message_id: Some(id), result: Err(e), .. }
                    if id == "abc@example.com" && e == "offline"
            ),
            "{failed:?}"
        );
        let plain = save_to("cal-1", &item(), None, |_, _| Ok(()));
        assert!(matches!(
            plain,
            ToCalendar::Saved {
                message_id: None,
                ..
            }
        ));
    }
}
