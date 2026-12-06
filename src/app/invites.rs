//! Meeting invitations (#223): answering them and adding them to a calendar.

use std::collections::HashMap;

use adw::prelude::*;
use relm4::prelude::*;

use crate::config;
use crate::i18n::{i18n, i18n_f};
use crate::models::{FolderKind, Invite, Message, Rsvp};
use crate::ui::message_view::MessageViewInput;
use crate::ui::message_window::MessageWindowInput;
use crate::worker::MailRequest;

use super::demo::demo_mode;
use super::invite_sync::auto_archive_dest;
use super::model::AppModel;
use super::msg::AppMsg;
use super::prefill::first_recipient;
use super::send::machine_message;

pub(super) mod through_calendar;

pub(super) use through_calendar::InFlight;
use through_calendar::{Click, Outcome, Request, Waits};

/// Back on the UI thread once the calendar has had its say about an answer
/// already emailed.
#[derive(Debug)]
pub(crate) enum InviteStep {
    Done {
        /// The account the invitation's message is in.
        account_id: u32,
        invite: Box<Invite>,
        outcome: Outcome,
    },
}

/// The RSVP and the Archive move are separate operations: a retry of the
/// latter must never email the former again. Keys include the account and
/// mailbox path because folder IDs can change when the folder list reloads.
#[derive(Default)]
pub(super) struct ArchiveTracker(HashMap<ArchiveKey, ArchiveState>);

type ArchiveKey = (u32, String, u32);

fn archive_key(account: u32, path: &str, uid: u32) -> ArchiveKey {
    (account, path.to_string(), uid)
}

fn remembered_rsvp_for_message(
    answers: &[config::InviteAnswer],
    account: u32,
    key: &str,
    sequence: i64,
    message_id: &str,
    path: &str,
    uid: u32,
) -> Option<Rsvp> {
    answers
        .iter()
        .rev()
        .find(|answer| answer.account == account && answer.key == key)
        .filter(|answer| {
            if answer.sequence != Some(sequence) {
                return false;
            }
            if !answer.source_message_id.is_empty() && !message_id.is_empty() {
                return answer.source_message_id == message_id;
            }
            answer.source_uid != 0 && answer.source_uid == uid && answer.source_path == path
        })
        .and_then(|answer| Rsvp::from_partstat(&answer.status))
}

#[derive(Default)]
struct ArchiveState {
    sent: Option<Rsvp>,
    sent_sequence: Option<i64>,
    sent_message_id: String,
    move_state: ArchiveMove,
}

#[derive(Default)]
enum ArchiveMove {
    #[default]
    Untried,
    Pending {
        source: String,
        dest: String,
        moved: Box<Message>,
    },
    Done,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClickPlan {
    send_rsvp: bool,
    try_archive: bool,
}

#[cfg(test)]
impl ClickPlan {
    const NONE: Self = Self {
        send_rsvp: false,
        try_archive: false,
    };
    const SEND_ONLY: Self = Self {
        send_rsvp: true,
        try_archive: false,
    };
    const ARCHIVE_ONLY: Self = Self {
        send_rsvp: false,
        try_archive: true,
    };
    const SEND_AND_ARCHIVE: Self = Self {
        send_rsvp: true,
        try_archive: true,
    };
}

impl ArchiveTracker {
    #[cfg(test)]
    fn click(&mut self, key: &ArchiveKey, rsvp: Rsvp, remembered: Option<Rsvp>) -> ClickPlan {
        self.click_version(key, rsvp, remembered, 0, "")
    }

    fn click_version(
        &mut self,
        key: &ArchiveKey,
        rsvp: Rsvp,
        remembered: Option<Rsvp>,
        sequence: i64,
        message_id: &str,
    ) -> ClickPlan {
        let state = self.0.entry(key.clone()).or_default();
        if state.sent.is_none() {
            state.sent = remembered;
            if remembered.is_some() {
                state.sent_sequence = Some(sequence);
                state.sent_message_id = message_id.to_string();
            }
        }
        let send_rsvp = state.sent != Some(rsvp)
            || state.sent_sequence != Some(sequence)
            || state.sent_message_id != message_id;
        state.sent = Some(rsvp);
        state.sent_sequence = Some(sequence);
        state.sent_message_id = message_id.to_string();
        ClickPlan {
            send_rsvp,
            try_archive: matches!(state.move_state, ArchiveMove::Untried | ArchiveMove::Failed),
        }
    }

    fn start(&mut self, key: &ArchiveKey, source: String, dest: String, moved: Message) -> bool {
        let state = self.0.entry(key.clone()).or_default();
        if !matches!(state.move_state, ArchiveMove::Untried | ArchiveMove::Failed) {
            return false;
        }
        state.move_state = ArchiveMove::Pending {
            source,
            dest,
            moved: Box::new(moved),
        };
        true
    }

    fn unavailable(&mut self, key: &ArchiveKey) {
        let state = self.0.entry(key.clone()).or_default();
        if matches!(state.move_state, ArchiveMove::Untried | ArchiveMove::Failed) {
            state.move_state = ArchiveMove::Failed;
        }
    }

    fn failed(&mut self, key: &ArchiveKey) {
        self.0.entry(key.clone()).or_default().move_state = ArchiveMove::Failed;
    }

    pub(super) fn contains(&self, account: u32, path: &str, uid: u32) -> bool {
        self.0.contains_key(&archive_key(account, path, uid))
    }

    fn already_archived(&mut self, key: &ArchiveKey) {
        let state = self.0.entry(key.clone()).or_default();
        if matches!(state.move_state, ArchiveMove::Untried | ArchiveMove::Failed) {
            state.move_state = ArchiveMove::Done;
        }
    }

    fn finish(
        &mut self,
        account_id: u32,
        source: &str,
        uid: u32,
        dest: &str,
        ok: bool,
    ) -> Option<(Message, bool)> {
        let (_, state) = self.0.iter_mut().find(|(key, state)| {
            key.0 == account_id
                && matches!(&state.move_state, ArchiveMove::Pending { source: path, dest: to, moved }
                    if path == source && to == dest && moved.uid == uid)
        })?;
        let old = std::mem::replace(
            &mut state.move_state,
            if ok {
                ArchiveMove::Done
            } else {
                ArchiveMove::Failed
            },
        );
        match old {
            ArchiveMove::Pending { moved, .. } => Some((*moved, ok)),
            _ => None,
        }
    }

    pub(super) fn worker_stopped(&mut self, account_id: u32) -> Vec<(String, u32)> {
        let mut failed = Vec::new();
        for (key, state) in &mut self.0 {
            if key.0 != account_id {
                continue;
            }
            if let ArchiveMove::Pending { source, moved, .. } = &state.move_state {
                failed.push((source.clone(), moved.uid));
                state.move_state = ArchiveMove::Failed;
            }
        }
        failed
    }
}

#[derive(Debug, PartialEq)]
enum ArchiveSource {
    Move(Box<Message>),
    AlreadyOutsideInbox,
    UnknownFolder,
}

/// Answering a Gmail copy under a label leaves that label in place and
/// archives only its Inbox copy. Other mail already outside Inbox stays put.
fn archive_source(
    message: &Message,
    kind: Option<FolderKind>,
    gmail: bool,
    inbox_copy: Option<Message>,
) -> ArchiveSource {
    match kind {
        Some(FolderKind::Inbox) => ArchiveSource::Move(Box::new(message.clone())),
        Some(_) if gmail => inbox_copy.map_or(ArchiveSource::AlreadyOutsideInbox, |m| {
            ArchiveSource::Move(Box::new(m))
        }),
        Some(_) => ArchiveSource::AlreadyOutsideInbox,
        None => ArchiveSource::UnknownFolder,
    }
}

impl AppModel {
    fn invite_archive_key(&self, message: &Message) -> ArchiveKey {
        let path = self
            .resolve_folder_path(message)
            .unwrap_or_else(|| format!("#folder-{}", message.folder_id));
        archive_key(message.account_id, &path, message.uid)
    }

    /// The addresses each account answers to: its own and every send-as
    /// alias, lowercased. What an invitation's attendee list is matched
    /// against, so the card can say where the reader's own answer stands
    /// (#223).
    pub(super) fn identities_map(&self) -> HashMap<u32, Vec<String>> {
        let mut out: HashMap<u32, Vec<String>> = HashMap::new();
        for (i, cfg) in self.effective_config().iter().enumerate() {
            let mut addresses = vec![cfg.email.trim().to_lowercase()];
            for alias in &cfg.aliases {
                if let Some((_, addr)) = first_recipient(&alias.identity) {
                    addresses.push(addr.to_lowercase());
                }
            }
            addresses.retain(|a| !a.is_empty());
            out.insert(i as u32 + 1, addresses);
        }
        out
    }

    /// The invitations answered so far, as the readers take them: event key
    /// → the PARTSTAT sent and when.
    pub(super) fn invite_answers_map(&self) -> HashMap<String, (String, i64)> {
        self.invite_answers
            .iter()
            .map(|a| (a.key.clone(), (a.status.clone(), a.at)))
            .collect()
    }

    /// One of a card's invitation buttons (#223).
    fn invite_action(
        &mut self,
        message: Message,
        invite: Invite,
        action: crate::ui::message_view::InviteAction,
        sender: &ComponentSender<Self>,
    ) {
        use crate::ui::message_view::InviteAction;
        match action {
            InviteAction::AddToCalendar => self.open_invite_in_calendar(&invite),
            InviteAction::Answer(rsvp) => self.answer_invite(message, invite, rsvp, sender),
        }
    }

    /// "Add to Calendar": hand the event, as it arrived, to whatever
    /// application opens calendar files — the same road an attachment takes
    /// (`.ics` and all its portal handling), because that is exactly what
    /// this is.
    fn open_invite_in_calendar(&self, invite: &crate::models::Invite) {
        if invite.ics.is_empty() {
            self.notice_error(i18n("This message carries no calendar file to open."));
            return;
        }
        // Named for the meeting so the calendar's import dialog says what it
        // is about, rather than "invite.ics".
        let name = invite_calendar_file_name(&invite.summary);
        crate::ui::attachment_io::open_bytes(
            &name,
            invite.ics.as_bytes(),
            Some(self.window.upcast_ref::<gtk::Window>()),
        );
    }

    /// Accept, Maybe or Decline (the invite-answer-sync design, "Change on
    /// 2026-11-13"). The REPLY is always emailed ([`Self::email_invite_answer`],
    /// queued in the Outbox when offline), then the invitation is marked
    /// answered and archived — all at once, on the click. Where the account
    /// has its own Google calendar, the answer is also saved on the meeting
    /// there, best effort ([`Self::save_answer_in_calendar`]); what that
    /// comes to only picks the notice.
    ///
    /// While a save runs, the same answer again is ignored, so the organizer
    /// gets one email; a different answer is emailed at once and saved after
    /// the running save, so the calendar ends on the newest answer.
    fn answer_invite(
        &mut self,
        message: Message,
        invite: Invite,
        rsvp: Rsvp,
        sender: &ComponentSender<Self>,
    ) {
        if invite.organizer.is_none() {
            self.notice_error(i18n("This invitation names no organiser to answer."));
            return;
        }
        let key = self.invite_archive_key(&message);
        let remembered = remembered_rsvp_for_message(
            &self.invite_answers,
            message.account_id,
            &invite.key(),
            invite.sequence,
            &message.message_id,
            &key.1,
            message.uid,
        );
        let plan = self.invite_archives.click_version(
            &key,
            rsvp,
            remembered,
            invite.sequence,
            &message.message_id,
        );
        if !plan.send_rsvp {
            if plan.try_archive {
                self.archive_answered(message);
            }
            return;
        }
        let account = self.sending_account(&message);
        let request = Request {
            account_address: self
                .account_config(account)
                .map(|c| c.email.trim().to_string())
                .unwrap_or_default(),
            addresses: self.identities_map().remove(&account).unwrap_or_default(),
            uid: invite.uid.clone(),
            occurrence: !invite.recurrence_id.is_empty(),
            ics: invite.ics.clone(),
            partstat: rsvp.partstat().to_string(),
        };
        let account_id = message.account_id;
        let click = self
            .invites_in_flight
            .click(message.account_id, &invite.key(), rsvp, &request);
        if click == Click::Same {
            if plan.try_archive {
                self.archive_answered(message);
            }
            return;
        }
        // Records the answer too.
        self.email_invite_answer(&message, &invite, rsvp);
        // The calendar save is best effort and can take a while: say now
        // that the answer went, so the click never looks ignored.
        self.notice(answer_sent(rsvp));
        if plan.try_archive {
            self.archive_answered(message);
        }
        if click == Click::Queued {
            // The running save keeps the newest answer; an Archive move
            // already in progress is not queued again.
            return;
        }
        self.save_answer_in_calendar(account_id, invite, request, sender);
    }

    /// Save an emailed answer in the account's own Google calendar on a
    /// worker thread, which reports back through [`AppMsg::InviteStep`].
    fn save_answer_in_calendar(
        &self,
        account_id: u32,
        invite: Invite,
        request: Request,
        sender: &ComponentSender<Self>,
    ) {
        let store = self.calendar_store.clone();
        let input = sender.input_sender().clone();
        std::thread::spawn(move || {
            // Whatever happens here, Done goes back, so the invitation can
            // be answered again.
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // The demo's mail is made up: nothing of it goes to a real
                // calendar.
                let infos = if demo_mode() {
                    Ok(Vec::new())
                } else {
                    crate::calendar::calendar_infos_checked()
                };
                through_calendar::answer(store, infos, request, Waits::real())
            }))
            .unwrap_or_else(|_| Outcome::Failed(through_calendar::internal_error()));
            let _ = input.send(AppMsg::InviteStep(InviteStep::Done {
                account_id,
                invite: Box::new(invite),
                outcome,
            }));
        });
    }

    /// The calendar has had its say about an answer already emailed. When a
    /// different answer was given meanwhile, that one is saved now and its
    /// outcome makes the notice; otherwise the notice, and the invitation can
    /// be answered again.
    fn finish_invite_answer(
        &mut self,
        account_id: u32,
        invite: Invite,
        outcome: Outcome,
        sender: &ComponentSender<Self>,
    ) {
        if let Outcome::Failed(e) = &outcome {
            tracing::warn!("calendar: saving the answer to {} failed: {e}", invite.uid);
        }
        if let Some((_next, request)) = self.invites_in_flight.done(account_id, &invite.key()) {
            self.save_answer_in_calendar(account_id, invite, request, sender);
            return;
        }
        match answer_update(&outcome) {
            Some((text, false)) => self.notice(text),
            Some((text, true)) => self.notice_error(text),
            None => {}
        }
    }

    /// Mark an answered invitation on the server, then ask for an Archive
    /// move. The reader keeps the message until the worker confirms it.
    ///
    /// The move is the sweep's kind: not in the Edit menu's history (Ctrl+Z
    /// would bring it back only for the next sweep to archive it again),
    /// and remembered by Message-ID, so a sweep doesn't move it twice and a
    /// move back to the Inbox by hand counts as undone
    /// ([`Self::note_moved_to`]).
    pub(super) fn archive_answered(&mut self, m: Message) {
        let key = self.invite_archive_key(&m);
        let source = match archive_source(
            &m,
            self.folder_kind(m.account_id, m.folder_id),
            self.gmail_labels(m.account_id),
            self.inbox_copy(&m),
        ) {
            ArchiveSource::Move(source) => *source,
            ArchiveSource::AlreadyOutsideInbox => {
                self.invite_archives.already_archived(&key);
                return;
            }
            ArchiveSource::UnknownFolder => {
                self.invite_archives.unavailable(&key);
                self.notice_error(i18n("Your answer was sent, but the message folder is not ready. Click the same answer again to retry archiving."));
                return;
            }
        };
        let Some(path) = self.resolve_folder_path(&source) else {
            self.invite_archives.unavailable(&key);
            self.notice_error(i18n("Your answer was sent, but the message folder is not ready. Click the same answer again to retry archiving."));
            return;
        };
        self.send_to(
            source.account_id,
            MailRequest::SetAnswered {
                path: path.clone(),
                uid: source.uid,
                message_id: (!m.message_id.is_empty()).then(|| m.message_id.clone()),
            },
        );
        let protocol = self
            .saved_account_config(source.account_id)
            .map(|c| c.protocol);
        if matches!(
            protocol,
            Some(config::Protocol::Pop3 | config::Protocol::Local)
        ) {
            self.invite_archives.already_archived(&key);
            return;
        }
        let Some(dest) = auto_archive_dest(
            protocol,
            &path,
            self.folder_path_for(source.account_id, FolderKind::Archive),
        ) else {
            self.invite_archives.unavailable(&key);
            self.notice_error(i18n("Your answer was sent, but no Archive folder is available. Click the same answer again to retry archiving."));
            return;
        };
        if !self
            .invite_archives
            .start(&key, path.clone(), dest.clone(), source.clone())
        {
            return;
        }
        if !self.try_send_to(
            source.account_id,
            MailRequest::MoveMessages {
                path,
                uids: vec![source.uid],
                dest,
            },
        ) {
            self.invite_archives.failed(&key);
            self.notice_error(i18n("Your answer was sent, but archiving could not start. Click the same answer again to retry."));
            return;
        }
        self.bulk_pending += 1;
        self.update_busy_indicator();
    }

    /// Only a confirmed worker move files an invitation. A routine success
    /// is silent (#39): the click already said the answer went, and the
    /// invitation simply leaves the Inbox. A failure is still reported,
    /// kept as a card, with how to retry.
    fn finish_invite_archive(
        &mut self,
        account_id: u32,
        path: &str,
        uids: &[u32],
        dest: &str,
        success: bool,
    ) {
        for &uid in uids {
            let Some((m, ok)) = self
                .invite_archives
                .finish(account_id, path, uid, dest, success)
            else {
                continue;
            };
            if ok {
                if !m.message_id.is_empty() {
                    self.invite_sync
                        .answer_archived(&m.message_id, crate::datefmt::now());
                }
                self.discard_message(&m);
            }
            if let Some(text) = invite_archive_feedback(ok) {
                self.notice_error(text);
            }
        }
    }

    /// The answer RFC 5546 asks for, mailed to the organizer from the
    /// address that was invited, and recorded.
    ///
    /// No copy is filed in Sent — an RSVP is machinery, not correspondence,
    /// and the same is true of the unsubscribe requests the reader sends. A
    /// send that fails is reported and queued in the Outbox like any other.
    fn email_invite_answer(&mut self, message: &Message, invite: &Invite, rsvp: Rsvp) {
        let Some(organizer) = invite.organizer.as_ref().map(|o| o.email.clone()) else {
            self.notice_error(i18n("This invitation names no organizer to answer."));
            return;
        };
        let (from_alias, name, address) = self.invite_identity(message, invite);
        let ics = crate::mail::invite::reply_ics(invite, &name, &address, rsvp.partstat());
        let subject = match rsvp {
            crate::models::Rsvp::Accepted => {
                i18n_f("Accepted: {subject}", &[("subject", &invite.summary)])
            }
            crate::models::Rsvp::Tentative => {
                i18n_f("Tentative: {subject}", &[("subject", &invite.summary)])
            }
            crate::models::Rsvp::Declined => {
                i18n_f("Declined: {subject}", &[("subject", &invite.summary)])
            }
        };
        let who = if name.trim().is_empty() {
            address.clone()
        } else {
            name.clone()
        };
        let body = match rsvp {
            crate::models::Rsvp::Accepted => {
                i18n_f("{name} has accepted this invitation.", &[("name", &who)])
            }
            crate::models::Rsvp::Tentative => i18n_f(
                "{name} has tentatively accepted this invitation.",
                &[("name", &who)],
            ),
            crate::models::Rsvp::Declined => {
                i18n_f("{name} has declined this invitation.", &[("name", &who)])
            }
        };
        let mut out = machine_message(
            self.sending_account(message),
            from_alias,
            organizer,
            subject,
            body,
            // An answer belongs to the conversation the invitation started,
            // so the organizer's client files it with the request.
            message.message_id.clone(),
        );
        out.calendar = Some(crate::worker::CalendarPart {
            ics,
            method: "REPLY".to_string(),
        });
        self.send_unfiled(out);
        self.record_invite_answer(message, invite, rsvp);
    }

    /// The identity an answer leaves under: the address on the invitation's
    /// attendee list that belongs to this account (a calendar knows its
    /// guest by the address it invited), else the alias the message was
    /// addressed to, else the account itself. Returns the send-as alias for
    /// the wire (`None` for the account), the name to put on the attendee
    /// line, and the bare address.
    fn invite_identity(
        &self,
        message: &Message,
        invite: &crate::models::Invite,
    ) -> (Option<String>, String, String) {
        let Some(cfg) = self.account_config(self.sending_account(message)) else {
            return (None, String::new(), String::new());
        };
        let invited: Vec<String> = invite
            .attendees
            .iter()
            .map(|a| a.email.to_lowercase())
            .collect();
        for alias in &cfg.aliases {
            if let Some((name, addr)) = first_recipient(&alias.identity) {
                if invited.iter().any(|i| *i == addr.to_lowercase()) {
                    return (Some(alias.identity.clone()), name, addr);
                }
            }
        }
        if invited.iter().any(|i| *i == cfg.email.to_lowercase()) {
            return (None, cfg.name.clone(), cfg.email.clone());
        }
        // Not on the list under any address we know: answer as whoever the
        // message was addressed to, which is the unsubscribe rule and the
        // best guess there is.
        match self.unsubscribe_from(message) {
            (Some(alias), addr) => {
                let name = first_recipient(&alias).map(|(n, _)| n).unwrap_or_default();
                (Some(alias), name, addr)
            }
            (None, addr) => (None, cfg.name.clone(), addr),
        }
    }

    /// Remember an answer, and tell the readers so the banner says so.
    fn record_invite_answer(
        &mut self,
        message: &Message,
        invite: &crate::models::Invite,
        rsvp: crate::models::Rsvp,
    ) {
        let key = invite.key();
        if key.is_empty() {
            return;
        }
        // One answer per meeting per account; a record with no account is
        // the same meeting's, from before accounts were stored.
        self.invite_answers
            .retain(|a| !(a.key == key && (a.account == message.account_id || a.account == 0)));
        let source_path = self.invite_archive_key(message).1;
        self.invite_answers.push(config::InviteAnswer {
            account: message.account_id,
            key,
            status: rsvp.partstat().to_string(),
            at: crate::datefmt::now(),
            summary: invite.summary.clone(),
            sequence: Some(invite.sequence),
            start: Some(invite.start),
            end: Some(invite.end),
            all_day: Some(invite.all_day),
            source_message_id: message.message_id.clone(),
            source_path,
            source_uid: message.uid,
        });
        config::save_invite_answers(&self.invite_answers);
        let map = self.invite_answers_map();
        self.message_view
            .emit(MessageViewInput::SetInviteAnswers(map.clone()));
        self.popouts_emit(|| MessageWindowInput::SetInviteAnswers(map.clone()));
    }

    /// File a calendar notice out of the Inbox into Archive, for an account
    /// that asked for it (`AccountConfig::file_calendar_notices`). Runs on
    /// every sender check, which the prefetch delivers as mail arrives, so
    /// the notice is gone before it is opened. Returns whether it moved.
    ///
    /// The notice is marked read as it goes, so it does not count as new.
    ///
    /// Only from the Inbox, and only when the account has an Archive: this
    /// is housekeeping, so where it cannot apply it says nothing.
    pub(super) fn file_calendar_notice(
        &mut self,
        key: Option<super::conversation::BodyKey>,
        check: &crate::models::SenderCheck,
    ) -> bool {
        let Some((account_id, folder_id, uid)) = key else {
            return false;
        };
        let k = (account_id, folder_id, uid);
        let reader = self
            .current
            .iter()
            .chain(self.current_thread.iter())
            .map(super::conversation::body_key);
        let windows = self
            .popouts
            .values()
            .map(|p| (p.message, p.members.as_slice()));
        let place = FilingPlace {
            switched_on: self
                .account_config(account_id)
                .is_some_and(|c| c.file_calendar_notices),
            in_inbox: self.folder_kind(account_id, folder_id)
                == Some(crate::models::FolderKind::Inbox),
            has_archive: self
                .folder_path_for(account_id, crate::models::FolderKind::Archive)
                .is_some(),
            on_screen: on_screen(k, reader, windows),
        };
        if !place.allows_filing() {
            return false;
        }
        let Some(m) = self
            .message_cache
            .get(&(account_id, folder_id))
            .and_then(|ms| ms.iter().find(|m| m.uid == uid).cloned())
        else {
            return false;
        };
        let own = self
            .identities_map()
            .remove(&account_id)
            .unwrap_or_default();
        let invite = check.invite.as_deref();
        let answered = invite.is_some_and(|i| {
            let k = i.key();
            !k.is_empty() && self.invite_answers.iter().any(|a| a.key == k)
        });
        let notice = crate::mail::invite::calendar_notice(&crate::mail::invite::NoticeFacts {
            invite,
            from_addr: &m.from_addr,
            subject: &m.subject,
            own: &own,
            answered,
        });
        if notice.is_none() {
            return false;
        }
        // Filed and silenced: marked read before it leaves the Inbox, the
        // way a filter's mark-read runs ahead of its move.
        self.set_read(&m, true);
        let mut m = m;
        m.unread = false;
        self.move_to(m, crate::models::FolderKind::Archive);
        true
    }

    /// The messages the router sends here (see `AppModel::route`).
    pub(super) fn on_invites(&mut self, msg: AppMsg, sender: ComponentSender<Self>) {
        match msg {
            AppMsg::InviteAction {
                message,
                invite,
                action,
            } => {
                self.invite_action(*message, *invite, action, &sender);
            }
            AppMsg::InviteStep(InviteStep::Done {
                account_id,
                invite,
                outcome,
            }) => self.finish_invite_answer(account_id, *invite, outcome, &sender),
            AppMsg::MoveMessagesResult {
                account_id,
                path,
                uids,
                dest,
                success,
            } => {
                self.finish_invite_archive(account_id, &path, &uids, &dest, success);
                self.finish_sweep_archive_result(account_id, &path, &uids, &dest, success, &sender);
            }
            _ => unreachable!("not routed to on_invites"),
        }
    }
}

/// What the calendar's outcome adds once the click has already said the
/// answer was sent: nothing when it was saved or no calendar was involved,
/// a note when it lags, an error when it failed.
fn answer_update(outcome: &Outcome) -> Option<(String, bool)> {
    match outcome {
        Outcome::NoCalendar | Outcome::Saved => None,
        Outcome::Later => Some((
            i18n("Your answer was sent. Calendar will show it once the meeting syncs."),
            false,
        )),
        Outcome::Failed(_) => Some((
            i18n("Your answer was sent, but Calendar couldn't be updated."),
            true,
        )),
    }
}

/// What a finished archive move after an answer shows: nothing when it
/// moved (#39, archiving an answered invitation is silent), the error and how
/// to retry when it did not.
fn invite_archive_feedback(moved: bool) -> Option<String> {
    (!moved).then(|| {
        i18n("Your answer was sent, but this invitation was not archived. Click the same answer again to retry.")
    })
}

/// The notice once an answer is on its way to the organizer.
fn answer_sent(rsvp: Rsvp) -> String {
    match rsvp {
        Rsvp::Accepted => i18n("Your answer has been sent: accepted."),
        Rsvp::Tentative => i18n("Your answer has been sent: maybe."),
        Rsvp::Declined => i18n("Your answer has been sent: declined."),
    }
}

/// The file name an invitation opens under. Limit by characters rather than
/// bytes: slicing a UTF-8 string at a fixed byte offset panics inside a
/// multi-byte character, as a long non-Latin meeting title does.
fn invite_calendar_file_name(summary: &str) -> String {
    let stem: String = summary
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .take(60)
        .collect();
    match stem.trim() {
        "" => "invite.ics".to_string(),
        stem => format!("{stem}.ics"),
    }
}

/// Whether the message `k` is on screen anywhere: in the reader or an open
/// conversation (`reader`, by [`super::conversation::body_key`]), or in a
/// pop-out window, as the message it opened on or any member it shows.
/// Filing it would pull it from under whoever is reading it.
fn on_screen<'a>(
    k: super::conversation::BodyKey,
    reader: impl IntoIterator<Item = super::conversation::BodyKey>,
    windows: impl IntoIterator<
        Item = (
            super::conversation::BodyKey,
            &'a [(super::conversation::BodyKey, (u32, u32))],
        ),
    >,
) -> bool {
    reader.into_iter().any(|r| r == k)
        || windows
            .into_iter()
            .any(|(message, members)| message == k || members.iter().any(|(m, _)| *m == k))
}

/// Where a calendar notice stands, for whether it may be filed at all.
#[derive(Debug, Clone, Copy, Default)]
struct FilingPlace {
    /// The account's "File calendar notices" switch.
    switched_on: bool,
    /// It is in the account's Inbox: nothing is filed from anywhere else.
    in_inbox: bool,
    /// The account has an Archive to file it in.
    has_archive: bool,
    /// It is shown in the reader, an open conversation or a pop-out.
    on_screen: bool,
}

impl FilingPlace {
    fn allows_filing(self) -> bool {
        self.switched_on && self.in_inbox && self.has_archive && !self.on_screen
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use through_calendar::Outcome;

    fn mail(account_id: u32, folder_id: u32, uid: u32) -> Message {
        Message {
            account_id,
            folder_id,
            uid,
            id: uid,
            from_name: String::new(),
            from_addr: String::new(),
            reply_to: String::new(),
            reply_to_name: String::new(),
            to: String::new(),
            cc: String::new(),
            bcc: String::new(),
            subject: String::new(),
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
            message_id: String::new(),
            references: String::new(),
            importance: Default::default(),
            due: 0,
            labels: Vec::new(),
        }
    }

    #[test]
    fn first_decline_and_rapid_second_click_send_one_rsvp_and_one_move() {
        let mut archive = ArchiveTracker::default();
        let key = archive_key(1, "INBOX", 7);
        assert_eq!(
            archive.click(&key, Rsvp::Declined, None),
            ClickPlan::SEND_AND_ARCHIVE
        );
        assert!(archive.start(&key, "INBOX".into(), "Archive".into(), mail(1, 2, 7)));
        assert_eq!(archive.click(&key, Rsvp::Declined, None), ClickPlan::NONE);
        assert!(archive.finish(1, "INBOX", 7, "Archive", true).is_some());
        assert_eq!(archive.click(&key, Rsvp::Declined, None), ClickPlan::NONE);
    }

    #[test]
    fn folder_renumber_keeps_the_in_flight_archive_and_rsvp() {
        let mut archive = ArchiveTracker::default();
        assert_eq!(
            archive.click(&archive_key(1, "INBOX", 7), Rsvp::Declined, None),
            ClickPlan::SEND_AND_ARCHIVE
        );
        assert!(archive.start(
            &archive_key(1, "INBOX", 7),
            "INBOX".into(),
            "Archive".into(),
            mail(1, 2, 7)
        ));
        assert_eq!(
            archive.click(&archive_key(1, "INBOX", 7), Rsvp::Declined, None),
            ClickPlan::NONE
        );
    }

    #[test]
    fn restart_retries_archive_without_resending_the_saved_answer() {
        let answers = [config::InviteAnswer {
            account: 1,
            key: "event-7".into(),
            status: "DECLINED".into(),
            at: 0,
            summary: String::new(),
            sequence: Some(1),
            start: None,
            end: None,
            all_day: None,
            source_message_id: "old@example.org".into(),
            source_path: "INBOX".into(),
            source_uid: 7,
        }];
        let mut archive = ArchiveTracker::default();
        let remembered =
            remembered_rsvp_for_message(&answers, 1, "event-7", 1, "old@example.org", "INBOX", 7);
        assert_eq!(
            archive.click(&archive_key(1, "INBOX", 7), Rsvp::Declined, remembered),
            ClickPlan::ARCHIVE_ONLY
        );
        assert_eq!(
            archive.click(
                &archive_key(2, "INBOX", 7),
                Rsvp::Declined,
                remembered_rsvp_for_message(
                    &answers,
                    2,
                    "event-7",
                    1,
                    "old@example.org",
                    "INBOX",
                    7
                )
            ),
            ClickPlan::SEND_AND_ARCHIVE
        );
        assert_eq!(
            archive.click(&archive_key(1, "INBOX", 7), Rsvp::Accepted, remembered),
            ClickPlan::SEND_AND_ARCHIVE
        );
    }

    #[test]
    fn updated_invitation_sends_a_new_rsvp_after_restart() {
        let old = config::InviteAnswer {
            account: 1,
            key: "event-7".into(),
            status: "ACCEPTED".into(),
            at: 0,
            summary: String::new(),
            sequence: Some(1),
            start: None,
            end: None,
            all_day: None,
            source_message_id: "old@example.org".into(),
            source_path: "INBOX".into(),
            source_uid: 7,
        };
        assert_eq!(
            remembered_rsvp_for_message(
                std::slice::from_ref(&old),
                1,
                "event-7",
                2,
                "old@example.org",
                "INBOX",
                7
            ),
            None
        );
        assert_eq!(
            remembered_rsvp_for_message(&[old], 1, "event-7", 1, "new@example.org", "INBOX", 9),
            None
        );
    }

    #[test]
    fn sequence_bump_on_same_message_sends_a_new_answer() {
        let mut archive = ArchiveTracker::default();
        let key = archive_key(1, "INBOX", 7);
        assert_eq!(
            archive.click_version(&key, Rsvp::Accepted, None, 1, "m@example.org"),
            ClickPlan::SEND_AND_ARCHIVE
        );
        archive.start(&key, "INBOX".into(), "Archive".into(), mail(1, 2, 7));
        assert_eq!(
            archive.click_version(&key, Rsvp::Accepted, None, 2, "m@example.org"),
            ClickPlan::SEND_ONLY
        );
    }

    #[test]
    fn missing_archive_or_failed_move_retries_without_another_rsvp() {
        let mut archive = ArchiveTracker::default();
        let key = archive_key(1, "INBOX", 7);
        assert_eq!(
            archive.click(&key, Rsvp::Declined, None),
            ClickPlan::SEND_AND_ARCHIVE
        );
        archive.unavailable(&key);
        assert_eq!(
            archive.click(&key, Rsvp::Declined, None),
            ClickPlan::ARCHIVE_ONLY
        );
        assert!(archive.start(&key, "INBOX".into(), "Archive".into(), mail(1, 2, 7)));
        assert_eq!(archive.click(&key, Rsvp::Declined, None), ClickPlan::NONE);
        assert_eq!(
            archive
                .finish(1, "INBOX", 7, "Archive", false)
                .map(|(_, ok)| ok),
            Some(false)
        );
        assert_eq!(
            archive.click(&key, Rsvp::Declined, None),
            ClickPlan::ARCHIVE_ONLY
        );
        assert!(archive.start(&key, "INBOX".into(), "Archive".into(), mail(1, 2, 7)));
        assert_eq!(
            archive
                .finish(1, "INBOX", 7, "Archive", true)
                .map(|(_, ok)| ok),
            Some(true)
        );
        assert_eq!(archive.click(&key, Rsvp::Declined, None), ClickPlan::NONE);
    }

    #[test]
    fn archive_completion_is_scoped_by_account_source_and_destination() {
        let mut archive = ArchiveTracker::default();
        for account in [1, 2] {
            let key = archive_key(account, "INBOX", 7);
            archive.click(&key, Rsvp::Declined, None);
            assert!(archive.start(&key, "INBOX".into(), "Archive".into(), mail(account, 2, 7)));
        }
        assert!(archive.finish(1, "Other", 7, "Archive", true).is_none());
        assert!(archive.finish(1, "INBOX", 7, "Elsewhere", true).is_none());
        assert_eq!(
            archive
                .finish(1, "INBOX", 7, "Archive", true)
                .unwrap()
                .0
                .account_id,
            1
        );
        assert_eq!(
            archive.click(&archive_key(2, "INBOX", 7), Rsvp::Declined, None),
            ClickPlan::NONE
        );
        assert_eq!(
            archive
                .finish(2, "INBOX", 7, "Archive", false)
                .unwrap()
                .0
                .account_id,
            2
        );
        assert_eq!(
            archive.click(&archive_key(2, "INBOX", 7), Rsvp::Declined, None),
            ClickPlan::ARCHIVE_ONLY
        );
    }

    #[test]
    fn changed_answer_during_slow_move_does_not_queue_another_move() {
        let mut archive = ArchiveTracker::default();
        let key = archive_key(1, "INBOX", 7);
        archive.click(&key, Rsvp::Declined, None);
        archive.start(&key, "INBOX".into(), "Archive".into(), mail(1, 2, 7));
        assert_eq!(
            archive.click(&key, Rsvp::Accepted, None),
            ClickPlan::SEND_ONLY
        );
        assert_eq!(archive.click(&key, Rsvp::Accepted, None), ClickPlan::NONE);
        assert_eq!(archive.worker_stopped(1), [("INBOX".to_string(), 7)]);
        assert_eq!(
            archive.click(&key, Rsvp::Accepted, None),
            ClickPlan::ARCHIVE_ONLY
        );
    }

    #[test]
    fn gmail_label_answer_moves_the_inbox_copy_only() {
        let label = mail(1, 9, 88);
        let inbox = mail(1, 2, 7);
        assert_eq!(
            archive_source(&label, Some(FolderKind::Custom), true, Some(inbox.clone())),
            ArchiveSource::Move(Box::new(inbox))
        );
        assert_eq!(
            archive_source(&label, Some(FolderKind::Custom), false, None),
            ArchiveSource::AlreadyOutsideInbox
        );
        assert_eq!(
            archive_source(&label, None, false, None),
            ArchiveSource::UnknownFolder
        );
        assert_eq!(
            archive_source(&label, Some(FolderKind::Inbox), true, None),
            ArchiveSource::Move(Box::new(label))
        );
    }

    /// A notice is filed only from the Inbox of an account that asked for
    /// it, into an Archive it has, and never while it is on screen.
    #[test]
    fn a_notice_is_filed_only_where_the_account_asked_and_not_on_screen() {
        let ok = FilingPlace {
            switched_on: true,
            in_inbox: true,
            has_archive: true,
            on_screen: false,
        };
        assert!(ok.allows_filing());
        for place in [
            FilingPlace {
                switched_on: false,
                ..ok
            },
            FilingPlace {
                in_inbox: false,
                ..ok
            },
            FilingPlace {
                has_archive: false,
                ..ok
            },
            FilingPlace {
                on_screen: true,
                ..ok
            },
        ] {
            assert!(!place.allows_filing(), "{place:?}");
        }
    }

    /// A notice open anywhere stays: in the reader or a conversation, or in
    /// a pop-out window, as the message it opened on or one it shows.
    #[test]
    fn a_notice_on_screen_anywhere_is_not_filed() {
        let k = (1, 4, 70);
        let other = (1, 4, 71);
        let elsewhere = (2, 4, 70);
        let none: [(_, &[_]); 0] = [];
        assert!(!on_screen(k, [], none));
        assert!(!on_screen(
            k,
            [other, elsewhere],
            [(other, &[(other, (1, 9))][..])]
        ));
        assert!(on_screen(k, [other, k], none));
        assert!(on_screen(k, [], [(k, &[][..])]));
        assert!(on_screen(
            k,
            [],
            [(other, &[(other, (1, 9)), (k, (1, 8))][..])]
        ));
    }

    /// The filer hands the reader, every conversation card and every
    /// pop-out to [`on_screen`], asks the pure rules, and marks the notice
    /// read before it moves it to Archive. (A pop-out holds a GTK window,
    /// which a unit test cannot make; [`on_screen`] is tested above on the
    /// keys the filer gives it.)
    #[test]
    fn the_filer_guards_every_window_and_marks_read_before_moving() {
        let source = include_str!("invites.rs");
        let start = source.find("fn file_calendar_notice(").expect("filer");
        let end = start + source[start..].find("fn on_invites(").expect("next fn");
        let flat: String = source[start..end].split_whitespace().collect();
        for guard in [
            ".current.iter().chain(self.current_thread.iter())",
            ".popouts.values().map(|p|(p.message,p.members.as_slice()))",
            "on_screen:on_screen(k,reader,windows)",
            "place.allows_filing()",
            "crate::mail::invite::calendar_notice(",
        ] {
            assert!(flat.contains(guard), "missing {guard}");
        }
        let read = flat
            .find("self.set_read(&m,true)")
            .expect("not marked read");
        let moved = flat
            .find("self.move_to(m,crate::models::FolderKind::Archive)")
            .expect("not moved to Archive");
        assert!(read < moved, "marked read after the move");
    }

    /// Every sender check passes the filer, and a notice it filed is not
    /// shown afterwards.
    #[test]
    fn the_sender_check_hands_every_message_to_the_filer() {
        let source: String = include_str!("events_bodies.rs")
            .split_whitespace()
            .collect();
        let checked = source.find("AppMsg::SenderChecked{").expect("handler");
        let filed = source[checked..]
            .find("ifself.file_calendar_notice(key,&check){return;}")
            .map(|i| i + checked)
            .expect("the sender check no longer files calendar notices");
        let shown = source[checked..]
            .find("MessageViewInput::SetSenderCheck(")
            .map(|i| i + checked)
            .expect("shown");
        assert!(filed < shown);
    }

    /// The click itself says the answer is on its way: the calendar save is
    /// best effort and can take a while, or never answer. Only a calendar
    /// that lags or fails says anything more, and the older answer's notice
    /// is not lost.
    #[test]
    fn the_click_says_the_answer_was_sent_before_the_calendar_answers() {
        let source = include_str!("invites.rs");
        let flat = |name| -> String { body(source, name).split_whitespace().collect() };
        let answer = flat("answer_invite");
        let emailed = answer.find("self.email_invite_answer(").expect("email");
        let noticed = answer
            .find("self.notice(answer_sent(rsvp))")
            .expect("no notice on the click");
        let saved = answer.find("self.save_answer_in_calendar(").expect("save");
        assert!(emailed < noticed && noticed < saved, "notice order");

        assert_eq!(answer_update(&Outcome::NoCalendar), None);
        assert_eq!(answer_update(&Outcome::Saved), None);
        assert_eq!(
            answer_update(&Outcome::Later),
            Some((
                i18n("Your answer was sent. Calendar will show it once the meeting syncs."),
                false
            ))
        );
        assert_eq!(
            answer_update(&Outcome::Failed("the server said no".into())),
            Some((
                i18n("Your answer was sent, but Calendar couldn't be updated."),
                true
            ))
        );
        for rsvp in [Rsvp::Accepted, Rsvp::Tentative, Rsvp::Declined] {
            assert!(!answer_sent(rsvp).is_empty());
        }
    }

    /// The body of `fn name` in this file, up to the next method.
    fn body(source: &'static str, name: &str) -> &'static str {
        let start = source.find(&format!("    fn {name}(")).unwrap();
        let rest = &source[start..];
        let end = rest[4..].find("\n    fn ").map_or(rest.len(), |e| e + 4);
        let end = end.min(
            rest[4..]
                .find("\n    pub(super) fn ")
                .map_or(rest.len(), |e| e + 4),
        );
        &rest[..end]
    }

    /// Calendar completion never sends another RSVP or moves the message;
    /// click and archive state own those operations. The behavior of repeated
    /// and queued clicks is exercised by the tracker tests above.
    #[test]
    fn calendar_completion_does_not_resend_or_rearchive() {
        let source = include_str!("invites.rs");
        // Without whitespace, so rustfmt's line breaks don't matter.
        let flat = |name| -> String { body(source, name).split_whitespace().collect() };
        let answer = flat("answer_invite");
        assert_eq!(answer.matches("self.email_invite_answer(").count(), 1);
        let save = body(source, "save_answer_in_calendar");
        assert!(save.contains("std::thread::spawn"));

        let finish = flat("finish_invite_answer");
        for call in [
            "email_invite_answer(",
            "send_unfiled(",
            "record_invite_answer(",
            "archive_answered(",
        ] {
            assert!(
                !finish.contains(call),
                "the calendar's outcome calls {call}"
            );
        }
        assert!(finish.contains("invites_in_flight.done(account_id,&invite.key())"));
        assert!(finish.contains("self.save_answer_in_calendar("));

        let email = body(source, "email_invite_answer");
        assert_eq!(email.matches("self.send_unfiled(").count(), 1);
    }

    #[test]
    fn a_long_unicode_invitation_title_makes_a_valid_file_name() {
        let summary = "Еженедельная встреча руководителей и менеджеров по продажам ".repeat(2);
        let name = invite_calendar_file_name(&summary);
        let stem = name.trim_end_matches(".ics");
        assert!(!stem.is_empty());
        assert!(stem.chars().count() <= 60);
        assert!(name.ends_with(".ics"));
    }

    #[test]
    fn archiving_an_answered_invitation_is_silent_unless_it_fails() {
        assert_eq!(invite_archive_feedback(true), None);
        let failed = invite_archive_feedback(false).expect("a failed move is reported");
        assert!(failed.contains("retry"), "{failed}");

        // The finish raises no passing notice of its own; only the error
        // path speaks, as an error card.
        let source = include_str!("invites.rs");
        let finish: String = body(source, "finish_invite_archive")
            .split_whitespace()
            .collect();
        assert!(
            !finish.contains("self.notice("),
            "routine archive cue is back"
        );
        assert!(finish.contains("self.notice_error(text)"));
    }

    #[test]
    fn an_invitation_without_usable_title_uses_a_fallback_name() {
        assert_eq!(invite_calendar_file_name(""), "invite.ics");
        assert_eq!(invite_calendar_file_name("<>"), "invite.ics");
    }
}
