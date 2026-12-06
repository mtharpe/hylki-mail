//! Invitations answered elsewhere (invite-answer-sync, part 2 and 3 of the
//! design): an invitation still in an Inbox is archived once it needs
//! nothing more from the user. That is when it was called off, when it
//! repeats a meeting version already answered, or when the user's own Google
//! calendar shows their answer (given in Calendar, on the phone, on the
//! web). Nothing is ever sent: the answer already reached the organizer
//! from wherever it was given.
//!
//! The sweep reads the cache and the calendar on a thread of its own, at
//! start-up, whenever an Inbox has synced, and every five minutes while the
//! network is up; one sweep runs at a time. Each batch archived gets one
//! toast with Undo, and an undone message is never archived automatically
//! again (its Message-ID is kept in invites.toml).

use std::collections::{HashMap, HashSet};

use relm4::prelude::*;

use crate::calendar::{CalendarInfo, CalendarStore};
use crate::config;
use crate::i18n::{i18n, ni18n_f};
use crate::models::{FolderKind, Invite, Message};
use crate::ui::message_view::MessageViewInput;
use crate::ui::message_window::MessageWindowInput;
use crate::worker::MailRequest;

use super::model::AppModel;
use super::msg::AppMsg;

/// How far back the sweep looks: invitations received in the last 30 days
/// (Settled 2). Older ones are left as they are.
pub(super) const SWEEP_WINDOW: i64 = 30 * 24 * 3600;

/// How often the sweep runs on its own while the network is up.
const SWEEP_EVERY_SECS: u32 = 5 * 60;

/// How long the triggers of a sweep are gathered before it runs.
const SWEEP_GATHER_SECS: u32 = 3;

/// How long one meeting's calendar lookup may take.
const LOOKUP_BUDGET: std::time::Duration = std::time::Duration::from_secs(25);

/// How long a sweep remembers a move it has sent before that move has
/// landed. Past this, a message still in the Inbox is tried again: the
/// move may have failed, and nothing else retries it this session.
const ARCHIVE_PENDING_SECS: i64 = 120;

/// Why an invitation is archived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Why {
    /// METHOD:CANCEL or STATUS:CANCELLED.
    Cancelled,
    /// A version of a meeting the user already answered.
    Updated,
    /// The calendar shows the user's answer: this PARTSTAT.
    Answered(String),
}

/// One invitation the sweep archives.
#[derive(Debug, Clone)]
pub(crate) struct SweepItem {
    /// The Inbox it sits in.
    pub(crate) path: String,
    pub(crate) message: Message,
    pub(crate) invite: Invite,
    pub(crate) why: Why,
    /// The account's address when the sweep ran. Ids are positions and are
    /// renumbered when an account is removed, so finishing checks this
    /// rather than trusting the id the message carries.
    pub(crate) account_email: String,
}

/// Who the user is on one account: what its own calendar is found by, and
/// every address an attendee line may name them with.
#[derive(Debug, Clone, Default)]
pub(super) struct SweepAccount {
    pub(super) address: String,
    pub(super) identities: Vec<String>,
}

/// What the sweep knows from the app when it starts.
#[derive(Debug, Clone, Default)]
pub(super) struct SweepContext {
    /// Unix seconds.
    pub(super) now: i64,
    /// Recorded answers keyed by account and exact event/occurrence. Their
    /// sequence and times must match; legacy incomplete records cannot
    /// confirm that the current invitation has been answered.
    pub(super) answered: HashMap<(u32, String), config::InviteAnswer>,
    /// Message-IDs never to archive automatically: undone, or archived
    /// already in this session.
    pub(super) skip: HashSet<String>,
    /// The accounts that are running, by id.
    pub(super) accounts: HashMap<u32, SweepAccount>,
}

/// The invitations among `candidates` (from
/// [`crate::cache::Cache::inbox_invites_since`]) to archive, and why.
/// Blocking: the calendar is read through `store`.
pub(super) fn sweep(
    candidates: Vec<(String, Message, Invite)>,
    ctx: &SweepContext,
    calendars: &[CalendarInfo],
    store: &dyn CalendarStore,
) -> Vec<SweepItem> {
    let oldest = ctx.now - SWEEP_WINDOW;
    let skip: HashSet<String> = ctx.skip.iter().map(|id| id.to_lowercase()).collect();
    let mut out = Vec::new();
    for (path, message, invite) in candidates {
        // An undo is remembered by Message-ID: without one it couldn't be,
        // so such a message is never moved automatically.
        if message.timestamp < oldest
            || message.message_id.is_empty()
            || skip.contains(&message.message_id.to_lowercase())
        {
            continue;
        }
        let Some(account) = ctx.accounts.get(&message.account_id) else {
            continue;
        };
        let why = if invite.method == "CANCEL" || invite.cancelled {
            Why::Cancelled
        } else if invite.method != "REQUEST" || invite.uid.is_empty() {
            continue;
        } else if answered_before(ctx, message.account_id, &invite) {
            Why::Updated
        } else {
            let Some(calendar) = crate::calendar::own_google_calendar(calendars, &account.address)
            else {
                continue;
            };
            match calendar_answer(store, &calendar.uid, &invite, &account.identities) {
                Some(partstat) => Why::Answered(partstat),
                None => continue,
            }
        };
        out.push(SweepItem {
            path,
            message,
            invite,
            why,
            account_email: account.address.clone(),
        });
    }
    out
}

/// Only a recorded answer to this exact event version can hide its email.
/// A series answer is not proof that a changed occurrence was answered, and
/// missing metadata must never be taken for sequence zero or unchanged times.
fn answered_before(ctx: &SweepContext, account: u32, invite: &Invite) -> bool {
    invite.start != 0
        && ctx
            .answered
            .get(&(account, invite.key()))
            .is_some_and(|answer| {
                answer.sequence == Some(invite.sequence)
                    && answer.start == Some(invite.start)
                    && answer.end == Some(invite.end)
                    && answer.all_day == Some(invite.all_day)
            })
}

/// Whether `account_id` still names the account at `email`: ids are
/// positions in the config, so removing an account renumbers the ones after
/// it, and a sweep gathered before that must not act on the old id.
pub(super) fn still_that_account(account_id: u32, email: &str, emails: &[&str]) -> bool {
    emails
        .iter()
        .position(|e| e.trim().eq_ignore_ascii_case(email))
        .map(|i| i as u32 + 1)
        == Some(account_id)
}

/// The user's answer to `invite` in the calendar `source_uid`: the series'
/// for an email about the series, the occurrence's for one about an
/// occurrence (Settled 3). `None` when unanswered, not there, the user isn't
/// a guest, or the calendar can't be read.
fn calendar_answer(
    store: &dyn CalendarStore,
    source_uid: &str,
    invite: &Invite,
    identities: &[String],
) -> Option<String> {
    let deadline = std::time::Instant::now() + LOOKUP_BUDGET;
    let read = |what: Result<Option<String>, String>| match what {
        Ok(found) => found,
        Err(e) => {
            tracing::info!("invite sweep: couldn't read a meeting: {e}");
            tracing::debug!("invite sweep: the meeting was {:?}", invite.summary);
            None
        }
    };
    // The same read as an answer's: a lone stored instance is never taken
    // for the series it was handed back for.
    let event = read(super::invites::through_calendar::event_for(
        store,
        source_uid,
        &invite.uid,
        !invite.recurrence_id.is_empty(),
        &invite.ics,
        deadline,
    ))?;
    // A calendar may still hold the answer to an older version while the
    // rescheduled email is already here. PARTSTAT alone is not enough.
    let stored = crate::mail::invite::parse(&event)?;
    let incoming = crate::mail::invite::parse(&invite.ics)?;
    if incoming.start == 0
        || stored.sequence != incoming.sequence
        || stored.start != incoming.start
        || stored.end != incoming.end
        || stored.all_day != incoming.all_day
    {
        return None;
    }
    crate::calendar::my_partstat(&event, identities)
        .filter(|p| matches!(p.as_str(), "ACCEPTED" | "TENTATIVE" | "DECLINED"))
}

/// The answers the calendar showed, to record as if given here.
pub(super) fn answers_to_record(items: &[SweepItem], now: i64) -> Vec<config::InviteAnswer> {
    items
        .iter()
        .filter_map(|item| match &item.why {
            Why::Answered(status) => Some(config::InviteAnswer {
                account: item.message.account_id,
                key: item.invite.key(),
                status: status.clone(),
                at: now,
                summary: item.invite.summary.clone(),
                sequence: Some(item.invite.sequence),
                start: Some(item.invite.start),
                end: Some(item.invite.end),
                all_day: Some(item.invite.all_day),
                source_message_id: String::new(),
                source_path: String::new(),
                source_uid: 0,
            }),
            _ => None,
        })
        .collect()
}

/// The toast's text for a batch of `n` archived, or nothing for none.
pub(super) fn batch_notice(n: usize) -> Option<String> {
    (n > 0).then(|| {
        ni18n_f(
            "Archived {n} answered invitation",
            "Archived {n} answered invitations",
            n as u32,
            &[("n", &n.to_string())],
        )
    })
}

/// Where an invitation in the Inbox `inbox` is archived automatically,
/// after an answer or by the sweep: the account's Archive. None when it has
/// none (or it is the Inbox itself), and never on POP3, where a move is a
/// delete on the server, or On This Computer. `protocol` is None for an
/// account that isn't known.
pub(super) fn auto_archive_dest(
    protocol: Option<config::Protocol>,
    inbox: &str,
    archive: Option<String>,
) -> Option<String> {
    match protocol? {
        config::Protocol::Pop3 | config::Protocol::Local => None,
        _ => archive.filter(|dest| dest != inbox),
    }
}

/// What finishing one swept invitation comes to: mark it answered (and
/// record the answer the calendar showed), move it to the archive, or both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SweepDecision {
    pub(super) mark_answered: bool,
    pub(super) dest: Option<String>,
}

/// What to do with a swept invitation. An answer is always recorded and
/// marked answered, with or without somewhere to archive it; a cancellation
/// or an update is only acted on when it can be archived.
pub(super) fn decide(why: &Why, dest: Option<String>) -> Option<SweepDecision> {
    match (why, dest) {
        (Why::Answered(_), dest) => Some(SweepDecision {
            mark_answered: true,
            dest,
        }),
        (_, Some(dest)) => Some(SweepDecision {
            mark_answered: false,
            dest: Some(dest),
        }),
        (_, None) => None,
    }
}

/// One sweep at a time: a sweep asked for while one runs is run once more
/// when it ends, so a sync landing mid-sweep isn't lost.
#[derive(Debug, Default)]
pub(super) struct SweepGate {
    running: bool,
    again: bool,
}

impl SweepGate {
    /// Whether a sweep may start now.
    pub(super) fn try_start(&mut self) -> bool {
        if self.running {
            self.again = true;
            return false;
        }
        self.running = true;
        true
    }

    /// The running sweep is done: whether to run another.
    pub(super) fn finish(&mut self) -> bool {
        self.running = false;
        std::mem::take(&mut self.again)
    }
}

/// The sweep's moves, one per (account, Inbox): `(account, src, dest, uid)`
/// rows grouped into `(account, src, dest, uids)`, in a stable order.
pub(super) fn group_moves(
    rows: impl IntoIterator<Item = (u32, String, String, u32)>,
) -> Vec<(u32, String, String, Vec<u32>)> {
    let mut out: Vec<(u32, String, String, Vec<u32>)> = Vec::new();
    for (account_id, src, dest, uid) in rows {
        match out
            .iter_mut()
            .find(|(a, s, d, _)| *a == account_id && *s == src && *d == dest)
        {
            Some(group) => group.3.push(uid),
            None => out.push((account_id, src, dest, vec![uid])),
        }
    }
    out.sort_by(|a, b| (a.0, &a.1, &a.2).cmp(&(b.0, &b.1, &b.2)));
    out
}

/// What may ask for a sweep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Trigger {
    /// An account's folders are listed: its accounts have loaded.
    Folders(u32),
    /// A folder synced (by id): a sweep if it is an Inbox.
    Synced(u32, u32),
    /// A message's sender check, carrying an invitation, is being stored:
    /// a sweep if it sits in an Inbox (by path).
    Checked(u32, String),
}

/// The trigger `msg` is, if any.
pub(super) fn trigger_of(msg: &AppMsg) -> Option<Trigger> {
    match msg {
        AppMsg::SetFolders { account_id, .. } => Some(Trigger::Folders(*account_id)),
        AppMsg::FolderSynced {
            account_id,
            folder_id,
        } => Some(Trigger::Synced(*account_id, *folder_id)),
        AppMsg::SenderChecked {
            account_id,
            path,
            check,
            ..
        } if check.invite.is_some() => Some(Trigger::Checked(*account_id, path.clone())),
        _ => None,
    }
}

/// Reports a sweep's result when dropped, a panicking sweep included (as
/// nothing), so the gate always reopens.
pub(super) struct SweepDone<F: FnOnce(Vec<SweepItem>)> {
    pub(super) items: Vec<SweepItem>,
    report: Option<F>,
}

impl<F: FnOnce(Vec<SweepItem>)> SweepDone<F> {
    pub(super) fn new(report: F) -> Self {
        SweepDone {
            items: Vec::new(),
            report: Some(report),
        }
    }
}

impl<F: FnOnce(Vec<SweepItem>)> Drop for SweepDone<F> {
    fn drop(&mut self) {
        if let Some(report) = self.report.take() {
            report(std::mem::take(&mut self.items));
        }
    }
}

/// The app's side of the sweep.
#[derive(Debug, Default)]
pub(super) struct InviteSync {
    pub(super) gate: SweepGate,
    /// Message-IDs whose archiving was undone, newest last (invites.toml).
    pub(super) undone: Vec<String>,
    /// Message-IDs archived in this session, with when they were marked: a
    /// sweep that reads the cache before the move has landed skips them
    /// briefly; past that, a message still in the Inbox is retried.
    pub(super) archived: HashMap<String, i64>,
    /// Swept messages awaiting a worker's move result, by account, source
    /// folder and UID. The toast and list removal wait for confirmation.
    pending_archives: HashMap<(u32, String, u32), (String, Message)>,
    /// A sweep is due shortly (the triggers are gathered for a moment).
    due: bool,
    /// The accounts whose folders have been listed this session.
    loaded: HashSet<u32>,
}

impl InviteSync {
    pub(super) fn load() -> Self {
        InviteSync {
            undone: config::load_invite_undos(),
            ..Default::default()
        }
    }

    /// A sweep was asked for: whether to arm the short timer that runs it
    /// (false while one is armed already).
    pub(super) fn schedule(&mut self) -> bool {
        !std::mem::replace(&mut self.due, true)
    }

    /// The timer fired.
    pub(super) fn fired(&mut self) {
        self.due = false;
    }

    /// An account's folders were listed: whether that is the first time
    /// this session, which is when its accounts have loaded.
    pub(super) fn account_loaded(&mut self, account_id: u32) -> bool {
        self.loaded.insert(account_id)
    }

    /// An answered invitation, by Message-ID, was archived by its answer,
    /// `at` being when.
    pub(super) fn answer_archived(&mut self, message_id: &str, at: i64) {
        self.archived.insert(message_id.to_lowercase(), at);
    }

    pub(super) fn stage_move(&mut self, account_id: u32, path: String, dest: String, m: Message) {
        self.pending_archives
            .insert((account_id, path, m.uid), (dest, m));
    }

    pub(super) fn finish_move(
        &mut self,
        account_id: u32,
        path: &str,
        uids: &[u32],
        dest: &str,
        success: bool,
    ) -> Vec<Message> {
        let mut matched = Vec::new();
        for &uid in uids {
            let key = (account_id, path.to_string(), uid);
            if self
                .pending_archives
                .get(&key)
                .is_some_and(|(pending_dest, _)| pending_dest == dest)
            {
                let (_, m) = self.pending_archives.remove(&key).expect("checked above");
                if !success {
                    self.archived.remove(&m.message_id.to_lowercase());
                }
                matched.push(m);
            }
        }
        matched
    }

    pub(super) fn fail_account_moves(&mut self, account_id: u32) -> Vec<(String, u32)> {
        let keys: Vec<_> = self
            .pending_archives
            .keys()
            .filter(|(account, _, _)| *account == account_id)
            .cloned()
            .collect();
        for key in &keys {
            if let Some((_, m)) = self.pending_archives.remove(key) {
                self.archived.remove(&m.message_id.to_lowercase());
            }
        }
        keys.into_iter().map(|(_, path, uid)| (path, uid)).collect()
    }

    /// The Message-IDs a sweep must not archive: every undo, and every
    /// archive marked so recently that its move may still be on its way.
    pub(super) fn skip(&self, now: i64) -> HashSet<String> {
        self.undone
            .iter()
            .cloned()
            .chain(
                self.archived
                    .iter()
                    .filter(|(_, at)| now - **at <= ARCHIVE_PENDING_SECS)
                    .map(|(id, _)| id.clone()),
            )
            .collect()
    }

    /// The user moved these messages (by Message-ID) to an Inbox. Each one
    /// archived automatically this session is now undone, as by the toast's
    /// Undo, and never archived automatically again. Whether `undone` grew
    /// (and needs saving).
    pub(super) fn moved_back(&mut self, message_ids: &[String]) -> bool {
        let mut grew = false;
        for id in message_ids {
            let id = id.to_lowercase();
            if self.archived.remove(&id).is_none() {
                continue;
            }
            if !self.undone.iter().any(|u| u.eq_ignore_ascii_case(&id)) {
                self.undone.push(id);
                grew = true;
            }
        }
        grew
    }
}

impl AppModel {
    /// The five-minute clock, while the network is up. The other triggers
    /// come through [`Self::note_invite_trigger`].
    pub(super) fn start_invite_sweeps(&self, sender: &ComponentSender<Self>) {
        let s = sender.clone();
        gtk::glib::timeout_add_seconds_local(SWEEP_EVERY_SECS, move || {
            if crate::desktop::power::online() {
                s.input(AppMsg::InviteSweep);
            }
            gtk::glib::ControlFlow::Continue
        });
    }

    /// Called by the router for every message, before it is handled: the
    /// ones that ask for a sweep schedule one, a few seconds out so a burst
    /// of them runs one sweep.
    /// - An account's first folder list this session: its account has
    ///   loaded (start-up, or one added or reconnected).
    /// - An Inbox synced: the calendar may have caught up.
    /// - A sender check carrying an invitation, for a message in an Inbox.
    ///   This is when a new invitation reaches the cache: the check is
    ///   stored as it is reported (before or right after the event, on the
    ///   worker's thread), and the delay covers the "right after".
    ///   An invitation whose body is never fetched (not prefetched: a
    ///   metered connection, Save Data, past the prefetch limit) isn't in the
    ///   cache and isn't swept until it is opened.
    pub(super) fn note_invite_trigger(&mut self, msg: &AppMsg, sender: &ComponentSender<Self>) {
        let wanted = match trigger_of(msg) {
            Some(Trigger::Folders(account_id)) => self.invite_sync.account_loaded(account_id),
            Some(Trigger::Synced(account_id, folder_id)) => {
                self.folder_kind(account_id, folder_id) == Some(FolderKind::Inbox)
            }
            Some(Trigger::Checked(account_id, path)) => self
                .folder_by_path(account_id, &path)
                .is_some_and(|f| f.kind == FolderKind::Inbox),
            None => false,
        };
        if wanted && self.invite_sync.schedule() {
            let s = sender.clone();
            gtk::glib::timeout_add_seconds_local_once(SWEEP_GATHER_SECS, move || {
                s.input(AppMsg::InviteSweep)
            });
        }
    }

    /// The messages the router sends here (see `AppModel::route`).
    pub(super) fn on_invite_sync(&mut self, msg: AppMsg, sender: ComponentSender<Self>) {
        match msg {
            AppMsg::InviteSweep => {
                self.invite_sync.fired();
                self.start_invite_sweep(&sender);
            }
            AppMsg::InviteSweepDone(items) => {
                self.finish_invite_sweep(items, &sender);
                if self.invite_sync.gate.finish() {
                    sender.input(AppMsg::InviteSweep);
                }
            }
            AppMsg::UndoInviteArchive(messages) => self.undo_invite_archive(messages),
            _ => unreachable!("not routed to on_invite_sync"),
        }
    }

    /// Read the cache and the calendar on a thread of their own.
    fn start_invite_sweep(&mut self, sender: &ComponentSender<Self>) {
        // The demo's mail never reaches the cache, and its accounts have no
        // calendar.
        if self.config.is_empty() || !self.invite_sync.gate.try_start() {
            return;
        }
        let identities = self.identities_map();
        let accounts = self
            .config
            .iter()
            .enumerate()
            .map(|(i, cfg)| (i as u32 + 1, cfg))
            .filter(|(id, _)| self.workers.contains_key(id))
            .map(|(id, cfg)| {
                (
                    id,
                    SweepAccount {
                        address: cfg.email.trim().to_lowercase(),
                        identities: identities.get(&id).cloned().unwrap_or_default(),
                    },
                )
            })
            .collect();
        let now = crate::datefmt::now();
        let ctx = SweepContext {
            now,
            answered: self
                .invite_answers
                .iter()
                .map(|a| ((a.account, a.key.clone()), a.clone()))
                .collect(),
            skip: self.invite_sync.skip(now),
            accounts,
        };
        let s = sender.clone();
        std::thread::spawn(move || {
            // Reports even when something below panics, so the gate reopens.
            let mut done = SweepDone::new(move |items| s.input(AppMsg::InviteSweepDone(items)));
            let candidates = crate::cache::Cache::open_reader()
                .map(|c| c.inbox_invites_since(ctx.now - SWEEP_WINDOW))
                .unwrap_or_default();
            // Only ask EDS when something needs the calendar.
            let calendars = if candidates.is_empty() {
                Vec::new()
            } else {
                crate::calendar::calendar_infos().unwrap_or_default()
            };
            done.items = sweep(candidates, &ctx, &calendars, &crate::calendar::EdsStore);
        });
    }

    /// Archive what the sweep found, record the answers the calendar showed,
    /// and say so once for the whole batch, with Undo.
    ///
    /// The moves go straight to the workers, one per Inbox, and are not
    /// recorded in the Edit menu's history: the user didn't make them, and
    /// undoing them there would skip remembering that they were undone. The
    /// toast's Undo is the way back. Rows are dropped by (account, folder,
    /// uid) and the list redrawn from what is left, so no row of another
    /// folder that shares a UID is touched; a message open in the reader or a
    /// window of its own is left for a later sweep rather than pulled away.
    fn finish_invite_sweep(&mut self, items: Vec<SweepItem>, _sender: &ComponentSender<Self>) {
        let mut archived: Vec<Message> = Vec::new();
        let mut answered: Vec<SweepItem> = Vec::new();
        let mut moves: Vec<(u32, String, String, u32)> = Vec::new();
        let emails: Vec<&str> = self.config.iter().map(|c| c.email.trim()).collect();
        let now = crate::datefmt::now();
        for item in items {
            let account_id = item.message.account_id;
            // An account removed since the sweep ran renumbers the ones
            // after it: the id alone would now name another account's mail.
            if !still_that_account(account_id, &item.account_email, &emails) {
                continue;
            }
            // Still the Inbox, and still running.
            let Some(inbox) = self
                .folder_by_path(account_id, &item.path)
                .filter(|f| f.kind == FolderKind::Inbox)
                .map(|f| f.id)
            else {
                continue;
            };
            let Some(decision) = decide(
                &item.why,
                auto_archive_dest(
                    self.saved_account_config(account_id).map(|c| c.protocol),
                    &item.path,
                    self.folder_path_for(account_id, FolderKind::Archive),
                ),
            ) else {
                continue;
            };
            let m = self
                .message_cache
                .get(&(account_id, inbox))
                .and_then(|ms| ms.iter().find(|m| m.uid == item.message.uid).cloned())
                .unwrap_or_else(|| Message {
                    folder_id: inbox,
                    ..item.message.clone()
                });
            let open =
                self.current.as_ref().is_some_and(|c| {
                    (c.account_id, c.folder_id, c.uid) == (account_id, inbox, m.uid)
                }) || self.popouts.contains_key(&(account_id, m.id));
            // An answer being given now has archived it itself.
            if open
                || self
                    .invites_in_flight
                    .contains(account_id, &item.invite.key())
                || self.invite_archives.contains(account_id, &item.path, m.uid)
                || !self.workers.contains_key(&account_id)
                || self
                    .invite_sync
                    .undone
                    .iter()
                    .any(|id| id.eq_ignore_ascii_case(&m.message_id))
            {
                continue;
            }
            // A move is remembered so a sweep that reads the cache before it
            // lands doesn't move it twice, but only for a while: if it never
            // lands, a later sweep tries again.
            if decision.dest.is_some() {
                let message_id = m.message_id.to_lowercase();
                let recent = self
                    .invite_sync
                    .archived
                    .get(&message_id)
                    .is_some_and(|at| now - *at <= ARCHIVE_PENDING_SECS);
                if recent {
                    continue;
                }
                self.invite_sync.archived.insert(message_id, now);
            }
            // Only an answer is marked answered: a cancellation or an update
            // wasn't answered by anyone.
            if decision.mark_answered {
                self.send_to(
                    account_id,
                    MailRequest::SetAnswered {
                        path: item.path.clone(),
                        uid: m.uid,
                        message_id: Some(m.message_id.clone()),
                    },
                );
                answered.push(item.clone());
            }
            if let Some(dest) = decision.dest {
                moves.push((account_id, item.path.clone(), dest, m.uid));
                archived.push(m);
            }
        }
        if !moves.is_empty() {
            for ((account_id, path, dest, _), m) in moves.iter().zip(&archived) {
                self.invite_sync
                    .stage_move(*account_id, path.clone(), dest.clone(), m.clone());
            }
            for (account_id, path, dest, uids) in group_moves(moves) {
                if self.try_send_to(
                    account_id,
                    MailRequest::MoveMessages {
                        path: path.clone(),
                        uids: uids.clone(),
                        dest: dest.clone(),
                    },
                ) {
                    self.bulk_pending += 1;
                } else {
                    self.invite_sync
                        .finish_move(account_id, &path, &uids, &dest, false);
                    self.notice_error(i18n(
                        "Could not start archiving answered invitations. They remain in Inbox.",
                    ));
                }
            }
            self.update_busy_indicator();
        }
        self.record_swept_answers(answers_to_record(&answered, now));
    }

    /// A swept batch gets its success toast and Undo only after the worker
    /// confirms its move. A failed batch keeps its Inbox rows on screen.
    pub(super) fn finish_sweep_archive_result(
        &mut self,
        account_id: u32,
        path: &str,
        uids: &[u32],
        dest: &str,
        success: bool,
        sender: &ComponentSender<Self>,
    ) {
        let archived = self
            .invite_sync
            .finish_move(account_id, path, uids, dest, success);
        if archived.is_empty() {
            return;
        }
        if !success {
            self.notice_error(i18n(
                "Could not archive answered invitations. They remain in Inbox.",
            ));
            return;
        }
        self.drop_swept(&archived);
        let Some(text) = batch_notice(archived.len()) else {
            return;
        };
        let toast = adw::Toast::builder().title(text).build();
        toast.set_button_label(Some(&i18n("Undo")));
        let s = sender.clone();
        toast.connect_button_clicked(move |_| {
            s.input(AppMsg::UndoInviteArchive(archived.clone()));
        });
        self.show_toast(&toast);
    }

    /// Take archived Inbox rows out of what is held in memory, each by
    /// (account, folder, uid), and redraw a list that may show them.
    fn drop_swept(&mut self, archived: &[Message]) {
        let mut shown = false;
        for m in archived {
            let key = (m.account_id, m.folder_id);
            if let Some(list) = self.message_cache.get_mut(&key) {
                list.retain(|x| x.uid != m.uid);
            }
            if let Some(list) = self.unified_slices.get_mut(&key) {
                list.retain(|x| x.uid != m.uid);
            }
            if m.unread {
                if let Some(n) = self.folder_unread.get_mut(&key) {
                    *n = n.saturating_sub(1);
                }
            }
            shown |= self.unified
                || self
                    .selected
                    .as_ref()
                    .is_some_and(|s| (s.account_id, s.folder_id) == key);
        }
        let accounts: HashSet<u32> = archived.iter().map(|m| m.account_id).collect();
        for account_id in accounts {
            self.forget_threads(account_id);
        }
        if shown && self.tag_view.is_none() && self.smart_view.is_none() {
            self.refresh_list_display();
        }
        self.push_unread_counts();
    }

    /// Remember the answers the calendar showed, as if given here, so the
    /// readers say so and a later update is archived too (Settled 1).
    fn record_swept_answers(&mut self, answers: Vec<config::InviteAnswer>) {
        if answers.is_empty() {
            return;
        }
        for answer in answers {
            self.invite_answers.retain(|a| a.key != answer.key);
            self.invite_answers.push(answer);
        }
        config::save_invite_answers(&self.invite_answers);
        let map = self.invite_answers_map();
        self.message_view
            .emit(MessageViewInput::SetInviteAnswers(map.clone()));
        self.popouts_emit(|| MessageWindowInput::SetInviteAnswers(map.clone()));
    }

    /// The user moved messages (by Message-ID) to `dest`: if that is the
    /// account's Inbox, the ones archived automatically are undone
    /// ([`InviteSync::moved_back`]). Called for every move the user makes
    /// or undoes.
    pub(super) fn note_moved_to(&mut self, account_id: u32, dest: &str, message_ids: &[String]) {
        if self.inbox_of(account_id).is_some_and(|f| f.path == dest)
            && self.invite_sync.moved_back(message_ids)
        {
            config::save_invite_undos(&self.invite_sync.undone);
        }
    }

    /// Undo: find each message in its account's Archive by Message-ID and
    /// put it back in the Inbox, and remember never to archive it
    /// automatically again (Settled 7).
    fn undo_invite_archive(&mut self, messages: Vec<Message>) {
        let mut by_account: HashMap<u32, Vec<String>> = HashMap::new();
        for m in &messages {
            if m.message_id.is_empty() {
                continue;
            }
            by_account
                .entry(m.account_id)
                .or_default()
                .push(m.message_id.clone());
            let id = m.message_id.to_lowercase();
            let _ = self.invite_sync.archived.remove(&id);
            if !self
                .invite_sync
                .undone
                .iter()
                .any(|u| u.eq_ignore_ascii_case(&id))
            {
                self.invite_sync.undone.push(id);
            }
        }
        config::save_invite_undos(&self.invite_sync.undone);
        for (account_id, message_ids) in by_account {
            let (Some(archive), Some(inbox)) = (
                self.folder_path_for(account_id, FolderKind::Archive),
                self.inbox_of(account_id).map(|f| (f.path.clone(), f.id)),
            ) else {
                continue;
            };
            self.send_to(
                account_id,
                MailRequest::UndoMove {
                    path: archive,
                    dest: inbox.0,
                    dest_folder_id: inbox.1,
                    message_ids,
                },
            );
            self.bulk_pending += 1;
            self.update_busy_indicator();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::FakeStore;
    use crate::models::test_util::msg;

    const ME: &str = "me@example.org";
    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 24 * 3600;

    fn own_calendar() -> Vec<CalendarInfo> {
        vec![CalendarInfo {
            uid: "cal-own".to_string(),
            collection_backend: Some("google".to_string()),
            collection_identity: Some(ME.to_string()),
            calendar_id: Some(ME.to_string()),
            writable: true,
        }]
    }

    fn ctx() -> SweepContext {
        SweepContext {
            now: NOW,
            accounts: HashMap::from([(
                1,
                SweepAccount {
                    address: ME.to_string(),
                    identities: vec![ME.to_string(), "alias@example.org".to_string()],
                },
            )]),
            ..Default::default()
        }
    }

    fn email(uid: u32, message_id: &str, age_days: i64) -> Message {
        let mut m = msg(1, 0, uid);
        m.message_id = message_id.to_string();
        m.timestamp = NOW - age_days * DAY;
        m
    }

    #[test]
    fn sweep_archive_only_reports_confirmed_moves_and_retries_failures() {
        let mut sync = InviteSync::default();
        let message = email(7, "synthetic-38@example.invalid", 1);
        sync.answer_archived(&message.message_id, NOW);
        sync.stage_move(1, "INBOX".into(), "Archive".into(), message.clone());
        assert!(sync
            .finish_move(1, "Other", &[7], "Archive", true)
            .is_empty());
        assert_eq!(
            sync.finish_move(1, "INBOX", &[7], "Archive", false)
                .as_slice(),
            std::slice::from_ref(&message)
        );
        assert!(!sync.archived.contains_key(&message.message_id));
        sync.stage_move(1, "INBOX".into(), "Archive".into(), message.clone());
        assert_eq!(
            sync.finish_move(1, "INBOX", &[7], "Archive", true),
            [message]
        );
    }

    fn invite(method: &str, uid: &str) -> Invite {
        let mut invite =
            crate::mail::invite::parse(&event(uid, "DTSTART:20261005T080000Z", "", "NEEDS-ACTION"))
                .unwrap();
        invite.method = method.to_string();
        invite.summary = "Planning".to_string();
        invite
    }

    fn remember(c: &mut SweepContext, inv: &Invite) {
        let answer = config::InviteAnswer {
            account: 1,
            key: inv.key(),
            status: "ACCEPTED".into(),
            at: NOW,
            summary: inv.summary.clone(),
            sequence: Some(inv.sequence),
            start: Some(inv.start),
            end: Some(inv.end),
            all_day: Some(inv.all_day),
            source_message_id: String::new(),
            source_path: String::new(),
            source_uid: 0,
        };
        c.answered
            .insert((answer.account, answer.key.clone()), answer);
    }

    fn row(m: Message, inv: Invite) -> (String, Message, Invite) {
        ("INBOX".to_string(), m, inv)
    }

    fn event(uid: &str, start: &str, extra: &str, partstat: &str) -> String {
        format!(
            "BEGIN:VEVENT\r\nUID:{uid}\r\n{start}\r\n{extra}\
             ORGANIZER:mailto:boss@example.org\r\n\
             ATTENDEE;CN=Me;PARTSTAT={partstat}:mailto:{ME}\r\nEND:VEVENT\r\n"
        )
    }

    fn whys(items: &[SweepItem]) -> Vec<(u32, Why)> {
        items
            .iter()
            .map(|i| (i.message.uid, i.why.clone()))
            .collect()
    }

    #[test]
    fn cancel_is_archived() {
        let store = FakeStore::new();
        let mut called_off = invite("REQUEST", "b@example.org");
        called_off.cancelled = true;
        let items = sweep(
            vec![
                row(
                    email(1, "1@example.org", 1),
                    invite("CANCEL", "a@example.org"),
                ),
                row(email(2, "2@example.org", 2), called_off),
            ],
            &ctx(),
            &[],
            &store,
        );
        assert_eq!(whys(&items), [(1, Why::Cancelled), (2, Why::Cancelled)]);
        assert_eq!(items[0].path, "INBOX");
        assert!(store.calls().is_empty(), "a cancellation needs no calendar");
    }

    #[test]
    fn local_answer_does_not_hide_changed_times_without_a_sequence_bump() {
        let mut c = ctx();
        let original = event(
            "changed@example.org",
            "DTSTART:20261005T080000Z",
            "DTEND:20261005T090000Z\r\n",
            "NEEDS-ACTION",
        );
        let mut answered = crate::mail::invite::parse(&original).unwrap();
        answered.method = "REQUEST".into();
        remember(&mut c, &answered);
        assert_eq!(
            sweep(
                vec![row(email(1, "unchanged@example.org", 1), answered.clone())],
                &c,
                &[],
                &FakeStore::new()
            )
            .len(),
            1
        );
        let mut changed_kind = answered;
        changed_kind.all_day = true;
        assert!(sweep(
            vec![row(email(1, "all-day@example.org", 1), changed_kind)],
            &c,
            &[],
            &FakeStore::new()
        )
        .is_empty());
        for (old, new) in [
            ("DTSTART:20261005T080000Z", "DTSTART:20261005T083000Z"),
            ("DTEND:20261005T090000Z", "DTEND:20261005T100000Z"),
        ] {
            let mut updated = crate::mail::invite::parse(&original.replace(old, new)).unwrap();
            updated.method = "REQUEST".into();
            assert!(
                sweep(
                    vec![row(email(1, "changed@example.org", 1), updated)],
                    &c,
                    &[],
                    &FakeStore::new()
                )
                .is_empty(),
                "{old}"
            );
        }
    }

    #[test]
    fn legacy_local_answer_without_sequence_cannot_confirm_sequence_zero() {
        let inv = invite("REQUEST", "legacy@example.org");
        let base = "account = 1\nkey = 'legacy@example.org'\nstatus = 'ACCEPTED'\n";
        let times = format!(
            "start = {}\nend = {}\nall_day = false\n",
            inv.start, inv.end
        );
        // Missing sequence stays unknown, even if the other fields exist;
        // a known sequence without times is not a confirmed version either.
        for text in [
            base.to_string(),
            format!("{base}sequence = 0\n"),
            format!("{base}{times}"),
        ] {
            let legacy: config::InviteAnswer = toml::from_str(&text).unwrap();
            let mut c = ctx();
            c.answered
                .insert((legacy.account, legacy.key.clone()), legacy);
            assert!(
                sweep(
                    vec![row(email(1, "legacy@example.org", 1), inv.clone())],
                    &c,
                    &[],
                    &FakeStore::new()
                )
                .is_empty(),
                "{text}"
            );
        }
        let explicit: config::InviteAnswer =
            toml::from_str(&format!("{base}sequence = 0\n{times}")).unwrap();
        let mut c = ctx();
        c.answered
            .insert((explicit.account, explicit.key.clone()), explicit);
        assert_eq!(
            sweep(
                vec![row(email(1, "known@example.org", 1), inv)],
                &c,
                &[],
                &FakeStore::new()
            )
            .len(),
            1
        );
    }

    #[test]
    fn reschedule_after_an_older_answer_stays_in_inbox() {
        let mut c = ctx();
        remember(&mut c, &invite("REQUEST", "rescheduled@example.org"));
        let mut updated = invite("REQUEST", "rescheduled@example.org");
        updated.sequence = 2;
        assert!(sweep(
            vec![row(email(1, "new@example.org", 1), updated.clone())],
            &c,
            &[],
            &FakeStore::new()
        )
        .is_empty());
        remember(&mut c, &updated);
        assert_eq!(
            sweep(
                vec![row(email(1, "new@example.org", 1), updated)],
                &c,
                &[],
                &FakeStore::new()
            )
            .len(),
            1
        );
    }

    #[test]
    fn calendar_answer_for_old_times_or_sequence_does_not_archive_reschedule() {
        let original = event(
            "changed@example.org",
            "DTSTART:20261105T080000Z",
            "DTEND:20261105T090000Z\r\nSEQUENCE:1\r\n",
            "ACCEPTED",
        );
        let store = FakeStore::new().with_event("cal-own", &original);
        let mut unchanged = invite("REQUEST", "changed@example.org");
        unchanged.ics = original.clone();
        assert_eq!(
            sweep(
                vec![row(email(1, "same@example.org", 1), unchanged)],
                &ctx(),
                &own_calendar(),
                &store
            )
            .len(),
            1
        );
        for (old, new) in [
            ("SEQUENCE:1", "SEQUENCE:2"),
            ("DTSTART:20261105T080000Z", "DTSTART:20261105T083000Z"),
            ("DTEND:20261105T090000Z", "DTEND:20261105T100000Z"),
        ] {
            let mut inv = invite("REQUEST", "changed@example.org");
            inv.ics = original.replace(old, new);
            assert!(
                sweep(
                    vec![row(email(1, "changed@example.org", 1), inv)],
                    &ctx(),
                    &own_calendar(),
                    &store
                )
                .is_empty(),
                "{old}"
            );
        }
    }

    #[test]
    fn only_the_exact_answered_event_or_occurrence_is_archived() {
        let store = FakeStore::new();
        let mut c = ctx();
        remember(&mut c, &invite("REQUEST", "weekly@example.org"));
        let mut occurrence = invite("REQUEST", "once@example.org");
        occurrence.recurrence_id = "20261102T090000Z".to_string();
        remember(&mut c, &occurrence);
        let mut series_answered = invite("REQUEST", "weekly@example.org");
        series_answered.recurrence_id = "20261109T090000Z".to_string();
        let items = sweep(
            vec![
                row(
                    email(1, "1@example.org", 1),
                    invite("REQUEST", "weekly@example.org"),
                ),
                row(email(2, "2@example.org", 1), occurrence),
                row(email(3, "3@example.org", 1), series_answered),
                row(
                    email(4, "4@example.org", 1),
                    invite("REQUEST", "other@example.org"),
                ),
            ],
            &c,
            &[],
            &store,
        );
        assert_eq!(whys(&items), [(1, Why::Updated), (2, Why::Updated)]);
    }

    /// An answer given in one account says nothing about the same meeting in
    /// another account the user was invited to: that copy stays in its Inbox
    /// until it is answered itself. Both addresses are "the user", but only
    /// one of them replied.
    #[test]
    fn an_answer_in_one_account_does_not_archive_another() {
        let mut c = ctx();
        c.accounts.insert(
            2,
            SweepAccount {
                address: "other@example.org".to_string(),
                identities: vec!["other@example.org".to_string()],
            },
        );
        remember(&mut c, &invite("REQUEST", "shared@example.org"));
        let mut second = msg(2, 0, 8);
        second.message_id = "second@example.org".to_string();
        second.timestamp = NOW;
        let items = sweep(
            vec![(
                "INBOX".to_string(),
                second,
                invite("REQUEST", "shared@example.org"),
            )],
            &c,
            &own_calendar(),
            &FakeStore::new(),
        );
        assert!(items.is_empty(), "archived an unanswered copy: {items:?}");
    }

    #[test]
    fn answered_in_calendar_is_archived_and_recorded() {
        // A series answered in Calendar, and one occurrence of another
        // series declined there: the email names the occurrence in UTC, the
        // calendar keeps it in the series' zone.
        let store = FakeStore::new()
            .with_event(
                "cal-own",
                &event(
                    "series@example.org",
                    "DTSTART:20261005T080000Z",
                    "RRULE:FREQ=WEEKLY\r\n",
                    "ACCEPTED",
                ),
            )
            .with_event(
                "cal-own",
                &event(
                    "zoned@example.org",
                    "DTSTART;TZID=Europe/Paris:20261005T090000",
                    "RRULE:FREQ=WEEKLY\r\n",
                    "NEEDS-ACTION",
                ),
            )
            .with_event(
                "cal-own",
                &event(
                    "zoned@example.org",
                    "DTSTART;TZID=Europe/Paris:20261102T090000",
                    "RECURRENCE-ID;TZID=Europe/Paris:20261102T090000\r\n",
                    "DECLINED",
                ),
            );
        let mut occurrence = invite("REQUEST", "zoned@example.org");
        occurrence.recurrence_id = "20261102T080000Z".to_string();
        occurrence.ics = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n\
            UID:zoned@example.org\r\nRECURRENCE-ID:20261102T080000Z\r\n\
            DTSTART:20261102T080000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            .to_string();
        let items = sweep(
            vec![
                row(
                    email(1, "1@example.org", 3),
                    invite("REQUEST", "series@example.org"),
                ),
                row(email(2, "2@example.org", 3), occurrence),
            ],
            &ctx(),
            &own_calendar(),
            &store,
        );
        assert_eq!(
            whys(&items),
            [
                (1, Why::Answered("ACCEPTED".to_string())),
                (2, Why::Answered("DECLINED".to_string())),
            ]
        );
        assert!(store
            .gets()
            .iter()
            .any(|(_, uid, rid)| uid == "zoned@example.org"
                && rid.as_deref() == Some("20261102T090000")));
        assert!(store.modified().is_empty(), "the sweep never writes");

        let recorded = answers_to_record(&items, NOW);
        let keys: Vec<(&str, &str)> = recorded
            .iter()
            .map(|a| (a.key.as_str(), a.status.as_str()))
            .collect();
        assert_eq!(
            keys,
            [
                ("series@example.org", "ACCEPTED"),
                ("zoned@example.org#20261102T080000Z", "DECLINED"),
            ]
        );
        assert!(recorded
            .iter()
            .all(|a| a.at == NOW && a.summary == "Planning"));
    }

    #[test]
    fn unanswered_stays() {
        let store = FakeStore::new()
            .with_event(
                "cal-own",
                &event(
                    "open@example.org",
                    "DTSTART:20261105T080000Z",
                    "",
                    "NEEDS-ACTION",
                ),
            )
            .with_event(
                "cal-own",
                &event(
                    "guest@example.org",
                    "DTSTART:20261105T080000Z",
                    "",
                    "ACCEPTED",
                )
                .replace(ME, "someone@example.org"),
            )
            .with_event(
                "cal-own",
                &event(
                    "reply@example.org",
                    "DTSTART:20261105T080000Z",
                    "",
                    "ACCEPTED",
                ),
            )
            .failing_once(FakeOp::Get, "calendar unreachable");
        let rows = || {
            vec![
                row(
                    email(5, "5@example.org", 1),
                    invite("REQUEST", "broken@example.org"),
                ),
                row(
                    email(1, "1@example.org", 1),
                    invite("REQUEST", "open@example.org"),
                ),
                row(
                    email(2, "2@example.org", 1),
                    invite("REQUEST", "missing@example.org"),
                ),
                row(
                    email(3, "3@example.org", 1),
                    invite("REQUEST", "guest@example.org"),
                ),
                row(
                    email(4, "4@example.org", 1),
                    invite("REPLY", "reply@example.org"),
                ),
            ]
        };
        assert!(sweep(rows(), &ctx(), &own_calendar(), &store).is_empty());
        // Without a calendar of the account's own, only what Hylki recorded
        // counts.
        let store = FakeStore::new().with_event(
            "cal-own",
            &event(
                "open@example.org",
                "DTSTART:20261105T080000Z",
                "",
                "ACCEPTED",
            ),
        );
        let mut shared = own_calendar();
        shared[0].calendar_id = Some("team@example.org".to_string());
        assert!(sweep(rows(), &ctx(), &shared, &store).is_empty());
        assert!(store.gets().is_empty());
    }

    /// A calendar invited to one occurrence of a series holds only that
    /// instance, and a series read hands it back. Its answer is that
    /// occurrence's, not the series': an email about the whole series stays.
    #[test]
    fn a_lone_occurrence_is_not_the_series_answer() {
        let store = FakeStore::new().with_event(
            "cal-own",
            &event(
                "weekly@example.org",
                "DTSTART:20261110T150000Z",
                "RECURRENCE-ID:20261110T150000Z\r\n",
                "ACCEPTED",
            ),
        );
        let items = sweep(
            vec![row(
                email(1, "1@example.org", 1),
                invite("REQUEST", "weekly@example.org"),
            )],
            &ctx(),
            &own_calendar(),
            &store,
        );
        assert!(items.is_empty(), "series invitation archived: {items:?}");

        // An email about that very occurrence is answered by it.
        let mut occurrence = invite("REQUEST", "weekly@example.org");
        occurrence.recurrence_id = "20261110T150000Z".to_string();
        occurrence.ics = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n\
            UID:weekly@example.org\r\nRECURRENCE-ID:20261110T150000Z\r\n\
            DTSTART:20261110T150000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            .to_string();
        let items = sweep(
            vec![row(email(2, "2@example.org", 1), occurrence)],
            &ctx(),
            &own_calendar(),
            &store,
        );
        assert_eq!(whys(&items), [(2, Why::Answered("ACCEPTED".to_string()))]);
    }

    #[test]
    fn older_than_30_days_ignored() {
        let store = FakeStore::new();
        let items = sweep(
            vec![
                row(
                    email(1, "1@example.org", 31),
                    invite("CANCEL", "a@example.org"),
                ),
                row(
                    email(2, "2@example.org", 29),
                    invite("CANCEL", "b@example.org"),
                ),
            ],
            &ctx(),
            &[],
            &store,
        );
        assert_eq!(whys(&items), [(2, Why::Cancelled)]);
    }

    #[test]
    fn undone_message_not_rearchived_after_reload() {
        let store = FakeStore::new();
        // What InviteSync::load reads back from invites.toml after a restart
        // (the file's round trip is tested in config::remembered).
        let reloaded = InviteSync {
            undone: vec!["Undone@Example.org".to_string()],
            ..Default::default()
        };
        let mut c = ctx();
        c.skip = reloaded.undone.iter().cloned().collect();
        let items = sweep(
            vec![
                row(
                    email(1, "undone@example.org", 1),
                    invite("CANCEL", "a@example.org"),
                ),
                row(
                    email(2, "other@example.org", 1),
                    invite("CANCEL", "b@example.org"),
                ),
                // No Message-ID: an undo couldn't be remembered, so it is
                // never archived automatically.
                row(email(3, "", 1), invite("CANCEL", "c@example.org")),
                // An account that isn't running.
                {
                    let mut m = email(4, "4@example.org", 1);
                    m.account_id = 9;
                    row(m, invite("CANCEL", "d@example.org"))
                },
            ],
            &c,
            &[],
            &store,
        );
        assert_eq!(whys(&items), [(2, Why::Cancelled)]);
    }

    #[test]
    fn one_toast_per_batch_with_plural_text() {
        assert_eq!(batch_notice(0), None);
        assert_eq!(
            batch_notice(1).as_deref(),
            Some("Archived 1 answered invitation")
        );
        assert_eq!(
            batch_notice(3).as_deref(),
            Some("Archived 3 answered invitations")
        );
    }

    #[test]
    fn sweep_does_not_overlap() {
        let mut gate = SweepGate::default();
        assert!(gate.try_start());
        assert!(!gate.try_start(), "a second sweep waits for the first");
        assert!(!gate.try_start());
        assert!(gate.finish(), "the sweep asked for meanwhile runs once");
        assert!(gate.try_start());
        assert!(!gate.finish(), "nothing asked for meanwhile");
        assert!(gate.try_start());
    }

    #[test]
    fn swept_moves_are_one_batch_per_folder() {
        let row = |a: u32, src: &str, uid: u32| (a, src.to_string(), "Archive".to_string(), uid);
        assert_eq!(
            group_moves([
                row(2, "INBOX", 5),
                row(1, "INBOX", 9),
                row(1, "INBOX", 3),
                row(2, "INBOX", 4)
            ]),
            [
                (1, "INBOX".to_string(), "Archive".to_string(), vec![9, 3]),
                (2, "INBOX".to_string(), "Archive".to_string(), vec![5, 4]),
            ]
        );
    }

    /// The sweep isn't something the user did: its moves stay out of the
    /// Edit menu's history (nothing pushed, redo kept), so the toast's Undo,
    /// which remembers the Message-IDs, is the only way back. The archiving
    /// goes by (account, folder, uid), never through the list's id-only
    /// removal or the reader's advance.
    #[test]
    fn the_sweep_leaves_the_edit_history_alone() {
        let source = include_str!("invite_sync.rs");
        let glue = &source[source.find("    fn finish_invite_sweep").unwrap()
            ..source.find("    fn record_swept_answers").unwrap()];
        for call in [
            "move_to(",
            "move_to_path(",
            "apply_bulk_move(",
            "push_undo",
            "archive_answered(",
            "discard_message",
            "discard_moved(",
            "MessageListInput::Remove",
        ] {
            assert!(!glue.contains(call), "the sweep calls {call}");
        }
        assert!(glue.contains("MailRequest::MoveMessages"));
    }

    /// An answer's archive is the sweep's kind of move: out of the Edit
    /// menu's history, so Ctrl+Z can't put it back for the sweep to archive
    /// again, and remembered so a sweep reading the cache before the move
    /// lands doesn't move it twice. Moving it back to the Inbox by hand
    /// (a drag, or undoing any move) is remembered like the toast's Undo.
    #[test]
    fn the_answer_archive_leaves_the_edit_history_alone() {
        let source = include_str!("invites.rs");
        let glue = &source[source.find("    pub(super) fn archive_answered").unwrap()
            ..source.find("    fn email_invite_answer").unwrap()];
        for call in ["move_to(", "move_to_path(", "apply_bulk_move(", "push_undo"] {
            assert!(!glue.contains(call), "archive_answered calls {call}");
        }
        // Without whitespace, so rustfmt's line breaks don't matter.
        let flat: String = glue.split_whitespace().collect();
        for call in [
            "MailRequest::MoveMessages",
            "auto_archive_dest(",
            "invite_sync.answer_archived(",
        ] {
            assert!(flat.contains(call), "archive_answered lacks {call}");
        }
        let undo = include_str!("undo.rs");
        let record = &undo[undo.find("    pub(super) fn push_undo_move_as").unwrap()..];
        let record = &record[..record.find("\n    }\n").unwrap()];
        assert!(
            record.contains("note_moved_to("),
            "a user's move isn't seen"
        );
        let apply = &undo[undo.find("    fn apply_undo_step").unwrap()..];
        let apply = &apply[..apply.find("UndoStep::Flag").unwrap_or(apply.len())];
        assert!(
            apply.contains("note_moved_to("),
            "an undone move isn't seen"
        );
        let glue = include_str!("invite_sync.rs");
        let finish = &glue[glue.find("    fn finish_invite_sweep").unwrap()
            ..glue.find("    fn drop_swept").unwrap()];
        assert!(finish.contains("auto_archive_dest("));
        // Keyed as the answer path keys it: the account, then the meeting.
        let flat: String = finish.split_whitespace().collect();
        assert!(flat.contains(".invites_in_flight.contains(account_id,&item.invite.key())"));
    }

    /// Only an account with an Archive of its own is archived to, and never
    /// POP3 (a move there deletes on the server) or On This Computer.
    #[test]
    fn archive_only_where_there_is_an_archive_and_never_pop3() {
        use crate::config::Protocol;
        let archive = || Some("Archive".to_string());
        for protocol in [Protocol::Imap, Protocol::Jmap, Protocol::Graph] {
            assert_eq!(
                auto_archive_dest(Some(protocol), "INBOX", archive()).as_deref(),
                Some("Archive"),
                "{protocol:?}"
            );
        }
        for protocol in [Protocol::Pop3, Protocol::Local] {
            assert_eq!(
                auto_archive_dest(Some(protocol), "INBOX", archive()),
                None,
                "{protocol:?}"
            );
        }
        assert_eq!(auto_archive_dest(Some(Protocol::Imap), "INBOX", None), None);
        assert_eq!(
            auto_archive_dest(Some(Protocol::Imap), "INBOX", Some("INBOX".to_string())),
            None
        );
        assert_eq!(auto_archive_dest(None, "INBOX", archive()), None);
    }

    /// A sweep that found an answer records and marks it even when the
    /// account has nowhere to archive to (POP3, On This Computer, or an
    /// Archive that is the Inbox). Only the move is impossible there: the
    /// answer still belongs in the record and on the message.
    #[test]
    fn an_answer_without_an_archive_is_still_marked_and_recorded() {
        assert_eq!(
            decide(&Why::Answered("ACCEPTED".to_string()), None),
            Some(SweepDecision {
                mark_answered: true,
                dest: None
            })
        );
        assert_eq!(
            decide(
                &Why::Answered("DECLINED".to_string()),
                Some("Archive".to_string())
            ),
            Some(SweepDecision {
                mark_answered: true,
                dest: Some("Archive".to_string())
            })
        );
        assert_eq!(decide(&Why::Cancelled, None), None);
        assert_eq!(decide(&Why::Updated, None), None);
        assert_eq!(
            decide(&Why::Cancelled, Some("Archive".to_string())),
            Some(SweepDecision {
                mark_answered: false,
                dest: Some("Archive".to_string())
            })
        );
    }

    /// The sweep only reads. A read-only connection runs no migrations and
    /// no cleanup writes on every sweep, and cannot fail with SQLITE_BUSY
    /// against a worker's commits.
    #[test]
    fn the_sweep_reads_the_cache_without_migrating_it() {
        let source = include_str!("invite_sync.rs");
        let sweep = &source[source.find("    fn start_invite_sweep").unwrap()
            ..source.find("    fn finish_invite_sweep").unwrap()];
        assert!(sweep.contains("Cache::open_reader()"), "the sweep writes");
        assert!(!sweep.contains("Cache::open()"), "the sweep migrates");
    }

    /// Account ids are positions in the config, renumbered when an account
    /// is removed. A sweep gathered before that must not act on the id it
    /// captured: it would move another account's mail.
    #[test]
    fn a_sweep_result_is_dropped_when_its_account_was_removed() {
        let accounts = ["me@example.org", "other@example.org"];
        assert!(still_that_account(1, "ME@Example.org", &accounts));
        assert!(still_that_account(2, "other@example.org", &accounts));
        // "me" was removed, so "other" is id 1 now, not the captured 2.
        assert!(!still_that_account(2, "other@example.org", &accounts[1..]));
        assert!(!still_that_account(1, "gone@example.org", &accounts));
    }

    /// Each item carries the account it was gathered for, so finishing can
    /// check that id before touching its mail.
    #[test]
    fn a_swept_item_names_the_account_it_was_gathered_for() {
        let items = sweep(
            vec![row(
                email(1, "1@example.org", 1),
                invite("CANCEL", "a@example.org"),
            )],
            &ctx(),
            &[],
            &FakeStore::new(),
        );
        assert_eq!(items[0].account_email, ME);
    }

    /// Moving a message is not confirmed before the sweep remembers it, so
    /// a move that failed (offline, a refused request) must be retried
    /// later rather than skipped for the rest of the session.
    #[test]
    fn a_pending_archive_is_retried_once_it_is_stale() {
        let mut sync = InviteSync::default();
        sync.answer_archived("Moved@Example.org", NOW);
        assert!(sync.skip(NOW).contains("moved@example.org"));
        assert!(!sync
            .skip(NOW + ARCHIVE_PENDING_SECS + 1)
            .contains("moved@example.org"));
    }

    /// An invitation archived by an answer or a sweep and then moved back
    /// to the Inbox by the user is never archived automatically again; any
    /// other message moved there is none of this list's business.
    #[test]
    fn a_message_moved_back_is_remembered_as_undone() {
        let mut sync = InviteSync::default();
        sync.answer_archived("Answered@Example.org", NOW);
        assert!(sync.archived.contains_key("answered@example.org"));
        assert!(!sync.moved_back(&["other@example.org".to_string()]));
        assert!(sync.undone.is_empty());
        assert!(sync.moved_back(&["answered@example.org".to_string()]));
        assert_eq!(sync.undone, ["answered@example.org"]);
        assert!(sync.archived.is_empty());
        // Archived and moved back once more: remembered once.
        sync.answer_archived("answered@example.org", NOW);
        assert!(!sync.moved_back(&["ANSWERED@example.org".to_string()]));
        assert_eq!(sync.undone, ["answered@example.org"]);

        let mut c = ctx();
        c.skip = sync.undone.iter().cloned().collect();
        remember(&mut c, &invite("REQUEST", "a@example.org"));
        let items = sweep(
            vec![row(
                email(1, "Answered@example.org", 1),
                invite("REQUEST", "a@example.org"),
            )],
            &c,
            &[],
            &FakeStore::new(),
        );
        assert!(items.is_empty(), "re-archived: {items:?}");
    }

    #[test]
    fn a_panicking_sweep_reopens_the_gate() {
        let (tx, rx) = std::sync::mpsc::channel();
        let joined = std::thread::spawn(move || {
            let _done = SweepDone::new(move |items| tx.send(items.len()).unwrap());
            panic!("calendar read blew up");
        })
        .join();
        assert!(joined.is_err());
        assert_eq!(rx.try_recv(), Ok(0));

        let (tx, rx) = std::sync::mpsc::channel();
        {
            let mut done =
                SweepDone::new(move |items: Vec<SweepItem>| tx.send(items.len()).unwrap());
            done.items.push(SweepItem {
                path: "INBOX".to_string(),
                message: email(1, "1@example.org", 1),
                invite: invite("CANCEL", "a@example.org"),
                why: Why::Cancelled,
                account_email: ME.to_string(),
            });
        }
        assert_eq!(rx.try_recv(), Ok(1));
    }

    /// Start-up sweeps once an account's folders are listed (accounts
    /// loaded); a burst of triggers runs one sweep.
    #[test]
    fn triggers_are_gathered_and_start_up_waits_for_accounts() {
        let mut sync = InviteSync::default();
        assert!(sync.account_loaded(1));
        assert!(!sync.account_loaded(1));
        assert!(sync.account_loaded(2));
        assert!(sync.schedule());
        assert!(!sync.schedule());
        sync.fired();
        assert!(sync.schedule());
    }

    /// An Inbox sync, and a sender check carrying an invitation (stored in
    /// the cache as it is reported), ask for a sweep; a check without one
    /// doesn't.
    #[test]
    fn sync_and_invitation_checks_ask_for_a_sweep() {
        assert_eq!(
            trigger_of(&AppMsg::FolderSynced {
                account_id: 1,
                folder_id: 4
            }),
            Some(Trigger::Synced(1, 4))
        );
        let checked = |invite: Option<Invite>| AppMsg::SenderChecked {
            account_id: 2,
            path: "INBOX".to_string(),
            message_id: 7,
            check: Box::new(crate::models::SenderCheck {
                invite: invite.map(Box::new),
                ..Default::default()
            }),
        };
        assert_eq!(
            trigger_of(&checked(Some(invite("REQUEST", "a@example.org")))),
            Some(Trigger::Checked(2, "INBOX".to_string()))
        );
        assert_eq!(trigger_of(&checked(None)), None);
        assert_eq!(
            trigger_of(&AppMsg::SetFolders {
                account_id: 3,
                folders: Vec::new()
            }),
            Some(Trigger::Folders(3))
        );
        assert_eq!(trigger_of(&AppMsg::InviteSweep), None);
    }

    use crate::calendar::FakeOp;
}
