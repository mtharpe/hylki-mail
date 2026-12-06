//! Reconcile cached mail with explicit UID SEARCH replies. Mailbox counts
//! can flag a suspect listing, but arrivals and expunges can make a
//! truncated listing match an earlier count. Verify each omitted UID
//! individually before dropping it (#89, #93).

use std::collections::HashSet;

use async_imap::error::Error;
use async_imap::imap_proto::{MailboxDatum, Response, Status};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::worker::imap::wire::{box_status, wire, wired};
use crate::worker::imap::ImapSession;

/// What pruning needs from a session with the folder selected, so the
/// rules can be tested against a fake mailbox.
pub(super) trait PruneSession {
    /// `UID SEARCH ALL`.
    async fn search_all(&mut self) -> Result<HashSet<u32>, Error>;
    /// `UID SEARCH UID <uid>`, with explicit response data.
    async fn search_uid(&mut self, uid: u32) -> Result<HashSet<u32>, Error>;
    /// `STATUS <path> (MESSAGES)`; `None` when the server would not say.
    async fn status_messages(&mut self, path: &str) -> Option<u32>;
}

impl PruneSession for ImapSession {
    async fn search_all(&mut self) -> Result<HashSet<u32>, Error> {
        search_with_evidence(self, "ALL").await
    }

    async fn search_uid(&mut self, uid: u32) -> Result<HashSet<u32>, Error> {
        search_with_evidence(self, &format!("UID {uid}")).await
    }

    async fn status_messages(&mut self, path: &str) -> Option<u32> {
        box_status(self, path, "(MESSAGES)")
            .await
            .ok()
            .map(|m| m.exists)
    }
}

/// The library's UID SEARCH parser reduces a missing response to an empty
/// set. For pruning, require a SEARCH reply and the command's own tagged OK.
async fn search_with_evidence<T>(
    session: &mut async_imap::Session<T>,
    query: &str,
) -> Result<HashSet<u32>, Error>
where
    T: AsyncRead + AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let cmd = format!("UID SEARCH {query}");
    wire(&cmd);
    let result = read_search(session, &cmd).await;
    wired(&cmd, &result);
    result
}

async fn read_search<T>(
    session: &mut async_imap::Session<T>,
    cmd: &str,
) -> Result<HashSet<u32>, Error>
where
    T: AsyncRead + AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let id = session.run_command(cmd).await?;
    let mut found = None;
    let mut ambiguous = false;
    while let Some(reply) = session.read_response().await {
        match reply?.parsed() {
            Response::MailboxData(MailboxDatum::Search(uids)) => {
                ambiguous |= found.is_some() || uids.contains(&0);
                found = Some(uids.iter().copied().collect());
            }
            Response::Done { tag, status, .. } if *tag == id => {
                return match status {
                    Status::Ok => found.filter(|_| !ambiguous).ok_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "missing or ambiguous UID SEARCH data",
                        )
                        .into()
                    }),
                    Status::No => Err(Error::No("UID SEARCH refused".into())),
                    Status::Bad => Err(Error::Bad("UID SEARCH rejected".into())),
                    _ => Err(Error::ConnectionLost),
                };
            }
            Response::Data {
                status: Status::Bye,
                ..
            } => return Err(Error::ConnectionLost),
            _ => {}
        }
    }
    Err(Error::ConnectionLost)
}

/// How far a `UID SEARCH ALL` answer of `found` UIDs is to be believed,
/// next to the `selected` messages SELECT counted.
#[derive(Debug, PartialEq, Eq)]
enum Weight {
    Trusted,
    Doubted,
    /// Trusted only if STATUS counts exactly `found`.
    AskStatus,
}

fn weigh(found: usize, selected: u32) -> Weight {
    match (found, selected) {
        // Looks empty: confirmed by a second count, or nothing goes (#89).
        (0, 0) => Weight::AskStatus,
        // SELECT counted mail and SEARCH found none: a glitch (#89).
        (0, _) => Weight::Doubted,
        // Every message counted is listed; new arrivals may add more.
        (found, selected) if found as u64 >= u64::from(selected) => Weight::Trusted,
        // Fewer than counted: cut short, or expunged since the SELECT (#93).
        _ => Weight::AskStatus,
    }
}

/// What a listing found: the server's UIDs, the cached ones it may drop,
/// and whether any omission remains suspect.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Reconciled {
    pub(super) server: HashSet<u32>,
    pub(super) gone: Vec<u32>,
    pub(super) doubted: bool,
}

/// List the selected folder and work out which of the `held` UIDs it no
/// longer has. Counts screen the listing before individual verification.
/// `selected` is the EXISTS of the SELECT just made; `gone` is sorted.
pub(super) async fn reconcile<S: PruneSession>(
    session: &mut S,
    path: &str,
    held: &HashSet<u32>,
    selected: u32,
) -> Result<Reconciled, Error> {
    let server = session.search_all().await?;
    let mut gone: Vec<u32> = held.difference(&server).copied().collect();
    if gone.is_empty() {
        // Nothing would be dropped, so there is nothing to vouch for.
        return Ok(Reconciled {
            server,
            gone,
            doubted: false,
        });
    }
    let trusted = match weigh(server.len(), selected) {
        Weight::Trusted => true,
        Weight::Doubted => false,
        Weight::AskStatus => {
            session.status_messages(path).await == u32::try_from(server.len()).ok()
        }
    };
    if !trusted {
        tracing::warn!(
            "{path}: SEARCH ALL listed {} of the {selected} messages SELECT counted, \
             and the server's counts don't back it up; keeping the {} cached ones it left out",
            server.len(),
            gone.len()
        );
        return Ok(Reconciled {
            server,
            gone: Vec::new(),
            doubted: true,
        });
    }
    gone.sort_unstable();
    let omitted = gone.len();
    let mut confirmed = Vec::new();
    for uid in gone {
        if confirmed_gone(session, uid).await {
            confirmed.push(uid);
        }
    }
    Ok(Reconciled {
        server,
        doubted: confirmed.len() != omitted,
        gone: confirmed,
    })
}

/// Whether the server confirms `uid` is gone from the selected folder: it
/// answered a `UID SEARCH` for it, without it. No answer confirms nothing.
pub(super) async fn confirmed_gone<S: PruneSession>(session: &mut S, uid: u32) -> bool {
    matches!(
        session.search_uid(uid).await,
        Ok(found) if found.is_empty()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::BTreeSet;

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn uid_search_requires_data_and_successful_completion() {
        for (data, completion, absent) in [
            ("* SEARCH\r\n", "OK", true),
            ("* SEARCH 9\r\n", "OK", false),
            ("* SEARCH 0\r\n", "OK", false),
            ("* SEARCH 9\r\n* SEARCH\r\n", "OK", false),
            ("", "OK", false),
            ("* SEARCH\r\n", "NO", false),
            ("* SEARCH\r\n", "BAD", false),
            ("* SEARCH\r\n", "", false),
        ] {
            let (client, server) = tokio::io::duplex(1024);
            let script = tokio::spawn(async move {
                let mut server = BufReader::new(server);
                let mut line = String::new();
                server.read_line(&mut line).await.unwrap();
                let tag = line.split_ascii_whitespace().next().unwrap();
                server
                    .get_mut()
                    .write_all(format!("{tag} OK login\r\n").as_bytes())
                    .await
                    .unwrap();
                line.clear();
                server.read_line(&mut line).await.unwrap();
                assert!(line.ends_with(" UID SEARCH UID 9\r\n"), "{line:?}");
                let tag = line.split_ascii_whitespace().next().unwrap();
                server.get_mut().write_all(data.as_bytes()).await.unwrap();
                if !completion.is_empty() {
                    server
                        .get_mut()
                        .write_all(format!("{tag} {completion} search\r\n").as_bytes())
                        .await
                        .unwrap();
                }
            });
            let mut session = async_imap::Client::new(client)
                .login("test", "test")
                .await
                .unwrap();
            let result = search_with_evidence(&mut session, "UID 9").await;
            assert_eq!(
                result.is_ok_and(|found| found.is_empty()),
                absent,
                "{data:?} {completion}"
            );
            script.await.unwrap();
        }
    }

    /// A selected folder on a fake IMAP server, with what its SEARCH and
    /// STATUS answer, and a log of what was asked.
    struct FakeFolder {
        mailbox: BTreeSet<u32>,
        /// SEARCH ALL answers only these many UIDs (a cut-short reply).
        cut_to: Option<usize>,
        omitted: Option<u32>,
        /// What STATUS (MESSAGES) answers; the real count when not set.
        status: Option<Option<u32>>,
        search_fails: bool,
        asked: Vec<String>,
    }

    impl FakeFolder {
        fn holding(uids: impl IntoIterator<Item = u32>) -> Self {
            Self {
                mailbox: uids.into_iter().collect(),
                cut_to: None,
                omitted: None,
                status: None,
                search_fails: false,
                asked: Vec::new(),
            }
        }

        fn asked_status(&self) -> bool {
            self.asked.iter().any(|c| c.starts_with("STATUS"))
        }
    }

    impl PruneSession for FakeFolder {
        async fn search_all(&mut self) -> Result<HashSet<u32>, Error> {
            self.asked.push("UID SEARCH ALL".into());
            if self.search_fails {
                return Err(Error::ConnectionLost);
            }
            let n = self.cut_to.unwrap_or(self.mailbox.len());
            Ok(self
                .mailbox
                .iter()
                .copied()
                .filter(|uid| Some(*uid) != self.omitted)
                .take(n)
                .collect())
        }

        async fn search_uid(&mut self, uid: u32) -> Result<HashSet<u32>, Error> {
            self.asked.push(format!("UID SEARCH UID {uid}"));
            if self.search_fails {
                return Err(Error::ConnectionLost);
            }
            Ok(self.mailbox.get(&uid).copied().into_iter().collect())
        }

        async fn status_messages(&mut self, path: &str) -> Option<u32> {
            self.asked.push(format!("STATUS {path} (MESSAGES)"));
            self.status
                .unwrap_or(Some(u32::try_from(self.mailbox.len()).unwrap()))
        }
    }

    fn held(uids: impl IntoIterator<Item = u32>) -> HashSet<u32> {
        uids.into_iter().collect()
    }

    #[tokio::test]
    async fn concurrent_arrival_can_mask_a_truncated_search() {
        let mut folder = FakeFolder::holding([1, 2, 3]);
        // SELECT counted 1 and 2. UID 3 then arrived and SEARCH omitted 2.
        folder.omitted = Some(2);
        let r = reconcile(&mut folder, "INBOX", &held([1, 2]), 2)
            .await
            .unwrap();
        assert!(r.doubted);
        assert!(r.gone.is_empty());
    }

    /// #93: a SEARCH cut short lists fewer UIDs than SELECT counted, and
    /// STATUS still counts them all: nothing it left out is dropped.
    #[tokio::test]
    async fn a_truncated_search_drops_nothing() {
        let mut folder = FakeFolder::holding(1..=10);
        folder.cut_to = Some(4);
        let r = reconcile(&mut folder, "INBOX", &held(1..=10), 10)
            .await
            .unwrap();
        assert!(r.doubted);
        assert_eq!(r.gone, Vec::<u32>::new());
        assert!(folder.asked_status());
    }

    /// #93: fewer UIDs than SELECT counted because two were expunged in
    /// between; STATUS counts the same, so those two go.
    #[tokio::test]
    async fn mail_expunged_since_the_select_still_goes() {
        let mut folder = FakeFolder::holding(1..=8);
        let r = reconcile(&mut folder, "INBOX", &held(1..=10), 10)
            .await
            .unwrap();
        assert!(!r.doubted);
        assert_eq!(r.gone, vec![9, 10]);
    }

    /// #93: a server that won't answer STATUS backs nothing up.
    #[tokio::test]
    async fn a_shortfall_without_a_status_answer_drops_nothing() {
        let mut folder = FakeFolder::holding(1..=8);
        folder.status = Some(None);
        let r = reconcile(&mut folder, "INBOX", &held(1..=10), 10)
            .await
            .unwrap();
        assert!(r.doubted);
        assert!(r.gone.is_empty());
    }

    /// Ordinary reconciliation: SEARCH lists all SELECT counted, so mail
    /// deleted elsewhere goes after a targeted search, without STATUS.
    #[tokio::test]
    async fn a_complete_search_prunes_as_before() {
        let mut folder = FakeFolder::holding(1..=10);
        let r = reconcile(&mut folder, "INBOX", &held(1..=12), 10)
            .await
            .unwrap();
        assert!(!r.doubted);
        assert_eq!(r.gone, vec![11, 12]);
        assert!(!folder.asked_status());
        // Mail that arrived since the SELECT only adds to the answer.
        let mut folder = FakeFolder::holding(1..=11);
        let r = reconcile(&mut folder, "INBOX", &held(1..=12), 10)
            .await
            .unwrap();
        assert_eq!(r.gone, vec![12]);
    }

    /// #89: SELECT counted mail and SEARCH found none: nothing goes, and
    /// STATUS isn't asked.
    #[tokio::test]
    async fn an_empty_search_against_a_counted_folder_drops_nothing() {
        let mut folder = FakeFolder::holding(1..=5);
        folder.cut_to = Some(0);
        let r = reconcile(&mut folder, "INBOX", &held(1..=5), 5)
            .await
            .unwrap();
        assert!(r.doubted);
        assert!(r.gone.is_empty());
        assert!(!folder.asked_status());
    }

    /// #89: a folder SELECT, SEARCH and STATUS all find empty is cleared;
    /// one STATUS still counts mail in is not.
    #[tokio::test]
    async fn only_a_confirmed_empty_folder_is_cleared() {
        let mut folder = FakeFolder::holding([]);
        let r = reconcile(&mut folder, "INBOX", &held([3, 7]), 0)
            .await
            .unwrap();
        assert!(!r.doubted);
        assert_eq!(r.gone, vec![3, 7]);

        let mut folder = FakeFolder::holding([]);
        folder.status = Some(Some(2));
        let r = reconcile(&mut folder, "INBOX", &held([3, 7]), 0)
            .await
            .unwrap();
        assert!(r.doubted);
        assert!(r.gone.is_empty());
    }

    /// Nothing cached that the server left out: no doubt, no STATUS.
    #[tokio::test]
    async fn nothing_to_drop_needs_no_vouching() {
        let mut folder = FakeFolder::holding(1..=10);
        folder.cut_to = Some(4);
        let r = reconcile(&mut folder, "INBOX", &held(1..=3), 10)
            .await
            .unwrap();
        assert!(!r.doubted);
        assert!(r.gone.is_empty());
        assert!(!folder.asked_status());
    }

    /// A failed SEARCH is an error, never an empty answer.
    #[tokio::test]
    async fn a_failed_search_is_an_error() {
        let mut folder = FakeFolder::holding(1..=3);
        folder.search_fails = true;
        assert!(reconcile(&mut folder, "INBOX", &held(1..=3), 3)
            .await
            .is_err());
    }

    /// #93: a message whose body came back empty is gone only once a
    /// SEARCH for it says so; no answer confirms nothing.
    #[tokio::test]
    async fn a_single_message_is_gone_only_when_search_confirms() {
        let mut folder = FakeFolder::holding([1, 2, 3]);
        assert!(confirmed_gone(&mut folder, 9).await);
        assert!(!confirmed_gone(&mut folder, 2).await);
        folder.search_fails = true;
        assert!(!confirmed_gone(&mut folder, 9).await);
    }

    #[test]
    fn the_weighing_rules() {
        assert_eq!(weigh(0, 0), Weight::AskStatus);
        assert_eq!(weigh(0, 4), Weight::Doubted);
        assert_eq!(weigh(4, 4), Weight::Trusted);
        assert_eq!(weigh(5, 4), Weight::Trusted);
        assert_eq!(weigh(3, 4), Weight::AskStatus);
    }
}
