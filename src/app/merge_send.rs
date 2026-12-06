//! Sending a Mail Merge (#447). The messages go to the worker one at a
//! time, each once the one before it is done and, with a rate set in the
//! dialog, once its wait is over: a provider that limits how fast mail goes
//! out is never sent more than that, and Stop has something left to stop.
//! A toast counts them off while they go.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use relm4::prelude::*;

use crate::config::AccountConfig;
use crate::i18n::{i18n, i18n_f, ni18n_f};
use crate::ui::compose::ComposePrefill;
use crate::worker::{MailRequest, OutgoingMessage};

use super::model::AppModel;
use super::msg::AppMsg;
use super::prefill::unsent_prefill;

pub(super) struct MergeRun {
    id: u64,
    account_id: u32,
    /// The account as it was at Send: quitting parks what is left with it.
    account: AccountConfig,
    sent_path: Option<String>,
    waiting: VecDeque<OutgoingMessage>,
    total: u32,
    sent: u32,
    failed: u32,
    stopped: bool,
    /// The ticket of the message the worker has now.
    in_flight: Option<u64>,
    /// That message, kept should its worker stop before answering (#684).
    in_flight_message: Option<OutgoingMessage>,
    /// That message while its copy is written to the Outbox (#678), before
    /// it goes to the worker.
    writing: Option<OutgoingMessage>,
    interval: Option<Duration>,
    /// When the last message went to the worker, to wait from.
    last: Option<Instant>,
    /// A wait is running; its end sends the next message.
    waiting_out: bool,
    toast: adw::Toast,
}

/// The merges under way, shared with the quit paths.
pub(super) type MergeRuns = Rc<RefCell<Vec<MergeRun>>>;

/// Recheck the original sender after a timed wait or an asynchronous Outbox
/// write. Keep the current and queued messages intact if that sender is gone.
fn reconcile_merge_sender(
    account_id: &mut u32,
    account: &AccountConfig,
    current: Option<&mut OutgoingMessage>,
    waiting: &mut VecDeque<OutgoingMessage>,
    config: &[AccountConfig],
) -> super::sender::Sender {
    let who = crate::config::AccountRef::of(account);
    let found = super::sender::where_now(&who, *account_id, config);
    if let super::sender::Sender::Moved(to) = found {
        if let Some(message) = current {
            super::sender::rekey(message, to);
        }
        for message in waiting {
            super::sender::rekey(message, to);
        }
        *account_id = to;
    }
    found
}

/// A refused handoff returns the current row first, then every row that had
/// not reached the worker. Nothing is dropped from the queue silently.
fn take_unsent_merge(
    current: Option<OutgoingMessage>,
    waiting: &mut VecDeque<OutgoingMessage>,
) -> Vec<OutgoingMessage> {
    current.into_iter().chain(waiting.drain(..)).collect()
}

/// An unsent row reopens as the message it was written, with its original
/// From shown; the user must choose an available account before Send.
fn blocked_merge_prefill(mut message: OutgoingMessage, account: &AccountConfig) -> ComposePrefill {
    message.outbox_origin = None;
    let mut prefill = unsent_prefill(message, &account.email);
    prefill.from_gone = true;
    prefill
}

impl MergeRun {
    fn progress_title(&self) -> String {
        let done = self.sent + self.failed;
        if done == 0 {
            return ni18n_f(
                "Sending {n} message…",
                "Sending {n} messages…",
                self.total,
                &[("n", &self.total.to_string())],
            );
        }
        ni18n_f(
            "Sent {n} of {total} message",
            "Sent {n} of {total} messages",
            self.total,
            &[("n", &done.to_string()), ("total", &self.total.to_string())],
        )
    }

    fn result_title(&self) -> String {
        if self.sent == self.total {
            return ni18n_f(
                "Sent {n} message",
                "Sent {n} messages",
                self.total,
                &[("n", &self.total.to_string())],
            );
        }
        // Each one that failed has said why already, and waits in the
        // Outbox, a refused one included.
        ni18n_f(
            "Sent {n} of {total} message",
            "Sent {n} of {total} messages",
            self.total,
            &[
                ("n", &self.sent.to_string()),
                ("total", &self.total.to_string()),
            ],
        )
    }

    fn finished(&self) -> bool {
        self.in_flight.is_none() && (self.stopped || self.waiting.is_empty())
    }
}

/// Quitting: what a merge has not handed to its worker yet goes in the
/// Outbox, each at the time the rate would have sent it, so the next launch
/// carries on rather than sending the rest at once.
pub(super) fn park_waiting(runs: &MergeRuns) {
    let Ok(runs) = runs.try_borrow() else { return };
    if runs.iter().all(|r| r.stopped || r.waiting.is_empty()) {
        return;
    }
    let cache = match crate::cache::Cache::open() {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("could not open the cache to keep a mail merge at quit: {e}");
            return;
        }
    };
    let now = crate::datefmt::now();
    for run in runs.iter().filter(|r| !r.stopped) {
        let step = run.interval.map_or(0, |d| d.as_secs_f64().ceil() as i64);
        let mut kept = 0;
        for (i, message) in run.waiting.iter().enumerate() {
            let at = now + step * (i as i64 + 1);
            if crate::worker::park_for_next_launch(
                &cache,
                run.account_id,
                &run.account,
                message,
                run.sent_path.as_deref(),
                at,
            ) {
                kept += 1;
            }
        }
        tracing::info!(
            "quit during a mail merge: {kept} of {} messages kept in the Outbox",
            run.waiting.len()
        );
    }
}

/// The merge messages `account_id`'s worker had when it panicked (#684),
/// kept in the Outbox; their tickets, for the merge to count as failed.
pub(super) fn keep_stopped(
    runs: &MergeRuns,
    cache: &crate::cache::Cache,
    account_id: u32,
) -> Vec<u64> {
    runs.borrow()
        .iter()
        .filter(|r| r.account_id == account_id)
        .filter_map(|r| {
            let message = r.in_flight_message.as_ref()?;
            crate::worker::keep_after_stop(
                cache,
                r.account_id,
                &r.account,
                message,
                r.sent_path.as_deref(),
            );
            r.in_flight
        })
        .collect()
}

impl AppModel {
    /// A merge from a composer: its addresses remembered, its toast up, and
    /// the first message on its way.
    pub(super) fn send_merged(
        &mut self,
        messages: Vec<OutgoingMessage>,
        interval: Option<Duration>,
        sender: &ComponentSender<Self>,
    ) {
        let Some((account_id, from_alias)) = messages
            .first()
            .map(|m| (m.from_account_id, m.from_alias.clone()))
        else {
            return;
        };
        let recipients: Vec<(String, String)> = messages
            .iter()
            .flat_map(|m| [&m.to, &m.cc, &m.bcc])
            .flat_map(|f| crate::worker::parse_recipients(f))
            .collect();
        if let Some(c) = self.cache.as_ref() {
            c.record_addresses(&recipients);
        }
        crate::contacts::note_sent_names(&recipients);
        let Some(account) = account_id
            .checked_sub(1)
            .and_then(|i| self.effective_config().get(i as usize).cloned())
        else {
            return;
        };
        self.send_ticket += 1;
        let id = self.send_ticket;
        let total = messages.len() as u32;
        tracing::info!(
            "mail merge: {total} messages from account {account_id}, one every {:?}",
            interval.unwrap_or_default()
        );
        let toast = adw::Toast::builder()
            .priority(adw::ToastPriority::High)
            .timeout(0)
            .button_label(i18n("Stop"))
            .build();
        let s = sender.clone();
        toast.connect_button_clicked(move |_| s.input(AppMsg::StopMerge(id)));
        let run = MergeRun {
            id,
            account_id,
            account,
            sent_path: self.sent_copy_path_as(account_id, from_alias.as_deref()),
            waiting: messages.into(),
            total,
            sent: 0,
            failed: 0,
            stopped: false,
            in_flight: None,
            in_flight_message: None,
            writing: None,
            interval,
            last: None,
            waiting_out: false,
            toast: toast.clone(),
        };
        toast.set_title(&run.progress_title());
        self.merges.borrow_mut().push(run);
        self.show_toast(&toast);
        self.next_merged(id, sender);
    }

    /// The next message of merge `id` to its worker, if the one before it
    /// is done and the rate allows it now; otherwise a wait, whose end
    /// comes back here.
    pub(super) fn next_merged(&mut self, id: u64, sender: &ComponentSender<Self>) {
        let mut runs = self.merges.borrow_mut();
        let Some(run) = runs.iter_mut().find(|r| r.id == id) else {
            return;
        };
        if run.in_flight.is_some() || run.waiting_out || run.stopped || run.waiting.is_empty() {
            return;
        }
        let wait = match (run.interval, run.last) {
            (Some(d), Some(last)) => d.saturating_sub(last.elapsed()),
            _ => Duration::ZERO,
        };
        if !wait.is_zero() {
            run.waiting_out = true;
            let s = sender.clone();
            gtk::glib::timeout_add_local_once(wait, move || s.input(AppMsg::MergeTick(id)));
            return;
        }
        // The account list may have changed since the last one went (#94):
        // the rest go from the account the merge was written from, at its
        // place now, or from no one.
        let owner = reconcile_merge_sender(
            &mut run.account_id,
            &run.account,
            None,
            &mut run.waiting,
            self.effective_config(),
        );
        if let super::sender::Sender::Moved(to) = owner {
            tracing::info!("mail merge {id}: its account moved to {to} in the list");
        }
        let gone = owner == super::sender::Sender::Gone;
        if gone || !self.workers.contains_key(&run.account_id) {
            // Nothing has reached a worker. Reopen every pending row instead
            // of silently dropping the rest of the merge (#94).
            drop(runs);
            self.recover_merge(id, sender);
            return;
        }
        let Some(message) = run.waiting.pop_front() else {
            return;
        };
        self.send_ticket += 1;
        let ticket = self.send_ticket;
        run.in_flight = Some(ticket);
        run.writing = Some(message.clone());
        run.last = Some(Instant::now());
        let (account_id, account, sent_path) =
            (run.account_id, run.account.clone(), run.sent_path.clone());
        drop(runs);
        self.journal_send(
            ticket,
            account_id,
            &account,
            &message,
            sent_path.as_deref(),
            sender,
        );
    }

    /// The copy of a merge's message is in the Outbox, or could not be
    /// written. Recheck the original owner before any worker sees it: the
    /// account list may have changed during that asynchronous write.
    /// False only when no merge has this ticket.
    pub(super) fn merge_journaled(
        &mut self,
        ticket: u64,
        journal_id: Option<u32>,
        sender: &ComponentSender<Self>,
    ) -> bool {
        let (run_id, account_id, owner) = {
            let mut runs = self.merges.borrow_mut();
            let Some(run) = runs.iter_mut().find(|r| r.in_flight == Some(ticket)) else {
                return false;
            };
            if run.writing.is_none() {
                return false;
            }
            let owner = reconcile_merge_sender(
                &mut run.account_id,
                &run.account,
                run.writing.as_mut(),
                &mut run.waiting,
                self.effective_config(),
            );
            (run.id, run.account_id, owner)
        };
        if owner == super::sender::Sender::Gone || !self.workers.contains_key(&account_id) {
            self.drop_journal(journal_id);
            self.recover_merge(run_id, sender);
            return true;
        }
        let (message, sent_path) = {
            let runs = self.merges.borrow();
            let Some(run) = runs.iter().find(|r| r.id == run_id) else {
                return true;
            };
            let Some(mut message) = run.writing.clone() else {
                return true;
            };
            message.outbox_origin = journal_id;
            (message, run.sent_path.clone())
        };
        if !self.try_send_to(
            account_id,
            MailRequest::Send {
                message: Box::new(message.clone()),
                sent_path,
                ticket,
            },
        ) {
            self.drop_journal(journal_id);
            self.recover_merge(run_id, sender);
            return true;
        }
        // Only an accepted worker handoff may make the journaled row
        // retryable. The position move and approval are one durable update;
        // a failed approval leaves the row blocked for manual recovery.
        if let Some(id) = journal_id {
            self.approve_journal(id, account_id);
        }
        if let Some(run) = self.merges.borrow_mut().iter_mut().find(|r| r.id == run_id) {
            run.writing = None;
            run.in_flight_message = Some(message);
        }
        true
    }

    /// The account cannot be confirmed (or its worker is gone). Every row
    /// that has not reached a worker returns to an editor, with its original
    /// From visible but blocked until the user chooses an account (#94).
    fn recover_merge(&mut self, id: u64, sender: &ComponentSender<Self>) {
        let Some(mut run) = ({
            let mut runs = self.merges.borrow_mut();
            runs.iter().position(|r| r.id == id).map(|i| runs.remove(i))
        }) else {
            return;
        };
        run.toast.dismiss();
        let messages = take_unsent_merge(run.writing.take(), &mut run.waiting);
        let count = messages.len();
        let account_id = run
            .account_id
            .min(self.effective_config().len() as u32)
            .max(1);
        for message in messages {
            let prefill = blocked_merge_prefill(message, &run.account);
            self.open_compose(account_id, prefill, sender);
        }
        tracing::warn!("mail merge {id}: {count} unsent messages reopened in blocked composers");
        self.notice_error(i18n_f(
            "Mail Merge stopped: {n} unsent messages reopened. Choose a From account in each composer before sending.",
            &[("n", &count.to_string())],
        ));
    }

    /// A merge's wait is over.
    pub(super) fn on_merge_tick(&mut self, id: u64, sender: &ComponentSender<Self>) {
        if let Some(run) = self.merges.borrow_mut().iter_mut().find(|r| r.id == id) {
            run.waiting_out = false;
        }
        self.next_merged(id, sender);
    }

    /// Stop on a merge's toast: nothing more goes. The message the worker
    /// has already is past stopping, and is counted when it is done.
    pub(super) fn stop_merge(&mut self, id: u64, sender: &ComponentSender<Self>) {
        let finished = {
            let mut runs = self.merges.borrow_mut();
            let Some(run) = runs.iter_mut().find(|r| r.id == id) else {
                return;
            };
            run.stopped = true;
            run.finished()
        };
        if finished {
            self.end_merge(id, sender);
        }
    }

    /// The worker is done with a message; true if it was a merge's.
    pub(super) fn merged_done(
        &mut self,
        ticket: u64,
        sent: bool,
        sender: &ComponentSender<Self>,
    ) -> bool {
        let (id, finished) = {
            let mut runs = self.merges.borrow_mut();
            let Some(run) = runs.iter_mut().find(|r| r.in_flight == Some(ticket)) else {
                return false;
            };
            run.in_flight = None;
            if let Some(id) = run.in_flight_message.take().and_then(|m| m.outbox_origin) {
                crate::worker::send_journal::release(id);
            }
            if sent {
                run.sent += 1;
            } else {
                run.failed += 1;
            }
            run.toast.set_title(&run.progress_title());
            (run.id, run.finished())
        };
        if finished {
            self.end_merge(id, sender);
        } else {
            self.next_merged(id, sender);
        }
        true
    }

    /// A merge is over: its toast gives way to one with the count, and the
    /// way to the Outbox if some of them are waiting there.
    fn end_merge(&mut self, id: u64, sender: &ComponentSender<Self>) {
        let run = {
            let mut runs = self.merges.borrow_mut();
            let Some(i) = runs.iter().position(|r| r.id == id) else {
                return;
            };
            runs.remove(i)
        };
        tracing::info!(
            "mail merge: {} of {} sent, {} failed{}",
            run.sent,
            run.total,
            run.failed,
            if run.stopped { ", stopped" } else { "" }
        );
        run.toast.dismiss();
        let toast = adw::Toast::new(&run.result_title());
        if run.failed > 0 {
            toast.set_button_label(Some(&i18n("Show Outbox")));
            let s = sender.clone();
            toast.connect_button_clicked(move |_| s.input(AppMsg::ShowOutbox));
        }
        self.show_toast(&toast);
    }
}

#[cfg(test)]
mod owner_tests {
    use super::*;
    use crate::app::sender::Sender;
    use crate::config;

    fn account(id: &str, email: &str) -> AccountConfig {
        AccountConfig {
            id: id.into(),
            email: email.into(),
            ..config::blank_account()
        }
    }

    fn message(account_id: u32, subject: &str) -> OutgoingMessage {
        super::super::send::machine_message(
            account_id,
            None,
            "recipient@example.org".into(),
            subject.into(),
            "body".into(),
            String::new(),
        )
    }

    #[test]
    fn journal_handoff_follows_the_original_owner_after_an_account_is_removed_above_it() {
        let original = [
            account("a", "a@x"),
            account("b", "b@x"),
            account("c", "c@x"),
        ];
        let mut current = original.to_vec();
        current.remove(0);
        let mut account_id = 2;
        let mut writing = message(2, "current");
        writing.draft_origin = Some(crate::models::DraftOrigin {
            account_id: 2,
            folder_id: 7,
            path: "Drafts".into(),
            uid: 8,
        });
        let mut waiting = VecDeque::from([message(2, "remaining")]);

        assert_eq!(
            reconcile_merge_sender(
                &mut account_id,
                &original[1],
                Some(&mut writing),
                &mut waiting,
                &current
            ),
            Sender::Moved(1)
        );
        assert_eq!(account_id, 1);
        assert_eq!(writing.from_account_id, 1);
        assert_eq!(writing.draft_origin.as_ref().unwrap().account_id, 1);
        assert_eq!(waiting.front().unwrap().from_account_id, 1);
        assert_eq!(writing.subject, "current");
        assert_eq!(waiting.front().unwrap().subject, "remaining");
    }

    #[test]
    fn journal_handoff_keeps_the_current_and_remaining_messages_when_owner_is_gone() {
        let original = [
            account("a", "a@x"),
            account("b", "b@x"),
            account("c", "c@x"),
        ];
        let current = [original[0].clone(), original[2].clone()];
        let mut account_id = 2;
        let mut writing = message(2, "current");
        let mut waiting = VecDeque::from([message(2, "remaining")]);

        assert_eq!(
            reconcile_merge_sender(
                &mut account_id,
                &original[1],
                Some(&mut writing),
                &mut waiting,
                &current
            ),
            Sender::Gone
        );
        assert_eq!(account_id, 2);
        assert_eq!(writing.subject, "current");
        assert_eq!(waiting.front().unwrap().subject, "remaining");
        assert_eq!(writing.from_account_id, 2);
        assert_eq!(waiting.front().unwrap().from_account_id, 2);
    }

    #[test]
    fn refused_handoff_reopens_every_unsent_row_with_its_original_from_blocked() {
        let original = account("b", "b@example.org");
        let mut current = message(2, "current");
        current.body = "first personalized body".into();
        let mut waiting = VecDeque::from([message(2, "second"), message(2, "third")]);

        let rescued = take_unsent_merge(Some(current), &mut waiting);
        assert!(waiting.is_empty());
        assert_eq!(rescued.len(), 3);
        assert_eq!(
            rescued
                .iter()
                .map(|m| m.subject.as_str())
                .collect::<Vec<_>>(),
            ["current", "second", "third"]
        );
        let prefills: Vec<_> = rescued
            .into_iter()
            .map(|m| blocked_merge_prefill(m, &original))
            .collect();
        assert!(prefills.iter().all(|p| p.from_gone));
        assert!(prefills.iter().all(|p| p.from_address == "b@example.org"));
        assert_eq!(prefills[0].subject, "current");
        assert!(prefills[0].body_html.contains("first personalized body"));
        assert_eq!(prefills[2].subject, "third");
    }
}
