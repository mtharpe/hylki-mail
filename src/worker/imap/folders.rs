//! Listing an IMAP account's folders: roles, numbering, unread counts, and
//! the quota.

use async_imap::types::NameAttribute;
use futures::TryStreamExt;

use crate::cache::Cache;
use crate::config::AccountConfig;
use crate::models::{Folder, FolderKind, MailboxQuota};
use crate::worker::folders::{classify_with_source, display_name, number_folders};
use crate::worker::imap::sweep::selected_unseen;
use crate::worker::imap::wire::{box_status, exam, imap_unquote, validate_mailbox};
use crate::worker::imap::ImapSession;
use crate::worker::{chip_counts_all, WorkerEvent};

/// Validate before either the UI/cache or any follow-up command sees a name.
fn safe_list_name(raw: &str, delimiter: Option<&str>) -> Option<(String, Option<String>)> {
    let path = imap_unquote(raw).into_owned();
    validate_mailbox(&path).ok()?;
    // Wire-safe ASCII can still decode into CR/LF/NUL, a line separator or a
    // bidi override. The folder is kept, as a JMAP or Microsoft 365 one is:
    // display_name and FolderHierarchy::name_of clean what it shows (#82),
    // and the path, which every command quotes, stays the server's.
    let delimiter = delimiter.map(|d| imap_unquote(d).into_owned());
    if let Some(d) = &delimiter {
        validate_mailbox(d).ok()?;
        if crate::mail::mutf7::decode(d)
            .chars()
            .any(crate::mail::mutf7::is_spoofing_char)
        {
            return None;
        }
    }
    Some((path, delimiter))
}

/// The mailbox size out of a GETQUOTAROOT answer: the first quota with a
/// STORAGE resource and a limit, whose figures are in units of 1024 octets.
pub(super) fn imap_storage_quota(quotas: &[async_imap::types::Quota]) -> Option<MailboxQuota> {
    use async_imap::types::QuotaResourceName;
    quotas
        .iter()
        .flat_map(|q| &q.resources)
        .find(|r| r.name == QuotaResourceName::Storage && r.limit > 0)
        .map(|r| MailboxQuota {
            used: r.usage.saturating_mul(1024),
            limit: r.limit.saturating_mul(1024),
        })
}

/// The account's storage quota (RFC 2087/9208), for the settings to show:
/// asked only of a server whose CAPABILITY lists QUOTA, and `None` (the
/// row stays hidden) when it does not, when the ask fails, or when the
/// answer has no STORAGE limit. The quota root the inbox belongs to is the
/// account's own.
pub(super) async fn read_quota<S>(
    account_id: u32,
    sess: &mut async_imap::Session<S>,
) -> Option<MailboxQuota>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let offered = sess
        .capabilities()
        .await
        .is_ok_and(|caps| caps.has_str("QUOTA"));
    let quota = if offered {
        match sess.get_quota_root("INBOX").await {
            Ok((_, quotas)) => imap_storage_quota(&quotas),
            Err(e) => {
                tracing::warn!("[account {account_id}] quota: GETQUOTAROOT failed: {e}");
                None
            }
        }
    } else {
        None
    };
    tracing::debug!(target: "hylki::imap", "quota: {quota:?} (server {} QUOTA)", if offered { "offers" } else { "lacks" });
    quota
}

pub(in crate::worker) async fn list_folders(
    account_id: u32,
    session: &mut ImapSession,
    roles: &std::collections::BTreeMap<String, String>,
    hidden: &[String],
) -> Result<Vec<Folder>, async_imap::error::Error> {
    list_folder_metadata(account_id, session, roles, hidden, None).await
}

/// Discover folders without a serial STATUS round trip for every folder when
/// cached counts are supplied. The interruptible idle sweep refreshes counts.
pub(super) async fn list_folder_metadata(
    account_id: u32,
    session: &mut ImapSession,
    roles: &std::collections::BTreeMap<String, String>,
    hidden: &[String],
    cached_counts: Option<&[Folder]>,
) -> Result<Vec<Folder>, async_imap::error::Error> {
    let names: Vec<async_imap::types::Name> = session
        .list(Some(""), Some("*"))
        .await?
        .try_collect()
        .await?;

    let mut folders = Vec::new();
    let mut special_use = Vec::new(); // parallel: kind came from a SPECIAL-USE attr
    for name in names.iter() {
        // Skip containers that cannot hold messages.
        if name.attributes().contains(&NameAttribute::NoSelect) {
            continue;
        }
        let Some((path, delimiter)) = safe_list_name(name.name(), name.delimiter()) else {
            tracing::warn!(target: "hylki::imap", "Ignoring unsafe LIST mailbox name");
            continue;
        };
        let delimiter = delimiter.as_deref();
        // A hidden folder (#239) is left out here, ahead of everything
        // that walks the listing: the sweep, the watchers, the counts.
        if crate::models::folder_is_hidden(&path, delimiter, hidden) {
            continue;
        }
        let (kind, by_special_use) = classify_with_source(&path, delimiter, name.attributes());
        special_use.push(by_special_use);
        // A mailbox that can't hold others (RFC 3501 §7.2.2), as an mbox
        // file on Dovecot or UW-IMAP (#554).
        let childless = name.attributes().contains(&NameAttribute::NoInferiors);
        folders.push(Folder {
            id: 0, // assigned by order below
            account_id,
            name: display_name(&path, delimiter),
            path,
            kind,
            unread: 0,
            childless,
        });
    }

    // When a role has a real SPECIAL-USE folder, demote any name-matched impostors
    // of that role to Custom — otherwise a stray folder like a plain "Trash" label
    // can shadow the server's actual [Gmail]/Trash and mail "moved" there never
    // really leaves (it just gains a label).
    for role in [
        FolderKind::Sent,
        FolderKind::Drafts,
        FolderKind::Trash,
        FolderKind::Junk,
        FolderKind::Archive,
        FolderKind::Starred,
    ] {
        let has_special = folders
            .iter()
            .zip(&special_use)
            .any(|(f, su)| f.kind == role && *su);
        if has_special {
            for (f, su) in folders.iter_mut().zip(&special_use) {
                if f.kind == role && !*su {
                    f.kind = FolderKind::Custom;
                }
            }
        }
    }

    // Essential folders first in their fixed order; custom folders sorted by
    // their full hierarchical path (case-insensitively), so sub-folders sit
    // grouped under their parents in a stable, server-independent order rather
    // than in whatever order the server's LIST happened to return them.
    number_folders(&mut folders, |f| f, |f| f);
    // Manual Special Folders assignments (#82) ride over the detection
    // before anything is counted: a folder assigned as Drafts must count
    // every draft, and the cached kind drives every later re-count (the
    // sweep, the on-open refresh) too. Ids and order stay as numbered —
    // the app re-sorts its own copy.
    crate::models::assign_folder_roles(roles, &mut folders);

    if let Some(cached) = cached_counts {
        for folder in &mut folders {
            folder.unread = cached
                .iter()
                .find(|f| f.path == folder.path)
                .map_or(0, |f| f.unread);
        }
        return Ok(folders);
    }

    // Ask the server for each folder's true unread count. STATUS is cheap and
    // downloads no message content, so this stays fast even for huge mailboxes.
    for f in folders.iter_mut() {
        if let Ok(mb) = box_status(session, &f.path, "(UNSEEN MESSAGES)").await {
            f.unread = if chip_counts_all(f.kind) {
                mb.exists
            } else {
                mb.unseen.unwrap_or(0)
            };
        }
    }

    // STATUS is unreliable on some servers (notably iCloud), which leaves stale
    // inbox chips in the sidebar until the folder is opened. The inbox is the only
    // folder whose unread count is shown, so refine just that one up front with the
    // accurate EXAMINE + SEARCH UNSEEN (read-only; subsequent mutations must
    // re-select the mailbox in write mode).
    if let Some(inbox) = folders.iter_mut().find(|f| f.kind == FolderKind::Inbox) {
        if exam(session, &inbox.path).await.is_ok() {
            if let Some(n) = selected_unseen(session).await {
                inbox.unread = n;
            }
        }
    }
    Ok(folders)
}

pub(super) async fn refresh_folder_names(
    account_id: u32,
    account: &AccountConfig,
    session: &mut ImapSession,
    cache: Option<&Cache>,
    emit: &impl Fn(WorkerEvent),
) {
    let cached = cache
        .map(|c| c.load_folders(account_id))
        .unwrap_or_default();
    if let Ok(folders) = list_folder_metadata(
        account_id,
        session,
        &account.folder_roles,
        &account.hidden_folders,
        Some(&cached),
    )
    .await
    {
        if folders.is_empty() || crate::cache::folders_equal(&cached, &folders) {
            return;
        }
        if let Some(c) = cache {
            c.save_folders(account_id, &folders);
        }
        emit(WorkerEvent::Folders(folders));
    }
}

/// Re-list folders (e.g. after auto-creating one) and push them to the UI.
pub(super) async fn refresh_folders(
    account_id: u32,
    account: &AccountConfig,
    session: &mut ImapSession,
    cache: Option<&Cache>,
    emit: &impl Fn(WorkerEvent),
) {
    if let Ok(folders) = list_folders(
        account_id,
        session,
        &account.folder_roles,
        &account.hidden_folders,
    )
    .await
    {
        // A mailbox always has at least INBOX (RFC 3501): an empty LIST is a
        // wedged or throttled session answering nonsense, not the truth.
        // Trusting one once wiped an account's whole folder list — cached,
        // so it stayed wiped across restarts (seen on iCloud after a burst
        // of RENAMEs).
        if folders.is_empty() {
            return;
        }
        if let Some(c) = cache {
            c.save_folders(account_id, &folders);
        }
        emit(WorkerEvent::Folders(folders));
    }
}

/// Whether `path` is the account's inbox: by the cached folder list, or by
/// name when there is no cache to ask.
pub(super) fn is_inbox_path(cache: Option<&Cache>, account_id: u32, path: &str) -> bool {
    match cached_folder_kind(cache, account_id, path) {
        Some(kind) => kind == FolderKind::Inbox,
        None => path.eq_ignore_ascii_case("INBOX"),
    }
}

/// A folder's kind as the cache last saw it, by path.
pub(super) fn cached_folder_kind(
    cache: Option<&Cache>,
    account_id: u32,
    path: &str,
) -> Option<FolderKind> {
    cache?
        .load_folders(account_id)
        .into_iter()
        .find(|f| f.path == path)
        .map(|f| f.kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imap_storage_quota_reads_kibibytes() {
        use async_imap::types::{Quota, QuotaResource, QuotaResourceName};
        let quotas = vec![Quota {
            root_name: String::new(),
            resources: vec![
                QuotaResource {
                    name: QuotaResourceName::Message,
                    usage: 12,
                    limit: 1000,
                },
                QuotaResource {
                    name: QuotaResourceName::Storage,
                    usage: 1024,
                    limit: 4096,
                },
            ],
        }];
        assert_eq!(
            imap_storage_quota(&quotas),
            Some(MailboxQuota {
                used: 1024 * 1024,
                limit: 4096 * 1024
            })
        );
        let unlimited = vec![Quota {
            root_name: String::new(),
            resources: vec![QuotaResource {
                name: QuotaResourceName::Storage,
                usage: 5,
                limit: 0,
            }],
        }];
        assert_eq!(imap_storage_quota(&unlimited), None);
    }

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

    /// A fake IMAP server on the other end of a pipe, logged in.
    async fn fake_server() -> (async_imap::Session<DuplexStream>, BufReader<DuplexStream>) {
        let (client, server) = tokio::io::duplex(4096);
        let login = tokio::spawn(async move {
            async_imap::Client::new(client)
                .login("test", "test")
                .await
                .unwrap()
        });
        let mut server = BufReader::new(server);
        let tag = expect(&mut server, "LOGIN").await;
        reply(&mut server, &format!("{tag} OK logged in\r\n")).await;
        (login.await.unwrap(), server)
    }

    /// The next command's tag, once it is the one expected.
    async fn expect(server: &mut BufReader<DuplexStream>, command: &str) -> String {
        let mut line = String::new();
        server.read_line(&mut line).await.unwrap();
        assert!(line.contains(command), "{line:?}");
        line.split_whitespace().next().unwrap().to_string()
    }

    async fn reply(server: &mut BufReader<DuplexStream>, text: &str) {
        server.get_mut().write_all(text.as_bytes()).await.unwrap();
    }

    /// Whether the client sent anything more before it hung up.
    async fn said_more(mut server: BufReader<DuplexStream>) -> bool {
        let mut rest = String::new();
        server.read_line(&mut rest).await.unwrap() > 0
    }

    /// A server offering QUOTA (#50): GETQUOTAROOT is asked for the inbox
    /// and its STORAGE figures, in KiB, are what the settings show.
    #[tokio::test]
    async fn quota_is_read_from_a_server_that_offers_it() {
        let (mut sess, mut server) = fake_server().await;
        let read = tokio::spawn(async move { read_quota(1, &mut sess).await });
        let tag = expect(&mut server, "CAPABILITY").await;
        reply(
            &mut server,
            &format!("* CAPABILITY IMAP4rev1 QUOTA QUOTA=RES-STORAGE\r\n{tag} OK done\r\n"),
        )
        .await;
        let tag = expect(&mut server, "GETQUOTAROOT \"INBOX\"").await;
        reply(
            &mut server,
            &format!(
                "* QUOTAROOT INBOX \"\"\r\n* QUOTA \"\" (STORAGE 1024 4096 MESSAGE 3 1000)\r\n{tag} OK done\r\n"
            ),
        )
        .await;
        assert_eq!(
            read.await.unwrap(),
            Some(MailboxQuota {
                used: 1024 * 1024,
                limit: 4096 * 1024,
            })
        );
    }

    /// A server without QUOTA is never asked for one, and the storage row
    /// stays hidden.
    #[tokio::test]
    async fn quota_is_not_asked_of_a_server_without_it() {
        let (mut sess, mut server) = fake_server().await;
        let read = tokio::spawn(async move {
            let quota = read_quota(1, &mut sess).await;
            drop(sess);
            quota
        });
        let tag = expect(&mut server, "CAPABILITY").await;
        reply(
            &mut server,
            &format!("* CAPABILITY IMAP4rev1 IDLE MOVE\r\n{tag} OK done\r\n"),
        )
        .await;
        assert_eq!(read.await.unwrap(), None);
        assert!(!said_more(server).await, "GETQUOTAROOT was sent");
    }

    /// A server that lists QUOTA but refuses the ask, or has no storage
    /// limit, leaves the row hidden too.
    #[tokio::test]
    async fn a_refused_or_unlimited_quota_stays_hidden() {
        for answer in [
            "{tag} NO no quota here\r\n",
            "* QUOTAROOT INBOX \"\"\r\n* QUOTA \"\" (MESSAGE 3 1000)\r\n{tag} OK done\r\n",
        ] {
            let (mut sess, mut server) = fake_server().await;
            let read = tokio::spawn(async move { read_quota(1, &mut sess).await });
            let tag = expect(&mut server, "CAPABILITY").await;
            reply(
                &mut server,
                &format!("* CAPABILITY IMAP4rev1 QUOTA\r\n{tag} OK done\r\n"),
            )
            .await;
            let tag = expect(&mut server, "GETQUOTAROOT \"INBOX\"").await;
            reply(&mut server, &answer.replace("{tag}", &tag)).await;
            assert_eq!(read.await.unwrap(), None, "{answer}");
        }
    }
}

#[cfg(test)]
mod hostile_list_tests {
    use super::*;

    #[test]
    fn hostile_list_literals_never_become_folders() {
        use async_imap::imap_proto::parser::parse_response;
        use async_imap::imap_proto::{MailboxDatum, Response};
        for path in ["Inbox\rA1 LOGOUT", "Inbox\nTrash", "Inbox\0Trash"] {
            let response = format!("* LIST () \"/\" {{{}}}\r\n{}\r\n", path.len(), path);
            let (_, parsed) = parse_response(response.as_bytes()).expect("literal LIST parses");
            let Response::MailboxData(MailboxDatum::List {
                name, delimiter, ..
            }) = parsed
            else {
                panic!("not LIST");
            };
            assert!(
                safe_list_name(&name, delimiter.as_deref()).is_none(),
                "{path:?}"
            );
        }
    }

    #[test]
    fn modified_utf7_disguises_are_listed_and_shown_clean() {
        use async_imap::imap_proto::parser::parse_response;
        use async_imap::imap_proto::{MailboxDatum, Response};
        // #82: kept, as a JMAP or Microsoft 365 folder is, its path the
        // server's and its name cleaned; only a delimiter that decodes to
        // one is still refused.
        for (path, shown) in [
            ("Evil&AA0-", "Evil "),
            ("Evil&AAo-", "Evil "),
            ("Evil&AAA-", "Evil "),
            ("Evil&AAk-", "Evil "),
            ("Evil&AH8-", "Evil "),
            ("Evil&ICg-", "Evil "),
            ("Evil&ICk-", "Evil "),
            ("Evil&IC4-", "Evil "),
            ("Evil&IGc-", "Evil "),
            ("Pa&IAs-ypal", "Paypal"),
            ("Pa&,v8-ypal", "Paypal"),
        ] {
            let response = format!("* LIST () \"/\" \"{path}\"\r\n");
            let (_, parsed) = parse_response(response.as_bytes()).unwrap();
            let Response::MailboxData(MailboxDatum::List {
                name, delimiter, ..
            }) = parsed
            else {
                panic!("not LIST");
            };
            assert_eq!(
                safe_list_name(&name, delimiter.as_deref()),
                Some((path.into(), Some("/".into()))),
                "{path}"
            );
            assert_eq!(display_name(path, Some("/")), shown, "{path}");
            // Under such an ancestor, the leaf is listed and shown as it is.
            let nested = format!("{path}/Safe");
            assert_eq!(
                safe_list_name(&nested, Some("/")),
                Some((nested.clone(), Some("/".into())))
            );
            assert_eq!(display_name(&nested, Some("/")), "Safe");
            // A delimiter that decodes to a control, separator or bidi
            // control is still refused; an invisible one only disguises.
            if shown.starts_with("Evil") {
                assert!(safe_list_name("Inbox", Some(path)).is_none(), "{path}");
            }
        }
        assert_eq!(
            safe_list_name("&XfJSoGYfaAc-", Some("/")),
            Some(("&XfJSoGYfaAc-".into(), Some("/".into())))
        );
        assert_eq!(safe_list_name("R&-D", None), Some(("R&-D".into(), None)));
        // Ordinary non-ASCII names, accents and emoji included, are as named.
        for (path, shown) in [("&AOQ-pfel", "äpfel"), ("Fun &2D3eAA-", "Fun 😀")] {
            assert_eq!(safe_list_name(path, None), Some((path.into(), None)));
            assert_eq!(display_name(path, None), shown);
        }
    }

    #[test]
    fn hostile_list_delimiters_are_rejected() {
        for delimiter in ["\r", "\n", "\0"] {
            assert!(safe_list_name("Inbox", Some(delimiter)).is_none());
        }
        assert_eq!(safe_list_name("Inbox", None), Some(("Inbox".into(), None)));
    }

    #[test]
    fn ordinary_list_names_are_preserved() {
        use async_imap::imap_proto::parser::parse_response;
        use async_imap::imap_proto::{MailboxDatum, Response};
        let (_, parsed) = parse_response(b"* LIST () \"/\" \"Projects/All Mail\"\r\n").unwrap();
        let Response::MailboxData(MailboxDatum::List {
            name, delimiter, ..
        }) = parsed
        else {
            panic!("not LIST");
        };
        assert_eq!(
            safe_list_name(&name, delimiter.as_deref()),
            Some(("Projects/All Mail".into(), Some("/".into())))
        );
    }
}
