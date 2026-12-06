//! The invitations waiting in the inboxes, for the sweep that archives the
//! ones answered elsewhere (invite-answer-sync).

use rusqlite::params;

use crate::models::{Invite, Message};

use super::{message_columns, message_from_row, Cache};

impl Cache {
    /// Every message received since `ts` (unix seconds) that sits in an
    /// account's Inbox and carries a meeting invitation, newest first, with
    /// the folder it sits in. The folder id is left 0 for the caller to map.
    /// Only the Inbox copy of a Gmail message is listed, never its copies
    /// under other labels.
    pub(crate) fn inbox_invites_since(&self, ts: i64) -> Vec<(String, Message, Invite)> {
        let sql = inbox_invites_sql();
        let run = || -> rusqlite::Result<Vec<(String, Message, Invite)>> {
            let mut stmt = self.conn.prepare(&sql)?;
            let inbox = super::messages::kind_to_i64(crate::models::FolderKind::Inbox);
            let rows = stmt.query_map(params![ts, inbox], |row| {
                let account_id: u32 = row.get(1)?;
                let invite: String = row.get(2)?;
                Ok((
                    row.get::<_, String>(0)?,
                    message_from_row(row, 3, account_id, 0)?,
                    invite,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (path, m, invite) = row?;
                // A row written by an older build may not read: skip it.
                if let Ok(invite) = serde_json::from_str::<Invite>(&invite) {
                    out.push((path, m, invite));
                }
            }
            Ok(out)
        };
        run().unwrap_or_else(|e| {
            tracing::warn!("cache inbox_invites_since failed: {e}");
            Vec::new()
        })
    }
}

/// The query behind [`Cache::inbox_invites_since`] (?1 the oldest `ts`,
/// ?2 the Inbox's folder kind).
fn inbox_invites_sql() -> String {
    let cols = message_columns();
    // Start from the Inboxes (the folders the account's folder list calls
    // one; a Gmail label's copy sits in a folder of its own and isn't), and
    // reach each one's recent rows through `messages_by_folder_ts`. The
    // folders are renamed in a subquery so their `unread` doesn't clash
    // with the message's; the check is a key lookup for the same reason
    // (its `uid`).
    format!(
        "SELECT messages.folder_path, messages.account_id, \
                (SELECT s.invite FROM sender_checks s \
                 WHERE s.account_id = messages.account_id \
                   AND s.folder_path = messages.folder_path \
                   AND s.uid = messages.uid) AS invite_json, \
                {cols} \
         FROM (SELECT account_id AS inbox_account, path AS inbox_path \
               FROM folders WHERE kind = ?2) AS inboxes \
         JOIN messages ON messages.account_id = inboxes.inbox_account \
                      AND messages.folder_path = inboxes.inbox_path \
                      AND messages.ts >= ?1 \
         WHERE invite_json <> '' \
         ORDER BY messages.ts DESC"
    )
}

#[cfg(test)]
mod tests {
    use rusqlite::params;

    use super::super::test_util::{add_folder, add_msg};
    use super::*;
    use crate::models::{FolderKind, SenderCheck};

    fn invite(uid: &str) -> Invite {
        Invite {
            method: "REQUEST".to_string(),
            uid: uid.to_string(),
            summary: "Standup".to_string(),
            ..Default::default()
        }
    }

    fn check(c: &Cache, folder: &str, uid: u32, inv: Option<Invite>) {
        c.save_sender_check(
            1,
            folder,
            uid,
            &SenderCheck {
                invite: inv.map(Box::new),
                ..Default::default()
            },
        );
    }

    fn set_message_id(c: &Cache, folder: &str, uid: u32, id: &str) {
        c.conn
            .execute(
                "UPDATE messages SET message_id = ?3 WHERE folder_path = ?1 AND uid = ?2",
                params![folder, uid, id],
            )
            .unwrap();
    }

    #[test]
    fn older_than_30_days_ignored() {
        let c = Cache::in_memory().unwrap();
        add_folder(&c, "INBOX", FolderKind::Inbox);
        add_msg(&c, "INBOX", 1, "Organizer", "Old meeting", 1_000);
        add_msg(&c, "INBOX", 2, "Organizer", "New meeting", 5_000);
        add_msg(&c, "INBOX", 3, "Someone", "Plain mail", 6_000);
        check(&c, "INBOX", 1, Some(invite("old@example.org")));
        check(&c, "INBOX", 2, Some(invite("new@example.org")));
        check(&c, "INBOX", 3, None);
        let found = c.inbox_invites_since(2_000);
        assert_eq!(found.len(), 1);
        let (path, m, inv) = &found[0];
        assert_eq!((path.as_str(), m.uid, m.account_id), ("INBOX", 2, 1));
        assert_eq!(inv.uid, "new@example.org");
    }

    /// Gmail lists one message under each label it wears: only the Inbox
    /// copy is the one to archive (moving it out of the Inbox is Gmail's
    /// archive), and mail already filed is left where it is.
    #[test]
    fn gmail_labelled_invite_uses_archive_rules() {
        let c = Cache::in_memory().unwrap();
        add_folder(&c, "INBOX", FolderKind::Inbox);
        add_folder(&c, "Work", FolderKind::Custom);
        add_folder(&c, "[Gmail]/All Mail", FolderKind::Archive);
        for (folder, uid) in [("INBOX", 7u32), ("Work", 70), ("[Gmail]/All Mail", 700)] {
            add_msg(&c, folder, uid, "Organizer", "Planning", 5_000);
            set_message_id(&c, folder, uid, "plan@example.org");
            check(&c, folder, uid, Some(invite("plan@example.org")));
        }
        let found = c.inbox_invites_since(0);
        let rows: Vec<(String, u32)> = found.iter().map(|(p, m, _)| (p.clone(), m.uid)).collect();
        assert_eq!(rows, [("INBOX".to_string(), 7)]);
        assert_eq!(found[0].1.message_id, "plan@example.org");
    }

    /// The sweep runs on every Inbox sync: it must reach the Inbox's recent
    /// rows through `messages_by_folder_ts`, never by reading the whole
    /// table (every folder of every account).
    #[test]
    fn the_query_reads_only_the_inboxes_recent_rows() {
        let c = Cache::in_memory().unwrap();
        let plan: Vec<String> = {
            let mut stmt = c
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {}", inbox_invites_sql()))
                .unwrap();
            stmt.query_map(params![0i64, 0i64], |r| r.get::<_, String>(3))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert!(
            !plan.iter().any(|d| d.starts_with("SCAN messages")),
            "{plan:#?}"
        );
        assert!(
            plan.iter().any(|d| d.contains("messages_by_folder_ts")),
            "{plan:#?}"
        );
    }
}
