//! The notification cards: pushing, dismissing and collapsing them, and the
//! connectivity card.

use std::time::Instant;

use super::*;

/// How long a connectivity error stays "already heard": the same failure
/// still there after this is spoken again, once.
const REANNOUNCE_AFTER: Duration = Duration::from_secs(10 * 60);

/// At most this many distinct connectivity texts are remembered.
const ANNOUNCED_CAP: usize = 16;

/// The connectivity errors recently spoken to a screen reader, per account,
/// oldest first.
///
/// An account's success forgets only that account's errors, so its next
/// outage is news while another account still failing stays quiet.
#[derive(Debug, Default)]
pub(super) struct ConnectivityAnnouncer {
    heard: Vec<(u32, String, Instant)>,
}

impl ConnectivityAnnouncer {
    /// The priority to announce error `text` at, or `None` to stay quiet:
    /// other errors interrupt (`High`); a connectivity error is spoken at
    /// `Medium`, and only when new or its text changed.
    ///
    /// `connectivity` is the account a connection error came from.
    pub(super) fn priority(
        &mut self,
        text: &str,
        connectivity: Option<u32>,
        now: Instant,
    ) -> Option<gtk::AccessibleAnnouncementPriority> {
        let Some(account) = connectivity else {
            return Some(gtk::AccessibleAnnouncementPriority::High);
        };
        if let Some(pos) = self
            .heard
            .iter()
            .position(|(a, t, _)| *a == account && t == text)
        {
            let (_, _, at) = self.heard.remove(pos);
            if now.saturating_duration_since(at) < REANNOUNCE_AFTER {
                // Keep the time it was spoken, so a host failing for hours
                // is re-spoken once per REANNOUNCE_AFTER, never per retry.
                self.heard.push((account, text.to_owned(), at));
                return None;
            }
        }
        if self.heard.len() >= ANNOUNCED_CAP {
            self.heard.remove(0);
        }
        self.heard.push((account, text.to_owned(), now));
        Some(gtk::AccessibleAnnouncementPriority::Medium)
    }

    /// Connectivity cards were cleared for `account`'s mail arriving, or
    /// with `None` for the whole network coming back. Mail arrives from
    /// the cache on every folder load and auto-fetch, server down or not,
    /// so only the network coming back is a recovery; an account's own is
    /// [`recovered`](Self::recovered), on `ServerReached`.
    pub(super) fn cards_cleared(&mut self, account: Option<u32>) {
        if account.is_none() {
            self.recovered(None);
        }
    }

    /// `account`'s server answered, or with `None` the whole network came
    /// back: its next connection error is a new outage, spoken again.
    pub(super) fn recovered(&mut self, account: Option<u32>) {
        match account {
            Some(account) => self.heard.retain(|(a, _, _)| *a != account),
            None => self.heard.clear(),
        }
    }
}

impl NotificationCenter {
    pub(super) fn on_push(
        &mut self,
        text: String,
        error: bool,
        connectivity: Option<u32>,
        sender: &ComponentSender<Self>,
    ) {
        self.transient_text = text.clone();
        self.transient_error = error;
        self.transient_visible = true;
        self.epoch = self.epoch.wrapping_add(1);

        if error {
            // A screen reader hears an error even while focus stays in the
            // mail; passing notices are left to the visible bar. A retried
            // connectivity error is spoken once, and without interrupting.
            let priority = self.announced.priority(&text, connectivity, Instant::now());
            if let (Some(priority), Some(l)) = (priority, &self.layout) {
                l.root.announce(&text, priority);
            }
            // Keep at most one connectivity error card per account.
            if connectivity.is_some() {
                self.remove_connectivity_cards(connectivity);
            }
            let id = self.next_id;
            self.next_id += 1;
            self.ids.insert(0, id);
            self.cards.guard().push_front(Notification {
                id,
                text,
                connectivity,
            });
            let _ = sender.output(NotifyOutput::CountChanged(self.ids.len()));
        }

        // Auto-collapse the transient bar after a few seconds, unless a
        // newer message (or the expanded panel) supersedes it.
        let epoch = self.epoch;
        let sender = sender.clone();
        glib::timeout_add_local_once(Duration::from_secs(TRANSIENT_SECS), move || {
            sender.input(NotifyInput::CollapseTransient(epoch));
        });
    }

    pub(super) fn on_clear_connectivity(
        &mut self,
        account: Option<u32>,
        sender: &ComponentSender<Self>,
    ) {
        self.announced.cards_cleared(account);
        let before = self.ids.len();
        self.remove_connectivity_cards(account);
        if self.ids.len() != before {
            if self.ids.is_empty() {
                self.panel_open = false;
            }
            let _ = sender.output(NotifyOutput::CountChanged(self.ids.len()));
        }
    }

    pub(super) fn on_collapse_transient(&mut self, epoch: u32) {
        if epoch == self.epoch {
            self.transient_visible = false;
        }
    }

    pub(super) fn on_dismiss(&mut self, id: u32, sender: &ComponentSender<Self>) {
        if let Some(pos) = self.ids.iter().position(|x| *x == id) {
            self.ids.remove(pos);
            self.cards.guard().remove(pos);
            if self.ids.is_empty() {
                self.panel_open = false;
            }
            let _ = sender.output(NotifyOutput::CountChanged(self.ids.len()));
        }
    }

    pub(super) fn on_clear_all(&mut self, sender: &ComponentSender<Self>) {
        self.cards.guard().clear();
        self.ids.clear();
        self.announced.recovered(None);
        self.panel_open = false;
        self.transient_visible = false;
        let _ = sender.output(NotifyOutput::CountChanged(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::AccessibleAnnouncementPriority as P;

    const WORK: Option<u32> = Some(1);
    const HOME: Option<u32> = Some(2);

    #[test]
    fn other_errors_always_interrupt() {
        let mut a = ConnectivityAnnouncer::default();
        let now = Instant::now();
        assert_eq!(a.priority("Work: disk full", None, now), Some(P::High));
        assert_eq!(a.priority("Work: disk full", None, now), Some(P::High));
    }

    #[test]
    fn a_retried_connectivity_error_is_spoken_once_at_medium() {
        let mut a = ConnectivityAnnouncer::default();
        let now = Instant::now();
        let text = "Work: connection refused";
        assert_eq!(a.priority(text, WORK, now), Some(P::Medium));
        for s in 1..20 {
            let later = now + Duration::from_secs(s * 30);
            assert_eq!(a.priority(text, WORK, later), None);
        }
    }

    #[test]
    fn a_changed_text_or_another_account_is_news() {
        let mut a = ConnectivityAnnouncer::default();
        let now = Instant::now();
        assert_eq!(
            a.priority("Work: connection refused", WORK, now),
            Some(P::Medium)
        );
        assert_eq!(a.priority("Home: timed out", HOME, now), Some(P::Medium));
        assert_eq!(
            a.priority("Work: TLS handshake failed", WORK, now),
            Some(P::Medium)
        );
        // Two accounts retrying in turn do not re-announce each other.
        assert_eq!(a.priority("Work: connection refused", WORK, now), None);
        assert_eq!(a.priority("Home: timed out", HOME, now), None);
    }

    #[test]
    fn a_lasting_failure_is_respoken_after_the_quiet_period() {
        let mut a = ConnectivityAnnouncer::default();
        let now = Instant::now();
        let text = "Work: connection refused";
        assert_eq!(a.priority(text, WORK, now), Some(P::Medium));
        assert_eq!(a.priority(text, WORK, now + REANNOUNCE_AFTER / 2), None);
        assert_eq!(
            a.priority(text, WORK, now + REANNOUNCE_AFTER),
            Some(P::Medium)
        );
        assert_eq!(a.priority(text, WORK, now + REANNOUNCE_AFTER * 3 / 2), None);
    }

    #[test]
    fn fail_recover_fail_again_is_announced_again() {
        let mut a = ConnectivityAnnouncer::default();
        let now = Instant::now();
        let text = "Work: connection refused";
        assert_eq!(a.priority(text, WORK, now), Some(P::Medium));
        // The account syncs fine, then the same host fails again a minute
        // later: a new outage, well inside the quiet period.
        a.recovered(WORK);
        let again = now + Duration::from_secs(60);
        assert_eq!(a.priority(text, WORK, again), Some(P::Medium));
        assert_eq!(
            a.priority(text, WORK, again + Duration::from_secs(30)),
            None
        );
    }

    #[test]
    fn mail_served_from_the_cache_is_no_recovery() {
        let mut a = ConnectivityAnnouncer::default();
        let now = Instant::now();
        let text = "Work: connection refused";
        assert_eq!(a.priority(text, WORK, now), Some(P::Medium));
        // Each auto-fetch: the cached list arrives (clearing Work's card),
        // then the server fails again. Quiet until the cooldown is over.
        for s in 1..10 {
            a.cards_cleared(WORK);
            let later = now + Duration::from_secs(s * 60);
            assert_eq!(a.priority(text, WORK, later), None);
        }
        // The network itself coming back is a recovery.
        a.cards_cleared(None);
        assert_eq!(
            a.priority(text, WORK, now + Duration::from_secs(600)),
            Some(P::Medium)
        );
    }

    #[test]
    fn one_account_recovering_keeps_another_quiet() {
        let mut a = ConnectivityAnnouncer::default();
        let now = Instant::now();
        assert_eq!(
            a.priority("Work: connection refused", WORK, now),
            Some(P::Medium)
        );
        assert_eq!(a.priority("Home: timed out", HOME, now), Some(P::Medium));
        // Home keeps syncing fine while Work keeps failing.
        for s in 1..10 {
            a.recovered(HOME);
            let later = now + Duration::from_secs(s * 30);
            assert_eq!(a.priority("Work: connection refused", WORK, later), None);
        }
    }

    #[test]
    fn the_network_coming_back_forgets_every_account() {
        let mut a = ConnectivityAnnouncer::default();
        let now = Instant::now();
        assert_eq!(a.priority("Work: down", WORK, now), Some(P::Medium));
        assert_eq!(a.priority("Home: down", HOME, now), Some(P::Medium));
        a.recovered(None);
        assert_eq!(a.priority("Work: down", WORK, now), Some(P::Medium));
        assert_eq!(a.priority("Home: down", HOME, now), Some(P::Medium));
    }

    #[test]
    fn the_cap_forgets_the_oldest_text() {
        let mut a = ConnectivityAnnouncer::default();
        let now = Instant::now();
        assert_eq!(a.priority("Work: down", WORK, now), Some(P::Medium));
        for i in 0..ANNOUNCED_CAP as u32 {
            let acct = Some(100 + i);
            assert_eq!(
                a.priority(&format!("Acct{i}: down"), acct, now),
                Some(P::Medium)
            );
        }
        // The oldest text was evicted to make room, so it is news again.
        assert_eq!(a.priority("Work: down", WORK, now), Some(P::Medium));
        assert!(a.heard.len() <= ANNOUNCED_CAP);
    }
}
