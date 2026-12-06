//! Expunging only the messages the user acted on (#72).
//!
//! A plain `EXPUNGE` removes every message in the mailbox that carries
//! `\Deleted`, including ones another client or device only flagged and did
//! not mean to purge yet. So:
//!
//! - with UIDPLUS (RFC 4315) we send `UID EXPUNGE <our set>`, which touches
//!   nothing else;
//! - without it, we follow RFC 4315 §2.1: find the other `\Deleted`
//!   messages, clear their flag, `EXPUNGE`, then put the flag back. The user
//!   sees the same result as with UIDPLUS (their mail is gone at once), and
//!   nobody else's flagged mail is purged.
//!
//! The narrowed path errs on the side of keeping mail: the other flags are
//! cleared and restored in chunks (#78); if any chunk cannot be cleared we do
//! not expunge at all, every chunk we touched is flagged again, and if a
//! restore fails those messages simply stop being marked `\Deleted` (visible
//! again, never lost).
//! One window remains, as RFC 4315 notes: a message another client flags
//! between our SEARCH and our EXPUNGE is purged with ours. Only UIDPLUS
//! closes it.

use std::collections::HashSet;

use async_imap::error::Error;
use async_imap::types::Fetch;
use futures::TryStreamExt;

use crate::worker::imap::wire::{
    expunge_all, expunge_uids, has_capability, search_uids, store_uids, uid_set,
};
use crate::worker::imap::ImapSession;

/// What expunging needs from a session with a mailbox selected read-write,
/// so the rules can be tested against a fake mailbox.
pub(super) trait ExpungeSession {
    /// Whether the server lists UIDPLUS; `None` when it would not say.
    async fn offers_uidplus(&mut self) -> Option<bool>;
    /// `UID STORE <set> +FLAGS (\Deleted)`, or `-FLAGS` when `add` is false.
    async fn store_deleted(&mut self, set: &str, add: bool) -> Result<(), Error>;
    /// `UID EXPUNGE <set>`.
    async fn uid_expunge(&mut self, set: &str) -> Result<(), Error>;
    /// A plain `EXPUNGE`.
    async fn expunge(&mut self) -> Result<(), Error>;
    /// The UIDs flagged `\Deleted` that are not in `set`.
    async fn deleted_outside(&mut self, set: &str) -> Result<HashSet<u32>, Error>;
}

impl ExpungeSession for ImapSession {
    async fn offers_uidplus(&mut self) -> Option<bool> {
        has_capability(self, "UIDPLUS").await
    }

    async fn store_deleted(&mut self, set: &str, add: bool) -> Result<(), Error> {
        let op = if add { "+FLAGS" } else { "-FLAGS" };
        let _: Vec<Fetch> = store_uids(self, set, format!("{op} (\\Deleted)"))
            .await?
            .try_collect()
            .await?;
        Ok(())
    }

    async fn uid_expunge(&mut self, set: &str) -> Result<(), Error> {
        // A server without UIDPLUS answers `BAD`, which surfaces while
        // draining the response stream rather than from the call itself.
        let _: Vec<u32> = expunge_uids(self, set).await?.try_collect().await?;
        Ok(())
    }

    async fn expunge(&mut self) -> Result<(), Error> {
        let _: Vec<u32> = expunge_all(self).await?.try_collect().await?;
        Ok(())
    }

    async fn deleted_outside(&mut self, set: &str) -> Result<HashSet<u32>, Error> {
        // The server evaluates the set, so `1:*` and ranges need no parsing.
        search_uids(self, format!("DELETED NOT UID {set}")).await
    }
}

/// Flag a UID set `\Deleted` and expunge exactly that set.
pub(super) async fn flag_deleted_and_expunge<S: ExpungeSession>(
    session: &mut S,
    set: &str,
) -> Result<(), Error> {
    session.store_deleted(set, true).await?;
    expunge_set(session, set).await
}

/// Expunge the messages of `set` already flagged `\Deleted`, and no others.
pub(super) async fn expunge_set<S: ExpungeSession>(
    session: &mut S,
    set: &str,
) -> Result<(), Error> {
    let uidplus = session.offers_uidplus().await;
    // Try UID EXPUNGE unless the server said it lacks UIDPLUS: a server that
    // would not list its capabilities may still have it.
    if uidplus != Some(false) {
        match session.uid_expunge(set).await {
            Ok(()) => return Ok(()),
            Err(e) => tracing::debug!(
                target: "hylki::imap",
                "UID EXPUNGE refused ({e}); narrowing a plain EXPUNGE to our messages",
            ),
        }
    }
    narrowed_expunge(session, set).await
}

/// Most UIDs one `UID STORE` of the other clients' flags names, as for the
/// other bulk STORE and MOVE commands (`mutate`, `gmail`): a large mailbox
/// with scattered `\Deleted` mail would otherwise build one command line
/// longer than the server accepts, and every erase there would fail (#78).
const STORE_CHUNK: usize = 300;

/// RFC 4315 §2.1: hide the other `\Deleted` messages from a plain EXPUNGE.
///
/// The others are cleared chunk by chunk. At the first chunk the server
/// refuses we stop and do not expunge: the rest still carry `\Deleted`, and
/// a purge would take them. Whatever happened, every chunk we tried to clear
/// is flagged again, the refused one included (a server may have applied
/// part of it), and a failed restore does not stop the next one. Every UID
/// here carried `\Deleted` before we touched it, so restoring is always
/// safe.
async fn narrowed_expunge<S: ExpungeSession>(session: &mut S, set: &str) -> Result<(), Error> {
    let mut others: Vec<u32> = session.deleted_outside(set).await?.into_iter().collect();
    if others.is_empty() {
        return session.expunge().await;
    }
    others.sort_unstable();
    let chunks: Vec<String> = others.chunks(STORE_CHUNK).map(uid_set).collect();

    let mut attempted = 0;
    let mut cleared: Result<(), Error> = Ok(());
    for chunk in &chunks {
        attempted += 1;
        if let Err(e) = session.store_deleted(chunk, false).await {
            cleared = Err(e);
            break;
        }
    }

    let expunged = match cleared {
        Ok(()) => session.expunge().await,
        Err(e) => {
            tracing::warn!(
                target: "hylki::imap",
                "could not clear \\Deleted on other clients' mail ({e}); not expunging",
            );
            Err(e)
        }
    };
    let when = if expunged.is_ok() {
        "after expunging"
    } else {
        "after a failed erase"
    };

    let mut restored: Result<(), Error> = Ok(());
    for chunk in &chunks[..attempted] {
        if let Err(e) = session.store_deleted(chunk, true).await {
            tracing::warn!(
                target: "hylki::imap",
                "could not put \\Deleted back on {chunk} {when}: {e}",
            );
            if restored.is_ok() {
                restored = Err(e);
            }
        }
    }
    expunged.and(restored)
}

/// Delete one superseded draft. A STORE that fails (the draft already gone)
/// is not an error: the expunge that follows can only reach this UID.
pub(super) async fn discard_uid<S: ExpungeSession>(session: &mut S, uid: u32) -> Result<(), Error> {
    let set = uid.to_string();
    let _ = session.store_deleted(&set, true).await;
    expunge_set(session, &set).await
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::BTreeMap;

    /// A mailbox on a fake IMAP server: UID → `\Deleted`, with the command
    /// semantics of RFC 3501 and RFC 4315, and a log of what was sent.
    struct FakeServer {
        /// What CAPABILITY answers about UIDPLUS.
        advertised: Option<bool>,
        /// Whether `UID EXPUNGE` actually works (some servers lie).
        uidplus: bool,
        mailbox: BTreeMap<u32, bool>,
        sent: Vec<String>,
        fail_expunge: bool,
        fail_search: bool,
        /// Refuse the n-th `-FLAGS` STORE (0-based).
        fail_clear_at: Option<usize>,
        /// Apply the first half of the refused `-FLAGS` STORE anyway.
        partial_clear: bool,
        /// Refuse the n-th `+FLAGS` STORE of a restore (0-based).
        fail_restore_at: Option<usize>,
        clears: usize,
        restores: usize,
    }

    impl FakeServer {
        fn new(advertised: Option<bool>, uidplus: bool) -> Self {
            Self {
                advertised,
                uidplus,
                mailbox: BTreeMap::new(),
                sent: Vec::new(),
                fail_expunge: false,
                fail_search: false,
                fail_clear_at: None,
                partial_clear: false,
                fail_restore_at: None,
                clears: 0,
                restores: 0,
            }
        }

        /// Messages 1 to 5. Message 4 was flagged `\Deleted` by another
        /// client, which has not expunged it.
        fn with_other_client_flag(mut self) -> Self {
            for uid in 1..=5 {
                self.mailbox.insert(uid, uid == 4);
            }
            self
        }

        fn uids(&self, set: &str) -> Vec<u32> {
            let max = self.mailbox.keys().last().copied().unwrap_or(0);
            let n = |s: &str| if s == "*" { max } else { s.parse().unwrap() };
            set.split(',')
                .flat_map(|part| match part.split_once(':') {
                    Some((a, b)) => {
                        let (a, b) = (n(a), n(b));
                        a.min(b)..=a.max(b)
                    }
                    None => n(part)..=n(part),
                })
                .collect()
        }

        fn left(&self) -> Vec<u32> {
            self.mailbox.keys().copied().collect()
        }

        fn deleted(&self, uid: u32) -> bool {
            self.mailbox[&uid]
        }

        /// A large mailbox: UIDs 1 to `n`, every even one flagged
        /// `\Deleted` by another client, so the others form no ranges.
        fn scattered(mut self, n: u32) -> Self {
            for uid in 1..=n {
                self.mailbox.insert(uid, uid % 2 == 0);
            }
            self
        }

        fn stores(&self, op: char) -> Vec<&String> {
            let tail = format!(" {op}FLAGS (\\Deleted)");
            self.sent.iter().filter(|c| c.ends_with(&tail)).collect()
        }

        /// The UIDs a `UID STORE <set> ...` line names.
        fn named(&self, line: &str) -> Vec<u32> {
            let set = line.split(' ').nth(2).unwrap();
            self.uids(set)
        }
    }

    impl ExpungeSession for FakeServer {
        async fn offers_uidplus(&mut self) -> Option<bool> {
            self.advertised
        }

        async fn store_deleted(&mut self, set: &str, add: bool) -> Result<(), Error> {
            let op = if add { '+' } else { '-' };
            self.sent
                .push(format!("UID STORE {set} {op}FLAGS (\\Deleted)"));
            if !add {
                let n = self.clears;
                self.clears += 1;
                if self.fail_clear_at == Some(n) {
                    // Some servers apply part of a STORE before failing it.
                    if self.partial_clear {
                        let uids = self.uids(set);
                        for uid in &uids[..uids.len() / 2] {
                            if let Some(flag) = self.mailbox.get_mut(uid) {
                                *flag = false;
                            }
                        }
                    }
                    return Err(Error::No("STORE failed".into()));
                }
            } else if self.clears > 0 {
                // A `+FLAGS` once others were cleared is a restore.
                let n = self.restores;
                self.restores += 1;
                if self.fail_restore_at == Some(n) {
                    return Err(Error::No("STORE failed".into()));
                }
            }
            for uid in self.uids(set) {
                if let Some(flag) = self.mailbox.get_mut(&uid) {
                    *flag = add;
                }
            }
            Ok(())
        }

        async fn uid_expunge(&mut self, set: &str) -> Result<(), Error> {
            self.sent.push(format!("UID EXPUNGE {set}"));
            if !self.uidplus {
                return Err(Error::Bad("Unknown command".into()));
            }
            let ours: HashSet<u32> = self.uids(set).into_iter().collect();
            self.mailbox
                .retain(|uid, deleted| !(*deleted && ours.contains(uid)));
            Ok(())
        }

        async fn expunge(&mut self) -> Result<(), Error> {
            self.sent.push("EXPUNGE".into());
            if self.fail_expunge {
                return Err(Error::No("EXPUNGE failed".into()));
            }
            self.mailbox.retain(|_, deleted| !*deleted);
            Ok(())
        }

        async fn deleted_outside(&mut self, set: &str) -> Result<HashSet<u32>, Error> {
            self.sent.push(format!("UID SEARCH DELETED NOT UID {set}"));
            if self.fail_search {
                return Err(Error::No("SEARCH failed".into()));
            }
            let ours: HashSet<u32> = self.uids(set).into_iter().collect();
            Ok(self
                .mailbox
                .iter()
                .filter(|(uid, deleted)| **deleted && !ours.contains(uid))
                .map(|(uid, _)| *uid)
                .collect())
        }
    }

    #[tokio::test]
    async fn uidplus_expunges_only_our_uids() {
        let mut server = FakeServer::new(Some(true), true).with_other_client_flag();
        flag_deleted_and_expunge(&mut server, "2").await.unwrap();
        assert_eq!(server.left(), [1, 3, 4, 5]);
        assert!(
            server.deleted(4),
            "the other client's flag is left as it was"
        );
        assert!(!server.sent.contains(&"EXPUNGE".to_string()));
        assert_eq!(
            server.sent,
            ["UID STORE 2 +FLAGS (\\Deleted)", "UID EXPUNGE 2"]
        );
    }

    #[tokio::test]
    async fn without_uidplus_a_message_another_client_flagged_survives() {
        let mut server = FakeServer::new(Some(false), false).with_other_client_flag();
        flag_deleted_and_expunge(&mut server, "2:3").await.unwrap();
        assert_eq!(server.left(), [1, 4, 5]);
        assert!(
            server.deleted(4),
            "the other client's \\Deleted is put back"
        );
        assert_eq!(
            server.sent,
            [
                "UID STORE 2:3 +FLAGS (\\Deleted)",
                "UID SEARCH DELETED NOT UID 2:3",
                "UID STORE 4 -FLAGS (\\Deleted)",
                "EXPUNGE",
                "UID STORE 4 +FLAGS (\\Deleted)",
            ],
            "no UID EXPUNGE is tried on a server that said it lacks UIDPLUS",
        );
    }

    #[tokio::test]
    async fn unknown_capabilities_and_a_refused_uid_expunge_still_spare_others() {
        let mut server = FakeServer::new(None, false).with_other_client_flag();
        flag_deleted_and_expunge(&mut server, "2").await.unwrap();
        assert_eq!(server.left(), [1, 3, 4, 5]);
        assert!(server.deleted(4));
        assert_eq!(server.sent[1], "UID EXPUNGE 2");
    }

    #[tokio::test]
    async fn advertised_uidplus_that_fails_never_falls_back_to_a_bare_expunge() {
        let mut server = FakeServer::new(Some(true), false).with_other_client_flag();
        flag_deleted_and_expunge(&mut server, "2").await.unwrap();
        assert_eq!(server.left(), [1, 3, 4, 5]);
        assert!(server.deleted(4));
    }

    #[tokio::test]
    async fn nothing_else_flagged_means_one_plain_expunge() {
        let mut server = FakeServer::new(Some(false), false);
        for uid in 1..=3 {
            server.mailbox.insert(uid, false);
        }
        flag_deleted_and_expunge(&mut server, "1").await.unwrap();
        assert_eq!(server.left(), [2, 3]);
        assert_eq!(
            server.sent,
            [
                "UID STORE 1 +FLAGS (\\Deleted)",
                "UID SEARCH DELETED NOT UID 1",
                "EXPUNGE",
            ],
        );
    }

    #[tokio::test]
    async fn emptying_a_folder_without_uidplus_still_purges_it_all() {
        // A folder moved out wholesale (`1:*`) on a server with neither MOVE
        // nor UIDPLUS: every message is ours, the other client's included.
        let mut server = FakeServer::new(Some(false), false).with_other_client_flag();
        flag_deleted_and_expunge(&mut server, "1:*").await.unwrap();
        assert!(server.left().is_empty());
    }

    #[tokio::test]
    async fn failing_to_clear_other_flags_expunges_nothing() {
        let mut server = FakeServer::new(Some(false), false).with_other_client_flag();
        server.fail_clear_at = Some(0);
        assert!(flag_deleted_and_expunge(&mut server, "2").await.is_err());
        assert_eq!(server.left(), [1, 2, 3, 4, 5]);
        assert!(!server.sent.contains(&"EXPUNGE".to_string()));
        assert!(server.deleted(4), "the refused chunk is flagged again");
    }

    #[tokio::test]
    async fn a_failed_expunge_still_restores_the_other_flags() {
        let mut server = FakeServer::new(Some(false), false).with_other_client_flag();
        server.fail_expunge = true;
        assert!(flag_deleted_and_expunge(&mut server, "2").await.is_err());
        assert!(server.deleted(4));
        assert_eq!(
            server.sent.last().unwrap(),
            "UID STORE 4 +FLAGS (\\Deleted)"
        );
    }

    #[tokio::test]
    async fn discarding_a_draft_without_uidplus_spares_other_flagged_drafts() {
        let mut server = FakeServer::new(Some(false), false).with_other_client_flag();
        discard_uid(&mut server, 1).await.unwrap();
        assert_eq!(server.left(), [2, 3, 4, 5]);
        assert!(server.deleted(4));
    }

    #[tokio::test]
    async fn discarding_a_draft_with_uidplus_uses_uid_expunge() {
        let mut server = FakeServer::new(Some(true), true).with_other_client_flag();
        discard_uid(&mut server, 1).await.unwrap();
        assert_eq!(server.left(), [2, 3, 4, 5]);
        assert_eq!(server.sent.last().unwrap(), "UID EXPUNGE 1");
    }

    #[tokio::test]
    async fn many_scattered_other_flags_are_cleared_and_restored_in_chunks() {
        // 700 other-client UIDs with no runs: one STORE would name them all.
        let mut server = FakeServer::new(Some(false), false).scattered(1_400);
        flag_deleted_and_expunge(&mut server, "1").await.unwrap();

        let clears: Vec<String> = server.stores('-').into_iter().cloned().collect();
        let restores: Vec<String> = server.stores('+').into_iter().skip(1).cloned().collect();
        assert_eq!(clears.len(), 3, "700 UIDs in chunks of {STORE_CHUNK}");
        assert_eq!(restores.len(), clears.len(), "every chunk is restored");
        for (restore, clear) in restores.iter().zip(&clears) {
            assert_eq!(server.named(restore), server.named(clear));
        }
        for line in &clears {
            assert!(server.named(line).len() <= STORE_CHUNK, "{line}");
        }
        let named: HashSet<u32> = clears.iter().flat_map(|l| server.named(l)).collect();
        assert_eq!(named, (2..=1_400).step_by(2).collect::<HashSet<u32>>());

        let expunge_at = server.sent.iter().position(|c| c == "EXPUNGE").unwrap();
        let last_clear = server
            .sent
            .iter()
            .rposition(|c| c.ends_with(" -FLAGS (\\Deleted)"))
            .unwrap();
        assert!(
            last_clear < expunge_at,
            "every chunk is cleared before the purge"
        );

        assert!(!server.left().contains(&1), "our message is gone");
        for uid in (2..=1_400).step_by(2) {
            assert!(server.deleted(uid), "UID {uid} survives, still \\Deleted");
        }
        assert_eq!(server.left().len(), 1_399);
    }

    #[tokio::test]
    async fn a_chunk_refused_mid_way_expunges_nothing_and_restores_every_touched_chunk() {
        let mut server = FakeServer::new(Some(false), false).scattered(1_400);
        server.fail_clear_at = Some(1);
        server.partial_clear = true;
        assert!(flag_deleted_and_expunge(&mut server, "1").await.is_err());

        assert!(
            !server.sent.contains(&"EXPUNGE".to_string()),
            "no purge after a refused clear"
        );
        assert_eq!(server.left().len(), 1_400, "nothing is expunged");
        let clears: Vec<String> = server.stores('-').into_iter().cloned().collect();
        assert_eq!(clears.len(), 2, "clearing stops at the refused chunk");
        let restores: Vec<String> = server.stores('+').into_iter().skip(1).cloned().collect();
        assert_eq!(restores.len(), clears.len());
        for (restore, clear) in restores.iter().zip(&clears) {
            assert_eq!(server.named(restore), server.named(clear));
        }
        for uid in (2..=1_400).step_by(2) {
            assert!(server.deleted(uid), "UID {uid} keeps its \\Deleted");
        }
    }

    #[tokio::test]
    async fn a_failed_restore_does_not_stop_the_next_chunks() {
        let mut server = FakeServer::new(Some(false), false).scattered(1_400);
        server.fail_restore_at = Some(0);
        assert!(flag_deleted_and_expunge(&mut server, "1").await.is_err());

        let restores = server.stores('+').len() - 1;
        assert_eq!(
            restores, 3,
            "the second and third chunks are still restored"
        );
        let first: Vec<u32> = server.named(server.stores('-')[0]);
        for uid in (2..=1_400).step_by(2) {
            assert!(server.left().contains(&uid), "UID {uid} is never expunged");
            assert_eq!(server.deleted(uid), !first.contains(&uid));
        }
    }

    #[tokio::test]
    async fn a_failed_search_expunges_nothing() {
        let mut server = FakeServer::new(Some(false), false).with_other_client_flag();
        server.fail_search = true;
        assert!(flag_deleted_and_expunge(&mut server, "2").await.is_err());
        assert_eq!(server.left(), [1, 2, 3, 4, 5]);
        assert!(!server.sent.contains(&"EXPUNGE".to_string()));
        assert!(server.deleted(4));
    }

    #[tokio::test]
    async fn a_failed_restore_leaves_the_message_visible_not_lost() {
        let mut server = FakeServer::new(Some(false), false).with_other_client_flag();
        server.fail_restore_at = Some(0);
        assert!(flag_deleted_and_expunge(&mut server, "2").await.is_err());
        assert_eq!(server.left(), [1, 3, 4, 5]);
        assert!(!server.deleted(4), "it lost the flag, not the message");
    }
}
