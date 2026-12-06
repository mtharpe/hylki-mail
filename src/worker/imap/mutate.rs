//! Changing mail on the server: flags and keywords, moves, deleting for
//! good, folders, and spam reports.

use async_imap::types::{Fetch, Flag};
use futures::TryStreamExt;
use std::collections::HashSet;

use crate::worker::imap::wire::{
    copy_uids, create_box, delete_box, has_capability, imap_unquote, mv_uids, quote_mailbox,
    rename_box, search_uids, sel, select_for_write, store_uids, subscribe_box, uid_set,
    unsubscribe_box,
};
use crate::worker::imap::ImapSession;

/// Permanently erase messages from a mailbox: flag them `\Deleted`, then expunge.
///
/// Only these UIDs are expunged, never mail another client flagged
/// `\Deleted` (#72): see [`crate::worker::imap::expunge`].
pub(super) async fn purge_messages(
    session: &mut ImapSession,
    path: &str,
    uids: &[u32],
) -> Result<(), async_imap::error::Error> {
    if uids.is_empty() {
        return Ok(());
    }
    let set = uid_set(uids);
    sel(session, path).await?;
    flag_deleted_and_expunge(session, &set).await
}

pub(super) use crate::worker::imap::expunge::flag_deleted_and_expunge;

/// The IMAP flags a message moved in from another account (#265) keeps.
pub(super) fn import_flags(seen: bool, flagged: bool) -> Option<String> {
    let flags: Vec<&str> = [(seen, "\\Seen"), (flagged, "\\Flagged")]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, f)| f)
        .collect();
    (!flags.is_empty()).then(|| format!("({})", flags.join(" ")))
}

/// The flags a rewritten message carries over: all but the ones the server
/// sets itself or that would delete it.
pub(super) fn kept_flags<'a>(flags: impl Iterator<Item = Flag<'a>>) -> Vec<String> {
    flags
        .filter_map(|f| match f {
            Flag::Seen => Some("\\Seen".to_string()),
            Flag::Answered => Some("\\Answered".to_string()),
            Flag::Flagged => Some("\\Flagged".to_string()),
            Flag::Draft => Some("\\Draft".to_string()),
            Flag::Custom(k) if !k.starts_with('\\') => Some(k.to_string()),
            _ => None,
        })
        .collect()
}

/// `UID MOVE` where the server offers it (RFC 6851), else what every client
/// did before there was a MOVE: `UID COPY`, flag the originals `\Deleted`,
/// expunge (issue #128 — a server without MOVE answers `UID MOVE` with
/// "command not permitted with UID", and every move, deleting included,
/// failed on it). The capability is read once per connection, after login:
/// asked before every move, it cost up to two seconds apiece on a slow
/// server (#296).
pub(super) async fn uid_move(
    session: &mut ImapSession,
    set: &str,
    dest: &str,
) -> Result<(), async_imap::error::Error> {
    // If even CAPABILITY fails, let MOVE produce the real error.
    let can_move = has_capability(session, "MOVE").await.unwrap_or(true);
    tracing::debug!(target: "hylki::imap", "server {} MOVE", if can_move { "offers" } else { "lacks" });
    if can_move {
        return mv_uids(session, set, dest).await;
    }
    // `uid_copy` sends the mailbox name as given (unlike `uid_mv`, which
    // quotes it), so a name with a space — iCloud's "Deleted Messages", the
    // one server this path actually serves — went out bare and every move
    // and delete there answered "BAD Parse Error" (1.22.0 to 1.23.0).
    // `copy_uids` quotes it.
    copy_uids(session, set, dest).await?;
    flag_deleted_and_expunge(session, set).await
}

pub(super) async fn store_flag(
    session: &mut ImapSession,
    path: &str,
    uid: u32,
    flag: &str,
    add: bool,
) -> Result<(), async_imap::error::Error> {
    select_for_write(session, path).await?;
    let op = if add { "+FLAGS" } else { "-FLAGS" };
    let query = format!("{op} ({flag})");
    // Drain the resulting FETCH stream so the command completes.
    let _: Vec<Fetch> = store_uids(session, uid.to_string(), query)
        .await?
        .try_collect()
        .await?;
    Ok(())
}

/// Add or remove a user-defined keyword (a tag, #71). Answers whether the
/// server took it: `Ok(false)` means the mailbox's PERMANENTFLAGS lists no
/// `\*` (and not this keyword either), so a STORE would be refused or
/// forgotten at the end of the session — the caller keeps the tag locally.
/// A server that sends no PERMANENTFLAGS at all keeps every flag (RFC 3501).
pub(super) async fn store_keyword(
    session: &mut ImapSession,
    path: &str,
    uid: u32,
    keyword: &str,
    add: bool,
) -> Result<bool, async_imap::error::Error> {
    let mailbox = sel(session, path).await?;
    let allowed = mailbox.permanent_flags.is_empty()
        || mailbox.permanent_flags.iter().any(|f| match f {
            Flag::MayCreate => true,
            Flag::Custom(k) => k.eq_ignore_ascii_case(keyword),
            _ => false,
        });
    if !allowed {
        return Ok(false);
    }
    let op = if add { "+FLAGS" } else { "-FLAGS" };
    let query = format!("{op} ({keyword})");
    let _: Vec<Fetch> = store_uids(session, uid.to_string(), query)
        .await?
        .try_collect()
        .await?;
    Ok(true)
}

/// Whether a refused move might go through once the destination exists:
/// the server said TRYCREATE, or gave no reason at all. A refusal that names
/// another one (Aster Bridge's `[SERVERBUG]`, `[CANNOT]`, …) is not about the
/// folder, and a CREATE and second try only bury that answer (#604).
pub(super) fn worth_creating(e: &async_imap::error::Error) -> bool {
    let async_imap::error::Error::No(why) = e else {
        return true;
    };
    // async-imap words it `code: {:?}, info: {:?}`: a code imap-proto knows
    // is in `code`, one it does not stays at the front of `info`.
    if why.contains("code: Some(TryCreate)") || why.contains("[TRYCREATE]") {
        return true;
    }
    !why.contains("code: Some(") && !why.contains("info: Some(\"[")
}

/// Move a message to `dest`, creating (and subscribing to) the destination
/// mailbox first if it doesn't exist yet. Returns whether a folder was created,
/// so the caller can refresh the folder list.
async fn move_or_create(
    session: &mut ImapSession,
    path: &str,
    uid: u32,
    dest: &str,
) -> Result<bool, async_imap::error::Error> {
    select_for_write(session, path).await?;
    match uid_move(session, &uid.to_string(), dest).await {
        Ok(()) => return Ok(false),
        Err(e) if !worth_creating(&e) => return Err(e),
        Err(_) => {}
    }
    // The move failed — most likely the destination mailbox doesn't exist (the
    // account has no Archive/Junk/… folder yet). Create it, subscribe, and retry;
    // if it still fails, surface that error.
    let created = create_box(session, dest).await.is_ok();
    let _ = subscribe_box(session, dest).await;
    sel(session, path).await?;
    uid_move(session, &uid.to_string(), dest).await?;
    Ok(created)
}

pub(super) async fn move_message(
    session: &mut ImapSession,
    path: &str,
    uid: u32,
    dest: &str,
) -> Result<bool, async_imap::error::Error> {
    move_or_create(session, path, uid, dest).await
}

/// Move many messages from `path` to `dest` with as few IMAP commands as
/// possible: one SELECT, then a UID MOVE per chunk of the UID set (chunked so a
/// huge selection never overflows the server's command-length limit). Creates and
/// subscribes to `dest` on demand. Returns whether the destination was created.
pub(super) async fn move_messages<S: MoveSession>(
    session: &mut S,
    path: &str,
    uids: &[u32],
    dest: &str,
) -> Result<bool, async_imap::error::Error> {
    session.select_for_move(path).await?;
    let mut created = false;
    let mut ensured_dest = false;
    // An invitation archives one UID and must reject a stale or ignored
    // move. A bulk selection intentionally tolerates stale UIDs: IMAP moves
    // whichever members of the set still exist.
    let verify_single = uids.len() == 1;
    for chunk in uids.chunks(300) {
        let set = uid_set(chunk);
        // IMAP permits tagged OK for a UID MOVE whose set matched nothing.
        // Check the selected source before and after, so a stale UID cannot
        // make the app discard a message or announce a successful archive.
        if verify_single {
            let before = session.search_source_uids(&set).await?;
            ensure_source_uids(chunk, &before)?;
        }
        match session.move_uid_set(&set, dest).await {
            Ok(()) => {}
            Err(e) if !worth_creating(&e) => return Err(e),
            Err(_) => {
                // First failure is most likely a missing destination mailbox.
                if !ensured_dest {
                    created = session.create_move_dest(dest).await;
                    session.subscribe_move_dest(dest).await;
                    ensured_dest = true;
                    session.reselect_source(path).await?;
                }
                session.move_uid_set(&set, dest).await?;
            }
        }
        if verify_single {
            let after = session.search_source_uids(&set).await?;
            ensure_moved_uids(chunk, &after)?;
        }
    }
    Ok(created)
}

/// The small wire surface used by a bulk move. Keeping the sequencing here
/// lets the regression run the real `move_messages` logic against a synthetic
/// IMAP session that acknowledges stale and live UID sets as servers do.
pub(super) trait MoveSession {
    async fn select_for_move(&mut self, path: &str) -> Result<(), async_imap::error::Error>;
    async fn search_source_uids(
        &mut self,
        set: &str,
    ) -> Result<HashSet<u32>, async_imap::error::Error>;
    async fn move_uid_set(&mut self, set: &str, dest: &str)
        -> Result<(), async_imap::error::Error>;
    async fn create_move_dest(&mut self, dest: &str) -> bool;
    async fn subscribe_move_dest(&mut self, dest: &str);
    async fn reselect_source(&mut self, path: &str) -> Result<(), async_imap::error::Error>;
}

impl MoveSession for ImapSession {
    async fn select_for_move(&mut self, path: &str) -> Result<(), async_imap::error::Error> {
        select_for_write(self, path).await
    }

    async fn search_source_uids(
        &mut self,
        set: &str,
    ) -> Result<HashSet<u32>, async_imap::error::Error> {
        search_uids(self, format!("UID {set}")).await
    }

    async fn move_uid_set(
        &mut self,
        set: &str,
        dest: &str,
    ) -> Result<(), async_imap::error::Error> {
        uid_move(self, set, dest).await
    }

    async fn create_move_dest(&mut self, dest: &str) -> bool {
        create_box(self, dest).await.is_ok()
    }

    async fn subscribe_move_dest(&mut self, dest: &str) {
        let _ = subscribe_box(self, dest).await;
    }

    async fn reselect_source(&mut self, path: &str) -> Result<(), async_imap::error::Error> {
        sel(self, path).await.map(|_| ())
    }
}

pub(super) fn ensure_source_uids(
    requested: &[u32],
    found: &HashSet<u32>,
) -> Result<(), async_imap::error::Error> {
    if requested.iter().all(|uid| found.contains(uid)) {
        Ok(())
    } else {
        Err(async_imap::error::Error::No(
            "source UID is no longer present; move was not confirmed".into(),
        ))
    }
}

fn ensure_moved_uids(
    requested: &[u32],
    remaining: &HashSet<u32>,
) -> Result<(), async_imap::error::Error> {
    if requested.iter().all(|uid| !remaining.contains(uid)) {
        Ok(())
    } else {
        Err(async_imap::error::Error::No(
            "source UID remains after move; move was not confirmed".into(),
        ))
    }
}

/// Create (and subscribe to) a new mailbox.
pub(super) async fn create_folder(
    session: &mut ImapSession,
    path: &str,
) -> Result<(), async_imap::error::Error> {
    create_box(session, path).await?;
    let _ = subscribe_box(session, path).await;
    Ok(())
}

/// RENAME a mailbox — the server carries any inferior hierarchy along
/// (RFC 3501 §6.3.5) — and follow the subscription to the new name.
pub(super) async fn rename_folder(
    session: &mut ImapSession,
    old_path: &str,
    new_path: &str,
) -> Result<(), async_imap::error::Error> {
    // Sub-folders go along with the RENAME, but their subscriptions are the
    // client's to move: Dovecot leaves them at the old names, and a client
    // that shows subscribed folders only (Thunderbird's default) would lose
    // them. So they are listed first, and each one's subscription is moved too.
    // async-imap sends the pattern as given: quoted here, names have spaces.
    let pattern = quote_mailbox(&format!("{old_path}*"))?;
    let children: Vec<String> = match session.list(Some(""), Some(&pattern)).await {
        Ok(stream) => stream
            .try_collect::<Vec<async_imap::types::Name>>()
            .await
            .unwrap_or_default()
            .iter()
            // Below it by the delimiter the server gives each name (#554).
            .filter_map(|n| {
                let d = imap_unquote(n.delimiter()?).into_owned();
                let path = imap_unquote(n.name()).into_owned();
                let below = path
                    .strip_prefix(old_path)?
                    .strip_prefix(d.as_str())
                    .is_some_and(|rest| !rest.is_empty());
                below.then_some(path)
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    rename_box(session, old_path, new_path).await?;
    let _ = unsubscribe_box(session, old_path).await;
    let _ = subscribe_box(session, new_path).await;
    for child in children {
        let moved = format!("{new_path}{}", &child[old_path.len()..]);
        let _ = unsubscribe_box(session, &child).await;
        let _ = subscribe_box(session, &moved).await;
    }
    Ok(())
}

/// Delete a mailbox after moving all of its messages to `trash` (creating the
/// trash mailbox if needed). With no trash target the contents are discarded.
pub(super) async fn delete_folder(
    session: &mut ImapSession,
    path: &str,
    trash: Option<&str>,
) -> Result<(), async_imap::error::Error> {
    let mailbox = sel(session, path).await?;
    if mailbox.exists > 0 {
        if let Some(trash) = trash {
            if !trash.eq_ignore_ascii_case(path) {
                // Move everything to Trash; create it first if the move fails.
                if uid_move(session, "1:*", trash).await.is_err() {
                    let _ = create_box(session, trash).await;
                    let _ = subscribe_box(session, trash).await;
                    sel(session, path).await?;
                    uid_move(session, "1:*", trash).await?;
                }
            }
        }
    }
    // A mailbox can't be deleted while selected — close it first.
    let _ = session.close().await;
    delete_box(session, path).await?;
    Ok(())
}

/// Mark every message in a folder as read (`\Seen`) in one STORE.
pub(super) async fn mark_all_read(
    session: &mut ImapSession,
    path: &str,
) -> Result<(), async_imap::error::Error> {
    let mailbox = sel(session, path).await?;
    if mailbox.exists == 0 {
        return Ok(());
    }
    let _: Vec<Fetch> = store_uids(session, "1:*", "+FLAGS (\\Seen)")
        .await?
        .try_collect()
        .await?;
    Ok(())
}

/// Mark a message as spam following common conventions: set the `$Junk` keyword
/// and clear `$NotJunk` (so server-side filters / other clients can learn), then
/// move it to the Junk folder. Keyword stores are best-effort — some servers
/// reject custom keywords — but the move is authoritative.
pub(super) async fn mark_spam(
    session: &mut ImapSession,
    path: &str,
    uid: u32,
    dest: &str,
) -> Result<bool, async_imap::error::Error> {
    select_for_write(session, path).await?;
    for query in ["+FLAGS ($Junk)", "-FLAGS ($NotJunk)"] {
        if let Ok(stream) = store_uids(session, uid.to_string(), query).await {
            let _: Result<Vec<Fetch>, _> = stream.try_collect().await;
        }
    }
    move_or_create(session, path, uid, dest).await
}

/// The reverse of [`mark_spam`] (#168): set `$NotJunk` and clear `$Junk` on
/// every uid (best-effort, as above), then move them back to `dest`.
pub(super) async fn mark_ham(
    session: &mut ImapSession,
    path: &str,
    uids: &[u32],
    dest: &str,
) -> Result<bool, async_imap::error::Error> {
    select_for_write(session, path).await?;
    let set = uid_set(uids);
    for query in ["+FLAGS ($NotJunk)", "-FLAGS ($Junk)"] {
        if let Ok(stream) = store_uids(session, set.clone(), query).await {
            let _: Result<Vec<Fetch>, _> = stream.try_collect().await;
        }
    }
    move_messages(session, path, uids, dest).await
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::borrow::Cow;

    #[derive(Default)]
    struct FakeMoveSession {
        source: HashSet<u32>,
        moves: Vec<String>,
        searches: usize,
    }

    impl MoveSession for FakeMoveSession {
        async fn select_for_move(&mut self, _: &str) -> Result<(), async_imap::error::Error> {
            Ok(())
        }
        async fn search_source_uids(
            &mut self,
            _: &str,
        ) -> Result<HashSet<u32>, async_imap::error::Error> {
            self.searches += 1;
            Ok(self.source.clone())
        }
        async fn move_uid_set(
            &mut self,
            set: &str,
            _: &str,
        ) -> Result<(), async_imap::error::Error> {
            self.moves.push(set.to_string());
            self.source.clear();
            Ok(()) // tagged OK, even if the set matched no UID
        }
        async fn create_move_dest(&mut self, _: &str) -> bool {
            true
        }
        async fn subscribe_move_dest(&mut self, _: &str) {}
        async fn reselect_source(&mut self, _: &str) -> Result<(), async_imap::error::Error> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn bulk_move_keeps_live_members_when_one_uid_is_stale() {
        let mut server = FakeMoveSession {
            source: HashSet::from([8, 9]),
            ..Default::default()
        };
        assert!(!move_messages(&mut server, "INBOX", &[7, 8, 9], "Archive")
            .await
            .unwrap());
        assert_eq!(server.moves, ["7:9"]);
        assert!(server.source.is_empty());
        assert_eq!(server.searches, 0);
    }

    #[tokio::test]
    async fn single_stale_uid_fails_before_server_acknowledgment() {
        let mut server = FakeMoveSession::default();
        assert!(move_messages(&mut server, "INBOX", &[7], "Archive")
            .await
            .is_err());
        assert!(server.moves.is_empty());
        assert_eq!(server.searches, 1);
    }

    #[test]
    fn stale_uid_cannot_be_reported_as_a_successful_move() {
        let requested = [7];
        let before = std::collections::HashSet::new();
        assert!(ensure_source_uids(&requested, &before).is_err());
        let before = std::collections::HashSet::from([7]);
        assert!(ensure_source_uids(&requested, &before).is_ok());
        let after = std::collections::HashSet::from([7]);
        assert!(ensure_moved_uids(&requested, &after).is_err());
        assert!(ensure_moved_uids(&requested, &std::collections::HashSet::new()).is_ok());
    }

    /// A message moved in from another account keeps its read and starred
    /// state as IMAP flags, and asks for none when it had neither (#265).
    #[test]
    fn imported_mail_keeps_its_flags() {
        assert_eq!(
            import_flags(true, true).as_deref(),
            Some("(\\Seen \\Flagged)")
        );
        assert_eq!(import_flags(true, false).as_deref(), Some("(\\Seen)"));
        assert_eq!(import_flags(false, true).as_deref(), Some("(\\Flagged)"));
        assert_eq!(import_flags(false, false), None);
    }

    /// Only a refusal that could be about a missing folder is worth a
    /// CREATE and a second try (#604).
    #[test]
    fn a_named_refusal_creates_no_folder() {
        use async_imap::error::Error;
        let no = |s: &str| Error::No(s.to_string());
        assert!(worth_creating(&no(
            "code: Some(TryCreate), info: Some(\"Mailbox doesn't exist: Archive\")"
        )));
        assert!(worth_creating(&no(
            "code: None, info: Some(\"Mailbox does not exist\")"
        )));
        assert!(worth_creating(&no("code: None, info: None")));
        assert!(!worth_creating(&no(
            "code: None, info: Some(\"[SERVERBUG] could not move message on the server\")"
        )));
        assert!(!worth_creating(&no(
            "code: Some(ReadOnly), info: Some(\"Mailbox is read-only\")"
        )));
        assert!(worth_creating(&Error::Bad("code: None, info: None".into())));
    }

    #[test]
    fn kept_flags_keep_the_ones_an_append_can_set() {
        let flags = vec![
            Flag::Seen,
            Flag::Deleted,
            Flag::Recent,
            Flag::Custom(Cow::Borrowed("$Label")),
            Flag::Custom(Cow::Borrowed("\\Weird")),
            Flag::Draft,
            Flag::Answered,
            Flag::Flagged,
            Flag::MayCreate,
        ];
        assert_eq!(
            kept_flags(flags.into_iter()),
            ["\\Seen", "$Label", "\\Draft", "\\Answered", "\\Flagged"]
        );
    }
}
