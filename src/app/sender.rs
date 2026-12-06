//! Which account a message goes out through (#94).
//!
//! A composer, a message waiting out its Undo Send delay and a mail merge
//! hold an account id, which is only a place in the account list. Remove
//! an account above it, or reorder the list, and the same number names
//! another account: Send would go out through that one's server, as that
//! one. Each keeps who the account was (an [`AccountRef`]) beside the
//! place, and asks here before anything leaves.

use relm4::prelude::*;

use crate::config::{AccountConfig, AccountRef};
use crate::ui::compose::ComposeInput;
use crate::worker::OutgoingMessage;

use super::model::AppModel;

/// Where the account a message was written from is now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Sender {
    /// Still at the place the message names.
    Here,
    /// Still configured, at this other place: the message goes from there.
    Moved(u32),
    /// No longer configured, or not certainly this one: nothing may go.
    Gone,
}

/// The account at `place`, as `owners` (place, who) knew it when they were
/// taken, against `config` now.
pub(super) fn sender_now(
    owners: &[(u32, AccountRef)],
    place: u32,
    config: &[AccountConfig],
) -> Sender {
    match owners.iter().find(|(p, _)| *p == place) {
        Some((_, who)) => where_now(who, place, config),
        None => Sender::Gone,
    }
}

/// Where `who`, last known at `place`, is in `config` now.
pub(super) fn where_now(who: &AccountRef, place: u32, config: &[AccountConfig]) -> Sender {
    if who.still_at(config, place) {
        Sender::Here
    } else {
        who.place_in(config).map_or(Sender::Gone, Sender::Moved)
    }
}

/// Point `out` at the account at `to`: its sender and, when it names the
/// same account, the draft it replaces.
pub(super) fn rekey(out: &mut OutgoingMessage, to: u32) {
    let from = out.from_account_id;
    out.from_account_id = to;
    if let Some(origin) = out.draft_origin.as_mut() {
        if origin.account_id == from {
            origin.account_id = to;
        }
    }
}

impl AppModel {
    /// Note who the accounts a composer opens with are (#94).
    pub(super) fn note_compose_owners(&self, id: u32, places: impl IntoIterator<Item = u32>) {
        let owners = super::popout::popout_owners(self.effective_config(), places);
        self.compose_owners.borrow_mut().insert(id, owners);
    }

    /// Check a message from composer `from` against who its account was
    /// when the composer opened (#94). Its account moved: it is pointed
    /// at the account's new place. Gone, or a composer this cannot vouch
    /// for: false, and nothing may go out with it.
    pub(super) fn sender_checked(&self, from: u32, out: &mut OutgoingMessage) -> bool {
        let owners = self.compose_owners.borrow();
        let held = owners.get(&from).map(Vec::as_slice).unwrap_or_default();
        match sender_now(held, out.from_account_id, self.effective_config()) {
            Sender::Here => true,
            Sender::Moved(to) => {
                tracing::info!(
                    "composer {from}: its account moved from {} to {to} in the list; sending from there",
                    out.from_account_id
                );
                rekey(out, to);
                true
            }
            Sender::Gone => {
                tracing::warn!(
                    "composer {from}: account {} is no longer the one it was written from; nothing sent or saved",
                    out.from_account_id
                );
                false
            }
        }
    }

    /// A message from composer `from` was refused, its account gone: the
    /// composer says why, and keeps it. One that `closing` (it closes once
    /// it has handed a message over) stays open instead: its Close, which
    /// follows, is let go (see `on_compose_host`).
    pub(super) fn refuse_composer(&mut self, from: u32, closing: bool) {
        if closing {
            self.refused_composers.insert(from);
        }
        if let Some(c) = self.compose_controller(from) {
            c.emit(ComposeInput::FromGone);
        }
    }

    /// The account list changed (#94): tell each open composer which of
    /// the accounts it holds are gone, so it says so, and refuses to send
    /// or save from them, before anything is handed over. An account that
    /// only moved needs nothing: what it sends is pointed there.
    pub(super) fn recheck_composer_accounts(&self) {
        let config = self.effective_config();
        let owners = self.compose_owners.borrow();
        for (id, controller) in self.open_composers() {
            let Some(held) = owners.get(&id) else {
                continue;
            };
            let gone: Vec<u32> = held
                .iter()
                .filter(|(place, _)| sender_now(held, *place, config) == Sender::Gone)
                .map(|(place, _)| *place)
                .collect();
            if !gone.is_empty() {
                controller.emit(ComposeInput::AccountsGone(gone));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;

    fn account(id: &str, email: &str) -> AccountConfig {
        AccountConfig {
            id: id.into(),
            email: email.into(),
            ..config::blank_account()
        }
    }

    fn owners(list: &[AccountConfig]) -> Vec<(u32, AccountRef)> {
        (1..=list.len() as u32)
            .filter_map(|p| Some((p, AccountRef::at(list, p)?)))
            .collect()
    }

    fn three() -> Vec<AccountConfig> {
        vec![
            account("id-a", "a@example.org"),
            account("id-b", "b@example.org"),
            account("id-c", "c@example.org"),
        ]
    }

    /// The hazard: a composer opened on B (account id 2); A is removed, and
    /// 2 now names C. Its Send must go from B, now at 1, never from C.
    #[test]
    fn a_removed_account_above_moves_the_sender_not_the_identity() {
        let mut list = three();
        let held = owners(&list);
        list.remove(0);
        assert_eq!(AccountRef::at(&list, 2).unwrap().email, "c@example.org");
        assert_eq!(sender_now(&held, 2, &list), Sender::Moved(1));
        assert_eq!(sender_now(&held, 3, &list), Sender::Moved(2));
    }

    /// The account written from is removed: nothing may go, from anyone.
    #[test]
    fn a_removed_sender_is_gone() {
        let mut list = three();
        let held = owners(&list);
        list.remove(1);
        assert_eq!(sender_now(&held, 2, &list), Sender::Gone);
        assert_eq!(sender_now(&held, 1, &list), Sender::Here);
        list.clear();
        assert_eq!(sender_now(&held, 1, &list), Sender::Gone);
    }

    #[test]
    fn a_reordered_list_follows_the_account() {
        let mut list = three();
        let held = owners(&list);
        list.swap(0, 2);
        assert_eq!(sender_now(&held, 1, &list), Sender::Moved(3));
        assert_eq!(sender_now(&held, 2, &list), Sender::Here);
    }

    /// A place the holder never knew is no account to send from.
    #[test]
    fn an_unknown_place_is_gone() {
        let list = three();
        let held = owners(&list[..2]);
        assert_eq!(sender_now(&held, 3, &list), Sender::Gone);
        assert_eq!(sender_now(&[], 1, &list), Sender::Gone);
    }

    /// Accounts saved without an id go by a unique address: two on one
    /// address are no certain sender.
    #[test]
    fn an_account_without_an_id_needs_a_unique_address() {
        let mut list = vec![account("", "a@example.org"), account("", "b@example.org")];
        let held = owners(&list);
        list.remove(0);
        assert_eq!(sender_now(&held, 2, &list), Sender::Moved(1));
        list.push(account("", "b@example.org"));
        assert_eq!(sender_now(&held, 2, &list), Sender::Gone);
    }

    #[test]
    fn rekeying_moves_the_draft_it_replaces_along() {
        let mut out = super::super::send::machine_message(
            2,
            None,
            "x@example.org".into(),
            "s".into(),
            "b".into(),
            String::new(),
        );
        out.draft_origin = Some(crate::models::DraftOrigin {
            account_id: 2,
            folder_id: 7,
            path: "Drafts".into(),
            uid: 9,
        });
        rekey(&mut out, 1);
        assert_eq!(out.from_account_id, 1);
        assert_eq!(out.draft_origin.as_ref().unwrap().account_id, 1);
    }
}
