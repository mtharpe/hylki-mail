//! Answers given from the reader that are remembered: the lists
//! unsubscribed from (unsubscribed.toml), the invitations answered
//! (invites.toml) and the read receipts sent or declined (receipts.toml).
//! Also the receipts that came back for mail sent (read_by.toml), and the
//! unchecked OpenPGP keys the composer was told to use (accepted_keys.toml).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use super::{config_file, read_toml, save_private_toml};

/// Remembered answers name people, meetings and lists, so they are written
/// private and atomically even though the generic settings writer is not.
fn save_remembered<T: serde::Serialize>(path: Option<PathBuf>, value: &T, what: &str) {
    save_private_toml(path, value, what, true);
}

/// A mailing list the user has unsubscribed from through the reader's
/// button, so a later message from the same list can say so.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UnsubscribedList {
    /// [`crate::models::Unsubscribe::key`]: the List-Id, or the From address.
    pub(crate) key: String,
    /// Who the mail came from, for the record.
    #[serde(default)]
    pub(crate) name: String,
    /// Unix seconds of the request.
    #[serde(default)]
    pub(crate) at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct UnsubscribedFile {
    #[serde(default)]
    lists: Vec<UnsubscribedList>,
}

fn unsubscribed_path() -> Option<PathBuf> {
    config_file("unsubscribed.toml")
}

/// The lists left through the reader's Unsubscribe button, newest last.
pub(crate) fn load_unsubscribed() -> Vec<UnsubscribedList> {
    read_toml::<UnsubscribedFile>(unsubscribed_path())
        .unwrap_or_default()
        .lists
}

pub(crate) fn save_unsubscribed(lists: &[UnsubscribedList]) {
    let file = UnsubscribedFile {
        lists: lists.to_vec(),
    };
    save_remembered(unsubscribed_path(), &file, "unsubscribed lists");
}

/// How many answered invitations are remembered. An invitation is
/// answered far more often than a mailing list is left, and the file is
/// read at every start — the oldest fall off rather than growing it
/// without end. A meeting whose answer has been forgotten simply offers
/// the buttons again.
const INVITE_ANSWER_LIMIT: usize = 500;

/// A meeting invitation answered through the reader's buttons (#223), so
/// the card says so when the message is opened again. The organizer's
/// calendar is the record that counts; this is only what the reader shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct InviteAnswer {
    /// The account the invitation was answered in. `0` for records written
    /// before it was stored; those match any account, as they always did.
    /// Omitted from the file when unset, so files written before it existed
    /// still round-trip unchanged.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) account: u32,
    /// [`crate::models::Invite::key`]: the event's UID, plus the occurrence
    /// when the answer was to one of a series.
    pub(crate) key: String,
    /// The `PARTSTAT` sent: ACCEPTED, TENTATIVE or DECLINED.
    pub(crate) status: String,
    /// Unix seconds of the answer.
    #[serde(default)]
    pub(crate) at: i64,
    /// What the meeting was called, for the record.
    #[serde(default)]
    pub(crate) summary: String,
    /// The version and source message that was actually answered. Older
    /// records lack these fields, so they cannot suppress another email.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sequence: Option<i64>,
    /// The times actually answered. Missing legacy metadata is not proof
    /// that an invitation with the same sequence was answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) start: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) end: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) all_day: Option<bool>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) source_message_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) source_path: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) source_uid: u32,
}

/// serde helper: omit an absent account from invites.toml.
fn is_zero(v: &u32) -> bool {
    *v == 0
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct InviteAnswerFile {
    #[serde(default)]
    answers: Vec<InviteAnswer>,
    /// Message-IDs (bare) of invitations whose automatic archiving was
    /// undone, newest last: they are never archived automatically again.
    /// Absent from files written before it existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    undone: Vec<String>,
}

/// How many undone archivings are remembered, oldest dropped first. Only
/// the last 30 days of invitations are swept, so an old entry is unlikely
/// to matter again.
const INVITE_UNDO_LIMIT: usize = 500;

fn invites_path() -> Option<PathBuf> {
    config_file("invites.toml")
}

/// The invitations answered through the reader, newest last.
pub(crate) fn load_invite_answers() -> Vec<InviteAnswer> {
    read_toml::<InviteAnswerFile>(invites_path())
        .unwrap_or_default()
        .answers
}

pub(crate) fn save_invite_answers(answers: &[InviteAnswer]) {
    save_invite_answers_at(invites_path(), answers);
}

/// The invitations whose automatic archiving was undone, by Message-ID,
/// newest last.
pub(crate) fn load_invite_undos() -> Vec<String> {
    load_invite_undos_at(invites_path())
}

pub(crate) fn save_invite_undos(undone: &[String]) {
    save_invite_undos_at(invites_path(), undone);
}

// Each list is saved without touching the other one in the same file.

fn save_invite_answers_at(path: Option<PathBuf>, answers: &[InviteAnswer]) {
    let kept = answers.len().saturating_sub(INVITE_ANSWER_LIMIT);
    let mut file = read_toml::<InviteAnswerFile>(path.clone()).unwrap_or_default();
    file.answers = answers[kept..].to_vec();
    save_remembered(path, &file, "invitation answers");
}

fn load_invite_undos_at(path: Option<PathBuf>) -> Vec<String> {
    read_toml::<InviteAnswerFile>(path)
        .unwrap_or_default()
        .undone
}

fn save_invite_undos_at(path: Option<PathBuf>, undone: &[String]) {
    let kept = undone.len().saturating_sub(INVITE_UNDO_LIMIT);
    let mut file = read_toml::<InviteAnswerFile>(path.clone()).unwrap_or_default();
    file.undone = undone[kept..].to_vec();
    save_remembered(path, &file, "invitation undos");
}

/// How many answered receipt requests are remembered, oldest dropped
/// first. The server keeps its own mark where it can (`$MDNSent`); this
/// covers the accounts that keep none, and the moment before a sync.
const RECEIPT_ANSWER_LIMIT: usize = 1000;

/// A request for a read receipt (#520) that was answered, so it is not
/// asked about again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReceiptAnswer {
    /// The Message-ID of the message that asked, bare.
    pub(crate) key: String,
    /// Whether a receipt was sent; false when the request was ignored.
    #[serde(default)]
    pub(crate) sent: bool,
    /// Unix seconds of the answer.
    #[serde(default)]
    pub(crate) at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct ReceiptAnswerFile {
    #[serde(default)]
    answers: Vec<ReceiptAnswer>,
}

fn receipts_path() -> Option<PathBuf> {
    config_file("receipts.toml")
}

/// The receipt requests answered, newest last.
pub(crate) fn load_receipts() -> Vec<ReceiptAnswer> {
    read_toml::<ReceiptAnswerFile>(receipts_path())
        .unwrap_or_default()
        .answers
}

pub(crate) fn save_receipts(answers: &[ReceiptAnswer]) {
    let kept = answers.len().saturating_sub(RECEIPT_ANSWER_LIMIT);
    let file = ReceiptAnswerFile {
        answers: answers[kept..].to_vec(),
    };
    save_remembered(receipts_path(), &file, "sent receipts");
}

/// How many sent messages waiting for a receipt, and how many receipts
/// that came back, are remembered, oldest dropped first.
const READ_BY_LIMIT: usize = 2000;

/// A read receipt that came back (#520): the message `key` was shown to
/// `by` at `at`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReadBy {
    /// The Message-ID of the message read, bare.
    pub(crate) key: String,
    /// The address it was shown to.
    #[serde(default)]
    pub(crate) by: String,
    /// Unix seconds.
    #[serde(default)]
    pub(crate) at: i64,
}

/// The mail sent that asked for a read receipt, and the receipts that
/// came back. The receipt mail itself is filed away once it is read, so
/// this is the only record of it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReadByFile {
    /// Message-IDs, bare, newest last.
    #[serde(default)]
    pub(crate) asked: Vec<String>,
    /// Newest last.
    #[serde(default)]
    pub(crate) read: Vec<ReadBy>,
}

fn read_by_path() -> Option<PathBuf> {
    config_file("read_by.toml")
}

pub(crate) fn load_read_by() -> ReadByFile {
    read_toml::<ReadByFile>(read_by_path()).unwrap_or_default()
}

pub(crate) fn save_read_by(file: &ReadByFile) {
    let asked = file.asked.len().saturating_sub(READ_BY_LIMIT);
    let read = file.read.len().saturating_sub(READ_BY_LIMIT);
    let file = ReadByFile {
        asked: file.asked[asked..].to_vec(),
        read: file.read[read..].to_vec(),
    };
    save_remembered(read_by_path(), &file, "returned receipts");
}

/// An unchecked OpenPGP key the user chose to encrypt to anyway. The address
/// goes with the fingerprint, so a different key turning up for the address
/// asks again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AcceptedKey {
    /// Lowercased.
    pub(crate) addr: String,
    pub(crate) fingerprint: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct AcceptedKeysFile {
    #[serde(default)]
    pub(super) keys: Vec<AcceptedKey>,
}

fn accepted_keys_path() -> Option<PathBuf> {
    config_file("accepted_keys.toml")
}

/// The keys **Send Anyway** was answered for.
pub(crate) fn load_accepted_keys() -> Vec<AcceptedKey> {
    read_toml::<AcceptedKeysFile>(accepted_keys_path())
        .unwrap_or_default()
        .keys
}

/// Remember these keys beside those already accepted. Who someone writes to
/// encrypted stays owner-only.
pub(crate) fn accept_keys(new: &[AcceptedKey]) {
    let mut keys = load_accepted_keys();
    for key in new {
        if !keys.contains(key) {
            keys.push(key.clone());
        }
    }
    let file = AcceptedKeysFile { keys };
    save_private_toml(accepted_keys_path(), &file, "accepted_keys.toml", true);
}

/// Keep only the accepted keys `keep` says to: Send asks about the others again.
pub(crate) fn retain_accepted_keys(keep: impl Fn(&AcceptedKey) -> bool) {
    let mut keys = load_accepted_keys();
    keys.retain(keep);
    let file = AcceptedKeysFile { keys };
    save_private_toml(accepted_keys_path(), &file, "accepted_keys.toml", true);
}

/// How many found-event choices are remembered, oldest dropped first. A
/// message whose choice has been forgotten simply offers its event again.
const FOUND_EVENT_LIMIT: usize = 1000;

/// What became of the event found in a message: put away with ✕, added to
/// a calendar, or handed to the calendar application as a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum FoundMark {
    Dismissed,
    Added,
    Opened,
}

/// One message's found-event choice, so the bar keeps it after a restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FoundEventMark {
    /// The message's Message-ID, bare (see `found_key` in the reader).
    pub(crate) key: String,
    pub(crate) mark: FoundMark,
    /// Unix seconds.
    #[serde(default)]
    pub(crate) at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct FoundEventFile {
    #[serde(default)]
    marks: Vec<FoundEventMark>,
}

fn found_events_path() -> Option<PathBuf> {
    config_file("found_events.toml")
}

/// The found-event choices, newest last.
pub(crate) fn load_found_marks() -> Vec<FoundEventMark> {
    load_found_marks_at(found_events_path())
}

pub(crate) fn save_found_marks(marks: &[FoundEventMark]) {
    save_found_marks_at(found_events_path(), marks);
}

pub(crate) fn load_found_marks_at(path: Option<PathBuf>) -> Vec<FoundEventMark> {
    read_toml::<FoundEventFile>(path).unwrap_or_default().marks
}

pub(crate) fn save_found_marks_at(path: Option<PathBuf>, marks: &[FoundEventMark]) {
    let kept = marks.len().saturating_sub(FOUND_EVENT_LIMIT);
    let file = FoundEventFile {
        marks: marks[kept..].to_vec(),
    };
    save_remembered(path, &file, "found event marks");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The found-event choices are capped like the other remembered
    /// answers: the oldest go first.
    #[test]
    fn found_marks_are_capped_oldest_first() {
        let dir = std::env::temp_dir().join(format!("hylki-found-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = Some(dir.join("found_events.toml"));
        let marks: Vec<FoundEventMark> = (0..FOUND_EVENT_LIMIT + 5)
            .map(|i| FoundEventMark {
                key: format!("m{i}@example.org"),
                mark: FoundMark::Dismissed,
                at: i as i64,
            })
            .collect();
        save_found_marks_at(path.clone(), &marks);
        let back = load_found_marks_at(path);
        assert_eq!(back.len(), FOUND_EVENT_LIMIT);
        assert_eq!(back[0].key, "m5@example.org");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn answer(key: &str) -> InviteAnswer {
        InviteAnswer {
            account: 1,
            key: key.to_string(),
            status: "ACCEPTED".to_string(),
            at: 1,
            summary: "Standup".to_string(),
            sequence: None,
            start: None,
            end: None,
            all_day: None,
            source_message_id: String::new(),
            source_path: String::new(),
            source_uid: 0,
        }
    }

    #[test]
    fn answer_source_fields_round_trip_and_old_records_remain_readable() {
        let legacy: InviteAnswerFile =
            toml::from_str("[[answers]]\naccount = 1\nkey = 'event-7'\nstatus = 'DECLINED'\n")
                .unwrap();
        assert!(legacy.answers[0].source_message_id.is_empty());
        assert_eq!(legacy.answers[0].source_uid, 0);
        let mut current = answer("event-7");
        assert_eq!(legacy.answers[0].sequence, None);
        assert_eq!(legacy.answers[0].start, None);
        current.sequence = Some(2);
        current.start = Some(1_800_000_000);
        current.end = Some(1_800_003_600);
        current.all_day = Some(false);
        current.source_message_id = "m@example.org".into();
        current.source_path = "INBOX".into();
        current.source_uid = 7;
        let encoded = toml::to_string(&InviteAnswerFile {
            answers: vec![current.clone()],
            undone: Vec::new(),
        })
        .unwrap();
        let loaded: InviteAnswerFile = toml::from_str(&encoded).unwrap();
        assert_eq!(loaded.answers, [current]);
    }

    #[test]
    fn explicit_sequence_zero_and_answered_times_survive_round_trip() {
        let mut current = answer("zero-version");
        current.sequence = Some(0);
        current.start = Some(1_800_000_000);
        current.end = Some(1_800_003_600);
        current.all_day = Some(false);
        let encoded = toml::to_string(&current).unwrap();
        assert!(encoded.contains("sequence = 0"));
        let loaded: InviteAnswer = toml::from_str(&encoded).unwrap();
        assert_eq!(loaded, current);
    }

    /// The undo set lives in invites.toml beside the answers: a file
    /// written before it existed still reads, and saving either list keeps
    /// the other.
    #[test]
    fn undone_invites_are_kept_beside_the_answers() {
        let dir = std::env::temp_dir().join(format!("hylki-invite-undos-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = Some(dir.join("invites.toml"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("invites.toml"),
            "[[answers]]\nkey = \"old@example.org\"\nstatus = \"DECLINED\"\n",
        )
        .unwrap();
        assert!(load_invite_undos_at(path.clone()).is_empty());

        save_invite_undos_at(path.clone(), &["one@example.org".to_string()]);
        save_invite_answers_at(
            path.clone(),
            &[answer("old@example.org"), answer("new@example.org")],
        );
        assert_eq!(load_invite_undos_at(path.clone()), ["one@example.org"]);
        let answers = read_toml::<InviteAnswerFile>(path.clone()).unwrap().answers;
        assert_eq!(answers.len(), 2);

        save_invite_undos_at(
            path.clone(),
            &["one@example.org".to_string(), "two@example.org".to_string()],
        );
        assert_eq!(
            read_toml::<InviteAnswerFile>(path.clone())
                .unwrap()
                .answers
                .len(),
            2
        );
        assert_eq!(
            load_invite_undos_at(path),
            ["one@example.org", "two@example.org"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// These files name people, meetings and lists, so they are readable by
    /// their owner only, whatever the umask.
    #[cfg(unix)]
    #[test]
    fn remembered_answers_are_written_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("hylki-remembered-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("invites.toml");
        save_invite_answers_at(Some(path.clone()), &[answer("a@example.org")]);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
