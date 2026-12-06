//! Saving an invitation answer in the user's own Google calendar too (the
//! invite-answer-sync design, "Change on 2026-11-13"): Hylki has already
//! emailed the REPLY, so this is best effort, and the line written carries
//! SCHEDULE-AGENT=CLIENT so Google doesn't send a reply of its own.
//!
//! Everything here blocks on Evolution Data Server: it runs on a worker
//! thread, within one deadline, and hands back an [`Outcome`] for the UI
//! thread's notice.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use crate::calendar::{
    my_partstat, own_google_calendar, with_my_partstat, CalendarInfo, CalendarStore, EventScope,
};
use crate::i18n::i18n;
use crate::models::Rsvp;

/// How long an answer waits for its meeting to reach the calendar.
pub(crate) const BUDGET: Duration = Duration::from_secs(30);
/// How often the calendar is asked again while waiting.
pub(crate) const POLL: Duration = Duration::from_secs(1);

/// The time, and a way to pass it: the real clock, or a test's.
pub(crate) trait Clock {
    fn now(&self) -> Instant;
    fn sleep(&self, d: Duration);
}

/// The wall clock.
pub(crate) struct RealClock;

impl Clock for RealClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// One answer to give.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Request {
    /// The mail account's own address: what its Google calendar is named
    /// after.
    pub(crate) account_address: String,
    /// Every address the account answers to, lowercased: the user's
    /// ATTENDEE line is the one with one of these.
    pub(crate) addresses: Vec<String>,
    pub(crate) uid: String,
    /// The email is about one occurrence (it carries a RECURRENCE-ID).
    pub(crate) occurrence: bool,
    /// The email's calendar part, as it arrived.
    pub(crate) ics: String,
    /// ACCEPTED, TENTATIVE or DECLINED.
    pub(crate) partstat: String,
}

/// Where the calendar stands once the answer has been emailed. Only the
/// notice depends on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The account has no Google calendar of its own, or the user isn't on
    /// the event's guest list there: the email alone carries the answer.
    NoCalendar,
    /// Saved on the event, or the event held this answer already.
    Saved,
    /// The calendar is offline, or the meeting isn't in it yet: it shows the
    /// answer once the meeting syncs. Nothing was written.
    Later,
    /// The calendar list, a read or the save failed, or the calendar didn't
    /// answer in time. Logged, not shown.
    Failed(String),
}

/// How the save waits: on `clock`, until `deadline` (clock time) for the
/// meeting to reach the calendar; in real time, at most `limit` for the
/// whole lookup however slow the calendar is.
pub(crate) struct Waits {
    pub(crate) clock: Arc<dyn Clock + Send + Sync>,
    pub(crate) deadline: Instant,
    pub(crate) limit: Duration,
}

impl Waits {
    /// The app's: the wall clock, [`BUDGET`] from now.
    pub(crate) fn real() -> Self {
        Self {
            clock: Arc::new(RealClock),
            deadline: Instant::now() + BUDGET,
            limit: BUDGET,
        }
    }
}

/// What is logged when something in Hylki broke rather than the calendar.
pub(crate) fn internal_error() -> String {
    i18n("something went wrong in Hylki")
}

/// Keep the entire read/modify cycle ordered, even after its caller times
/// out. Series and occurrence writes share a lane because a series save also
/// modifies detached occurrences. Weak entries do not retain finished events.
#[derive(Default)]
struct SaveLane {
    issued: AtomicU64,
    writing: Mutex<u64>,
    ready: Condvar,
}

/// Advance the queue even if a calendar call panics. Holding this guard
/// through the write prevents a timed-out completion overtaking its successor.
struct SaveTurn<'a> {
    next: MutexGuard<'a, u64>,
    ready: &'a Condvar,
}

impl Drop for SaveTurn<'_> {
    fn drop(&mut self) {
        *self.next += 1;
        self.ready.notify_all();
    }
}

type SaveKey = (usize, String, String);

fn save_lane(store: &Arc<dyn CalendarStore>, source: String, uid: String) -> Arc<SaveLane> {
    static LANES: OnceLock<Mutex<HashMap<SaveKey, Weak<SaveLane>>>> = OnceLock::new();
    let mut lanes = LANES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    lanes.retain(|_, lane| lane.strong_count() > 0);
    // The app shares one store across saves. Including its identity keeps
    // independent stores (including test calendars) independent too.
    let key = (Arc::as_ptr(store) as *const () as usize, source, uid);
    if let Some(lane) = lanes.get(&key).and_then(Weak::upgrade) {
        return lane;
    }
    let lane = Arc::new(SaveLane::default());
    lanes.insert(key, Arc::downgrade(&lane));
    lane
}

/// Save `req` in the account's own Google calendar among `infos`, if it has
/// one. `infos` is Err when the calendar list couldn't be read. A panic
/// anywhere comes back as `Failed`.
pub(crate) fn answer(
    store: Arc<dyn CalendarStore>,
    infos: Result<Vec<CalendarInfo>, String>,
    req: Request,
    waits: Waits,
) -> Outcome {
    // The whole save runs on a thread of its own, bounded by the budget, so
    // a stalled calendar never holds the caller (the answer's in-flight slot
    // and its notice). A call already in flight when the deadline passes is
    // left to its own D-Bus timeout; the work after it is skipped.
    let source = infos
        .as_ref()
        .ok()
        .and_then(|infos| own_google_calendar(infos, &req.account_address))
        .map(|calendar| calendar.uid.clone())
        .unwrap_or_default();
    let lane = save_lane(&store, source, req.uid.clone());
    let version = lane.issued.fetch_add(1, Ordering::SeqCst);
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = cancelled.clone();
    let (tx, rx) = mpsc::channel();
    let limit = waits.limit;
    std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let mut next = lane.writing.lock().unwrap_or_else(|e| e.into_inner());
            while *next != version {
                next = lane.ready.wait(next).unwrap_or_else(|e| e.into_inner());
            }
            let _turn = SaveTurn {
                next,
                ready: &lane.ready,
            };
            let stale = || worker_cancelled.load(Ordering::SeqCst);
            if stale() {
                return Outcome::Later;
            }
            answer_unguarded(store, infos, req, waits, stale)
        }))
        .unwrap_or_else(|_| Outcome::Failed(internal_error()));
        let _ = tx.send(outcome);
    });
    match rx.recv_timeout(limit) {
        Ok(outcome) => outcome,
        Err(RecvTimeoutError::Timeout) => {
            cancelled.store(true, Ordering::SeqCst);
            Outcome::Failed("the calendar didn't answer in time".to_string())
        }
        Err(RecvTimeoutError::Disconnected) => Outcome::Failed(internal_error()),
    }
}

fn answer_unguarded(
    store: Arc<dyn CalendarStore>,
    infos: Result<Vec<CalendarInfo>, String>,
    req: Request,
    waits: Waits,
    stale: impl Fn() -> bool,
) -> Outcome {
    let infos = match infos {
        Ok(infos) => infos,
        Err(e) => return Outcome::Failed(e),
    };
    let Some(calendar) = own_google_calendar(&infos, &req.account_address) else {
        return Outcome::NoCalendar;
    };
    let source = calendar.uid.clone();
    let started = Instant::now();
    let expired = || stale() || started.elapsed() >= waits.limit;

    let found = find(
        store.as_ref(),
        &source,
        &req,
        waits.clock.as_ref(),
        waits.deadline,
    );
    if expired() {
        return Outcome::Failed("the calendar didn't answer in time".to_string());
    }
    let event = match found {
        Found::Event(event) => event,
        Found::Offline | Found::Missing => return Outcome::Later,
        Found::Error(e) => return Outcome::Failed(e),
    };
    let Ok(changed) = with_my_partstat(&event, &req.addresses, &req.partstat) else {
        // Invited as a group or another address: there is no line of the
        // user's to save the answer on.
        return Outcome::NoCalendar;
    };
    // The calendar holds this answer already (given on the phone, say):
    // nothing is written and nothing else of the series is touched.
    if holds(&event, &req.addresses, &req.partstat) {
        return Outcome::Saved;
    }
    // Offline, a save only reaches the local copy, and the wait may have
    // been long: the meeting syncs the answer from the organizer instead.
    if expired() {
        return Outcome::Failed("the calendar didn't answer in time".to_string());
    }
    match store.online(&source) {
        Ok(true) => {}
        Ok(false) => return Outcome::Later,
        Err(e) => return Outcome::Failed(e),
    }
    let scope = if req.occurrence {
        EventScope::This
    } else {
        EventScope::All
    };
    if expired() {
        return Outcome::Failed("the calendar didn't answer in time".to_string());
    }
    if let Err(e) = store.modify(&source, &changed, scope) {
        return Outcome::Failed(e);
    }
    if scope == EventScope::All {
        update_exceptions(store.as_ref(), &source, &req, &expired);
    }
    Outcome::Saved
}

/// What the lookup came to.
enum Found {
    Event(String),
    Offline,
    /// Not in the calendar by the deadline.
    Missing,
    Error(String),
}

/// Whether the calendar can deliver an answer now, and the event to answer:
/// looked up, and if it isn't there, refreshed and looked up every [`POLL`]
/// until `deadline`.
fn find(
    store: &dyn CalendarStore,
    source: &str,
    req: &Request,
    clock: &dyn Clock,
    deadline: Instant,
) -> Found {
    match store.online(source) {
        Ok(true) => {}
        Ok(false) => return Found::Offline,
        Err(e) => return Found::Error(e),
    }
    let mut found = match lookup(store, source, req, deadline) {
        Ok(found) => found,
        Err(e) => return Found::Error(e),
    };
    if found.is_none() {
        if let Err(e) = store.refresh(source) {
            // Only "not queued" (Power Saver, a metered network): the
            // calendar may still sync on its own within the wait.
            tracing::info!("calendar: refresh of {source} refused: {e}");
        }
    }
    while found.is_none() {
        let now = clock.now();
        if now >= deadline {
            return Found::Missing;
        }
        clock.sleep(POLL.min(deadline - now));
        found = match lookup(store, source, req, deadline) {
            Ok(found) => found,
            Err(e) => return Found::Error(e),
        };
    }
    found.map_or(Found::Missing, Found::Event)
}

/// The event to answer: the series, or the one occurrence the email is
/// about. Ok(None) while it isn't in the calendar.
///
/// A calendar invited to only some occurrences holds those and no series,
/// and hands one of them back for the series. A series answer must not land
/// on it, so for a series email that is "not there". For an occurrence email
/// it is the stored instance itself when it is the one asked about; another
/// instance only says how the calendar writes times, and the one asked
/// about must then be stored too (it can't be made from an instance).
fn lookup(
    store: &dyn CalendarStore,
    source: &str,
    req: &Request,
    deadline: Instant,
) -> Result<Option<String>, String> {
    event_for(store, source, &req.uid, req.occurrence, &req.ics, deadline)
}

/// The VEVENT an invitation email is about, in the calendar `source`: the
/// series of `uid`, or, when `occurrence`, the one occurrence the email's
/// calendar part `ics` names. Ok(None) while it isn't there. Shared by the
/// answer and the sweep, so both read a lone stored instance alike (see
/// [`lookup`]).
pub(crate) fn event_for(
    store: &dyn CalendarStore,
    source: &str,
    uid: &str,
    occurrence: bool,
    ics: &str,
    deadline: Instant,
) -> Result<Option<String>, String> {
    let Some(master) = store.get(source, uid, None)? else {
        return Ok(None);
    };
    let lone = is_occurrence(&master);
    if !occurrence {
        return Ok((!lone).then_some(master));
    }
    let rid = crate::mail::invite::rid_for_master(ics, &master)
        .ok_or_else(|| i18n("can't tell which occurrence of the meeting this is"))?;
    if !lone {
        return store.get_occurrence(source, uid, &rid, deadline);
    }
    if recurrence_id_of(&master).is_some_and(|r| r.eq_ignore_ascii_case(&rid)) {
        return Ok(Some(master));
    }
    store.get(source, uid, Some(&rid))
}

/// The RECURRENCE-ID value of an occurrence.
fn recurrence_id_of(vevent: &str) -> Option<String> {
    vevent
        .lines()
        .find(|line| is_recurrence_id_line(line))
        .and_then(|line| line.trim_end().rsplit_once(':'))
        .map(|(_, value)| value.trim().to_string())
}

fn is_recurrence_id_line(line: &str) -> bool {
    line.get(..13)
        .is_some_and(|name| name.eq_ignore_ascii_case("RECURRENCE-ID"))
        && matches!(line.as_bytes().get(13), Some(b':' | b';'))
}

/// Whether a VEVENT is one occurrence (it has a RECURRENCE-ID).
fn is_occurrence(vevent: &str) -> bool {
    vevent.lines().any(is_recurrence_id_line)
}

/// A series answer reaches the occurrences stored on their own too, as
/// Calendar's "All Events" does: each one that lists the user, one at a
/// time. The series is already saved; a failure here is logged, not
/// reported.
fn update_exceptions(
    store: &dyn CalendarStore,
    source: &str,
    req: &Request,
    expired: &dyn Fn() -> bool,
) {
    let exceptions = match store.exceptions(source, &req.uid) {
        Ok(list) => list,
        Err(e) => {
            tracing::warn!("calendar: listing occurrences of {}: {e}", req.uid);
            return;
        }
    };
    for exception in exceptions {
        // Out of time: the series itself is saved, and a later answer or
        // sync can finish the occurrences. Don't write past the deadline.
        if expired() {
            tracing::warn!(
                "calendar: leaving some occurrences of {} unsaved: out of time",
                req.uid
            );
            return;
        }
        if my_partstat(&exception, &req.addresses).is_none()
            || holds(&exception, &req.addresses, &req.partstat)
        {
            continue;
        }
        let saved = with_my_partstat(&exception, &req.addresses, &req.partstat)
            .and_then(|changed| store.modify(source, &changed, EventScope::This));
        if let Err(e) = saved {
            tracing::warn!("calendar: answering an occurrence of {}: {e}", req.uid);
        }
    }
}

/// Whether the user's ATTENDEE line in `vevent` has `partstat` already.
fn holds(vevent: &str, addresses: &[String], partstat: &str) -> bool {
    my_partstat(vevent, addresses).is_some_and(|p| p.eq_ignore_ascii_case(partstat))
}

/// What a click on an answer comes to while its invitation may be being
/// saved in the calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Click {
    /// Nothing is running: email it, archive, and start the save.
    Start,
    /// The answer given last, again: ignored, so it isn't emailed twice.
    Same,
    /// A different answer while a save runs: email it now; it is saved once
    /// the running save finishes (only the newest such answer is).
    Queued,
}

/// The invitations whose answer is being saved in the calendar, by the
/// account the message is in and the meeting's key: the answer given last,
/// and the newest one waiting for the running save. The same meeting in two
/// accounts (two of the user's addresses invited) is two answers, each with
/// its own email, archive and save.
#[derive(Debug, Default)]
pub(crate) struct InFlight(HashMap<(u32, String), Running>);

#[derive(Debug)]
struct Running {
    latest: Rsvp,
    next: Option<(Rsvp, Request)>,
}

impl InFlight {
    /// A click on `rsvp` for the invitation `key` in `account`, whose save
    /// would be `req`.
    pub(crate) fn click(&mut self, account: u32, key: &str, rsvp: Rsvp, req: &Request) -> Click {
        let id = (account, key.to_string());
        match self.0.get_mut(&id) {
            None => {
                self.0.insert(
                    id,
                    Running {
                        latest: rsvp,
                        next: None,
                    },
                );
                Click::Start
            }
            Some(running) if running.latest == rsvp => Click::Same,
            Some(running) => {
                running.latest = rsvp;
                running.next = Some((rsvp, req.clone()));
                Click::Queued
            }
        }
    }

    /// The running save of `key` in `account` finished: the answer to save
    /// next, if one was given meanwhile (it stays in flight), else it is
    /// done.
    pub(crate) fn done(&mut self, account: u32, key: &str) -> Option<(Rsvp, Request)> {
        let id = (account, key.to_string());
        let next = self.0.get_mut(&id)?.next.take();
        if next.is_none() {
            self.0.remove(&id);
        }
        next
    }

    /// Whether an answer to `key` in `account` is being saved.
    pub(crate) fn contains(&self, account: u32, key: &str) -> bool {
        self.0.contains_key(&(account, key.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::{FakeOp, FakeStore};
    use crate::models::Rsvp;

    const SOURCE: &str = "google-own";
    const ME: &str = "me@example.org";

    fn own_calendar() -> Vec<CalendarInfo> {
        vec![CalendarInfo {
            uid: SOURCE.to_string(),
            collection_backend: Some("google".to_string()),
            collection_identity: Some(ME.to_string()),
            calendar_id: Some(ME.to_string()),
            writable: true,
        }]
    }

    fn request(occurrence: bool, ics: &str) -> Request {
        Request {
            account_address: ME.to_string(),
            addresses: vec![ME.to_string()],
            uid: "meeting-1@example.net".to_string(),
            occurrence,
            ics: ics.to_string(),
            partstat: "ACCEPTED".to_string(),
        }
    }

    fn series(attendees: &str) -> String {
        format!(
            "BEGIN:VEVENT\r\nUID:meeting-1@example.net\r\nSEQUENCE:2\r\n\
             DTSTART:20261103T150000Z\r\nDTEND:20261103T160000Z\r\n\
             RRULE:FREQ=WEEKLY\r\nSUMMARY:Planning\r\n\
             ORGANIZER:mailto:organizer@example.net\r\n{attendees}END:VEVENT\r\n"
        )
    }

    fn exception(rid: &str, attendees: &str) -> String {
        format!(
            "BEGIN:VEVENT\r\nUID:meeting-1@example.net\r\nRECURRENCE-ID:{rid}\r\n\
             DTSTART:{rid}\r\nSUMMARY:Planning\r\n\
             ORGANIZER:mailto:organizer@example.net\r\n{attendees}END:VEVENT\r\n"
        )
    }

    const MINE: &str = "ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:me@example.org\r\n";
    const OTHERS: &str = "ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:team@example.net\r\n";

    /// An invitation email about the occurrence at `rid` (written in a
    /// named zone, unlike the UTC series).
    fn occurrence_email() -> String {
        "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:meeting-1@example.net\r\n\
         RECURRENCE-ID;TZID=Europe/Paris:20261110T160000\r\n\
         DTSTART;TZID=Europe/Paris:20261110T160000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            .to_string()
    }

    /// The user's ATTENDEE line in a written event, unfolded.
    fn my_line(ics: &str) -> String {
        ics.replace("\r\n ", "")
            .lines()
            .find(|l| l.starts_with("ATTENDEE") && l.ends_with(ME))
            .unwrap_or_default()
            .to_string()
    }

    /// Every written event: the organizer and the user's line say Hylki
    /// sends the reply, and no other line does.
    fn assert_client_scheduled(ics: &str) {
        assert!(
            my_line(ics).contains(";SCHEDULE-AGENT=CLIENT"),
            "{}",
            my_line(ics)
        );
        let unfolded = ics.replace("\r\n ", "");
        assert!(
            unfolded.contains("\nORGANIZER;SCHEDULE-AGENT=CLIENT:mailto:organizer@example.net\r\n"),
            "{unfolded}"
        );
        assert_eq!(unfolded.matches("SCHEDULE-AGENT").count(), 2, "{unfolded}");
    }

    /// A clock that moves only when slept on.
    struct TestClock {
        now: Mutex<Instant>,
        slept: Mutex<Duration>,
    }

    impl TestClock {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                now: Mutex::new(Instant::now()),
                slept: Mutex::new(Duration::ZERO),
            })
        }
        fn slept(&self) -> Duration {
            *self.slept.lock().unwrap()
        }
    }

    impl Clock for TestClock {
        fn now(&self) -> Instant {
            *self.now.lock().unwrap()
        }
        fn sleep(&self, d: Duration) {
            *self.now.lock().unwrap() += d;
            *self.slept.lock().unwrap() += d;
        }
    }

    /// Waits on `clock`, with a real-time bound no test reaches.
    fn waits(clock: &Arc<TestClock>) -> Waits {
        Waits {
            clock: clock.clone(),
            deadline: clock.now() + BUDGET,
            limit: Duration::from_secs(20),
        }
    }

    /// A [`FakeStore`] with what it can't script: answers of `online` in
    /// turn, slow or panicking calls, and a series read that hands back
    /// something else (as EDS's fallback to the first VEVENT does).
    #[derive(Default)]
    struct Scripted {
        inner: FakeStore,
        online: Mutex<Vec<bool>>,
        get_takes: Duration,
        modify_takes: Duration,
        series_read: Option<String>,
        modify_panics: bool,
        modify_gate: Option<(mpsc::SyncSender<()>, Mutex<mpsc::Receiver<()>>)>,
    }

    impl CalendarStore for Scripted {
        fn online(&self, source_uid: &str) -> Result<bool, String> {
            let mut answers = self.online.lock().unwrap();
            if answers.is_empty() {
                self.inner.online(source_uid)
            } else {
                Ok(answers.remove(0))
            }
        }
        fn refresh(&self, source_uid: &str) -> Result<(), String> {
            self.inner.refresh(source_uid)
        }
        fn get(
            &self,
            source_uid: &str,
            uid: &str,
            rid: Option<&str>,
        ) -> Result<Option<String>, String> {
            std::thread::sleep(self.get_takes);
            match (&self.series_read, rid) {
                (Some(text), None) => Ok(Some(text.clone())),
                _ => self.inner.get(source_uid, uid, rid),
            }
        }
        fn exceptions(&self, source_uid: &str, uid: &str) -> Result<Vec<String>, String> {
            self.inner.exceptions(source_uid, uid)
        }
        fn modify(&self, source_uid: &str, ics: &str, scope: EventScope) -> Result<(), String> {
            if ics.contains("PARTSTAT=ACCEPTED") {
                if let Some((entered, release)) = &self.modify_gate {
                    entered.send(()).unwrap();
                    release.lock().unwrap().recv().unwrap();
                }
            }
            std::thread::sleep(self.modify_takes);
            if self.modify_panics {
                panic!("a bug in the save");
            }
            self.inner.modify(source_uid, ics, scope)
        }
    }

    fn run_on(
        store: Arc<dyn CalendarStore>,
        infos: Result<Vec<CalendarInfo>, String>,
        req: Request,
        waits: Waits,
    ) -> Outcome {
        answer(store, infos, req, waits)
    }

    fn run(store: &Arc<FakeStore>, infos: &[CalendarInfo], req: &Request) -> Outcome {
        let clock = TestClock::new();
        run_on(
            store.clone(),
            Ok(infos.to_vec()),
            req.clone(),
            waits(&clock),
        )
    }

    fn fake(store: FakeStore) -> Arc<FakeStore> {
        Arc::new(store)
    }

    #[test]
    fn no_calendar_leaves_the_answer_to_the_email() {
        let store = fake(FakeStore::new().with_event(SOURCE, &series(MINE)));
        // A Google calendar of someone else's account is not the user's own.
        let mut infos = own_calendar();
        infos[0].collection_identity = Some("other@example.org".to_string());
        for infos in [Vec::new(), infos] {
            assert_eq!(
                run(&store, &infos, &request(false, "")),
                Outcome::NoCalendar
            );
        }
        assert!(store.calls().is_empty(), "no calendar is touched");
    }

    #[test]
    fn an_unreadable_calendar_list_is_a_failure() {
        let store = fake(FakeStore::new().with_event(SOURCE, &series(MINE)));
        let clock = TestClock::new();
        let outcome = run_on(
            store.clone(),
            Err("the calendar list didn't answer".to_string()),
            request(false, ""),
            waits(&clock),
        );
        assert_eq!(
            outcome,
            Outcome::Failed("the calendar list didn't answer".to_string())
        );
        assert!(store.calls().is_empty());
    }

    #[test]
    fn timed_out_save_cannot_overwrite_a_newer_answer() {
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let store = Arc::new(Scripted {
            inner: FakeStore::new().with_event(SOURCE, &series(MINE)),
            modify_gate: Some((entered_tx, Mutex::new(release_rx))),
            ..Default::default()
        });
        let old_store = store.clone();
        let old = std::thread::spawn(move || {
            let clock = TestClock::new();
            let mut budget = waits(&clock);
            budget.limit = Duration::from_millis(100);
            run_on(old_store, Ok(own_calendar()), request(false, ""), budget)
        });
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(old.join().unwrap(), Outcome::Failed(_)));
        // A save that times out while queued must never write later either.
        let clock = TestClock::new();
        let mut queued = request(false, "");
        queued.partstat = "TENTATIVE".into();
        let mut queued_budget = waits(&clock);
        queued_budget.limit = Duration::from_millis(25);
        assert!(matches!(
            run_on(store.clone(), Ok(own_calendar()), queued, queued_budget),
            Outcome::Failed(_)
        ));
        let new_store = store.clone();
        let (done_tx, done_rx) = mpsc::channel();
        let newer = std::thread::spawn(move || {
            let clock = TestClock::new();
            let mut req = request(false, "");
            req.partstat = "DECLINED".into();
            let result = run_on(new_store, Ok(own_calendar()), req, waits(&clock));
            done_tx.send(result.clone()).unwrap();
            result
        });
        // The older write is still in EDS. A newer write must wait for it.
        let premature = done_rx.recv_timeout(Duration::from_millis(100));
        release_tx.send(()).unwrap();
        assert_eq!(newer.join().unwrap(), Outcome::Saved);
        assert!(
            premature.is_err(),
            "newer save overtook an outstanding write"
        );
        assert_eq!(calendar_answer(&store.inner).as_deref(), Some("DECLINED"));
        assert!(!store.inner.modified().iter().any(|saved| my_partstat(
            &saved.ics,
            &[ME.to_string()]
        )
        .as_deref()
            == Some("TENTATIVE")));
    }

    #[test]
    fn own_calendar_writes_partstat_for_the_client() {
        let store = fake(FakeStore::new().with_event(SOURCE, &series(MINE)));
        assert_eq!(
            run(&store, &own_calendar(), &request(false, "")),
            Outcome::Saved
        );
        let saved = store.modified();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].scope, EventScope::All);
        assert_eq!(
            my_partstat(&saved[0].ics, &[ME.to_string()]).as_deref(),
            Some("ACCEPTED")
        );
        assert_client_scheduled(&saved[0].ics);
        assert!(saved[0].ics.contains("SEQUENCE:2\r\n"));
        assert!(saved[0]
            .ics
            .contains("ORGANIZER;SCHEDULE-AGENT=CLIENT:mailto:organizer@example.net\r\n"));
    }

    #[test]
    fn an_occurrence_is_found_by_its_rid_in_the_series_form() {
        let store = fake(FakeStore::new().with_event(SOURCE, &series(MINE)));
        assert_eq!(
            run(&store, &own_calendar(), &request(true, &occurrence_email())),
            Outcome::Saved
        );
        let saved = store.modified();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].scope, EventScope::This);
        // 16:00 in Paris on 10 November is 15:00 UTC, the series' form.
        assert!(saved[0].ics.contains("RECURRENCE-ID:20261110T150000Z\r\n"));
        assert_eq!(
            my_partstat(&saved[0].ics, &[ME.to_string()]).as_deref(),
            Some("ACCEPTED")
        );
        assert_client_scheduled(&saved[0].ics);
    }

    #[test]
    fn offline_is_for_later() {
        let store = fake(
            FakeStore::new()
                .with_event(SOURCE, &series(MINE))
                .offline(SOURCE),
        );
        assert_eq!(
            run(&store, &own_calendar(), &request(false, "")),
            Outcome::Later
        );
        assert!(store.modified().is_empty());
        assert!(store.gets().is_empty());
    }

    #[test]
    fn going_offline_during_the_lookup_is_for_later_and_writes_nothing() {
        let store = Arc::new(Scripted {
            inner: FakeStore::new().with_event(SOURCE, &series(MINE)),
            online: Mutex::new(vec![true, false]),
            ..Default::default()
        });
        let clock = TestClock::new();
        let outcome = run_on(
            store.clone(),
            Ok(own_calendar()),
            request(false, ""),
            waits(&clock),
        );
        assert_eq!(outcome, Outcome::Later);
        assert!(store.inner.modified().is_empty());
    }

    #[test]
    fn a_missing_event_is_waited_for_then_left_for_later() {
        let store = fake(FakeStore::new());
        let clock = TestClock::new();
        let outcome = run_on(
            store.clone(),
            Ok(own_calendar()),
            request(false, ""),
            waits(&clock),
        );
        assert_eq!(outcome, Outcome::Later);
        assert_eq!(store.refreshes(), vec![SOURCE.to_string()]);
        assert_eq!(clock.slept(), BUDGET, "waits the whole budget, no more");
        // The first look, then one a second.
        assert_eq!(store.gets().len(), 31);
        assert!(store.modified().is_empty());
    }

    #[test]
    fn a_calendar_that_hangs_is_given_up_on_in_time() {
        let store = Arc::new(Scripted {
            inner: FakeStore::new().with_event(SOURCE, &series(MINE)),
            get_takes: Duration::from_secs(3),
            ..Default::default()
        });
        let clock = TestClock::new();
        let waits = Waits {
            limit: Duration::from_millis(300),
            ..waits(&clock)
        };
        let started = Instant::now();
        let outcome = run_on(store.clone(), Ok(own_calendar()), request(false, ""), waits);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "bounded by the limit"
        );
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
        assert!(store.inner.modified().is_empty());
    }

    /// The deadline covers the whole save, not only the lookup: a calendar
    /// that stalls on the write must not hold the caller (and the answer's
    /// in-flight slot) for minutes.
    #[test]
    fn a_slow_save_is_given_up_on_in_time() {
        let store = Arc::new(Scripted {
            inner: FakeStore::new().with_event(SOURCE, &series(MINE)),
            modify_takes: Duration::from_secs(3),
            ..Default::default()
        });
        let clock = TestClock::new();
        let waits = Waits {
            limit: Duration::from_millis(300),
            ..waits(&clock)
        };
        let started = Instant::now();
        let outcome = run_on(store.clone(), Ok(own_calendar()), request(false, ""), waits);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "bounded by the limit"
        );
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    }

    #[test]
    fn an_event_that_arrives_while_waiting_is_answered() {
        let store = fake(FakeStore::new().appearing_on_refresh(SOURCE, &series(MINE)));
        assert_eq!(
            run(&store, &own_calendar(), &request(false, "")),
            Outcome::Saved
        );
        let saved = store.modified();
        assert_eq!(saved.len(), 1);
        assert_client_scheduled(&saved[0].ics);
    }

    #[test]
    fn a_failed_read_is_a_failure() {
        let store = fake(
            FakeStore::new()
                .with_event(SOURCE, &series(MINE))
                .failing(FakeOp::Get, "Evolution Data Server is not available"),
        );
        assert_eq!(
            run(&store, &own_calendar(), &request(false, "")),
            Outcome::Failed("Evolution Data Server is not available".to_string())
        );
        assert!(store.refreshes().is_empty());
    }

    #[test]
    fn a_series_answer_never_lands_on_a_lone_occurrence() {
        let store = Arc::new(Scripted {
            inner: FakeStore::new(),
            series_read: Some(exception("20261110T150000Z", MINE)),
            ..Default::default()
        });
        let clock = TestClock::new();
        let outcome = run_on(
            store.clone(),
            Ok(own_calendar()),
            request(false, ""),
            waits(&clock),
        );
        assert_eq!(outcome, Outcome::Later);
        assert!(store.inner.modified().is_empty());
    }

    #[test]
    fn a_lone_instance_is_answered_as_that_occurrence() {
        // Invited to one instance of someone's series: the calendar holds
        // that instance and no series, and hands it back for the series.
        let instance = exception("20261110T150000Z", MINE);
        let store = Arc::new(Scripted {
            inner: FakeStore::new(),
            series_read: Some(instance),
            ..Default::default()
        });
        let clock = TestClock::new();
        let outcome = run_on(
            store.clone(),
            Ok(own_calendar()),
            request(true, &occurrence_email()),
            waits(&clock),
        );
        assert_eq!(outcome, Outcome::Saved);
        let saved = store.inner.modified();
        assert_eq!(saved.len(), 1, "one write");
        assert_eq!(saved[0].scope, EventScope::This);
        assert!(saved[0].ics.contains("RECURRENCE-ID:20261110T150000Z\r\n"));
        assert_eq!(
            my_partstat(&saved[0].ics, &[ME.to_string()]).as_deref(),
            Some("ACCEPTED")
        );
        assert_client_scheduled(&saved[0].ics);
    }

    #[test]
    fn another_lone_instance_is_not_made_into_this_one() {
        let store = Arc::new(Scripted {
            inner: FakeStore::new(),
            series_read: Some(exception("20261117T150000Z", MINE)),
            ..Default::default()
        });
        let clock = TestClock::new();
        let outcome = run_on(
            store.clone(),
            Ok(own_calendar()),
            request(true, &occurrence_email()),
            waits(&clock),
        );
        assert_eq!(outcome, Outcome::Later);
        assert!(store.inner.modified().is_empty());
    }

    #[test]
    fn a_panic_is_a_failure() {
        let store = Arc::new(Scripted {
            inner: FakeStore::new().with_event(SOURCE, &series(MINE)),
            modify_panics: true,
            ..Default::default()
        });
        let clock = TestClock::new();
        assert_eq!(
            run_on(store, Ok(own_calendar()), request(false, ""), waits(&clock)),
            Outcome::Failed(internal_error())
        );
    }

    #[test]
    fn not_on_guest_list_leaves_the_answer_to_the_email() {
        let store = fake(FakeStore::new().with_event(SOURCE, &series(OTHERS)));
        assert_eq!(
            run(&store, &own_calendar(), &request(false, "")),
            Outcome::NoCalendar
        );
        assert!(store.modified().is_empty(), "no calendar write");
    }

    #[test]
    fn a_failed_write_is_a_failure() {
        let store = fake(
            FakeStore::new()
                .with_event(SOURCE, &series(MINE))
                .failing(FakeOp::Modify, "the server said no"),
        );
        assert_eq!(
            run(&store, &own_calendar(), &request(false, "")),
            Outcome::Failed("the server said no".to_string())
        );
    }

    #[test]
    fn series_answer_updates_exceptions() {
        let store = fake(
            FakeStore::new()
                .with_event(SOURCE, &series(MINE))
                .with_event(SOURCE, &exception("20261110T150000Z", MINE))
                .with_event(SOURCE, &exception("20261117T150000Z", OTHERS))
                .with_event(SOURCE, &exception("20261124T150000Z", MINE)),
        );
        assert_eq!(
            run(&store, &own_calendar(), &request(false, "")),
            Outcome::Saved
        );
        let saved = store.modified();
        let scopes: Vec<EventScope> = saved.iter().map(|m| m.scope).collect();
        assert_eq!(
            scopes,
            vec![EventScope::All, EventScope::This, EventScope::This],
            "the series, then each occurrence that lists the user"
        );
        assert!(saved[1].ics.contains("RECURRENCE-ID:20261110T150000Z"));
        assert!(saved[2].ics.contains("RECURRENCE-ID:20261124T150000Z"));
        for m in &saved {
            assert_eq!(
                my_partstat(&m.ics, &[ME.to_string()]).as_deref(),
                Some("ACCEPTED")
            );
            assert_client_scheduled(&m.ics);
        }
    }

    const MINE_ACCEPTED: &str = "ATTENDEE;PARTSTAT=ACCEPTED;RSVP=TRUE:mailto:me@example.org\r\n";

    /// Answered on the phone, then again in Hylki with the same answer:
    /// nothing is written, but the calendar holds the answer, so it counts as
    /// saved (Hylki's email still goes; that is the caller's).
    #[test]
    fn the_answer_the_calendar_holds_is_not_written_again() {
        let store = fake(
            FakeStore::new()
                .with_event(SOURCE, &series(MINE_ACCEPTED))
                .with_event(SOURCE, &exception("20261110T150000Z", MINE)),
        );
        assert_eq!(
            run(&store, &own_calendar(), &request(false, "")),
            Outcome::Saved
        );
        assert!(
            store.modified().is_empty(),
            "no write: {:?}",
            store.modified()
        );

        let store = fake(
            FakeStore::new()
                .with_event(SOURCE, &series(MINE))
                .with_event(SOURCE, &exception("20261110T150000Z", MINE_ACCEPTED)),
        );
        assert_eq!(
            run(&store, &own_calendar(), &request(true, &occurrence_email())),
            Outcome::Saved
        );
        assert!(
            store.modified().is_empty(),
            "no write: {:?}",
            store.modified()
        );
    }

    #[test]
    fn a_series_answer_skips_occurrences_already_answered_so() {
        let store = fake(
            FakeStore::new()
                .with_event(SOURCE, &series(MINE))
                .with_event(SOURCE, &exception("20261110T150000Z", MINE_ACCEPTED))
                .with_event(SOURCE, &exception("20261117T150000Z", MINE)),
        );
        assert_eq!(
            run(&store, &own_calendar(), &request(false, "")),
            Outcome::Saved
        );
        let saved = store.modified();
        assert_eq!(saved.len(), 2, "the series and one occurrence");
        assert_eq!(saved[0].scope, EventScope::All);
        assert!(saved[1].ics.contains("RECURRENCE-ID:20261117T150000Z"));
    }

    /// What the app does with each click, as `answer_invite` and
    /// `finish_invite_answer` do: email on every click that isn't ignored,
    /// archive and start a save only on the first, and on each finished save
    /// run the newest answer given meanwhile. Every account has a copy of
    /// the meeting and its own calendar.
    #[derive(Default)]
    struct App {
        in_flight: InFlight,
        /// Per account, the answers emailed.
        emails: HashMap<u32, Vec<Rsvp>>,
        /// The accounts whose message was archived, in turn.
        archives: Vec<u32>,
        /// The saves running now, by account.
        running: HashMap<u32, Request>,
        /// Per account, the answers the notices were about.
        notices: HashMap<u32, Vec<Rsvp>>,
    }

    const KEY: &str = "meeting-1@example.net";
    const ONE: u32 = 1;
    const TWO: u32 = 2;

    fn asked(rsvp: Rsvp) -> Request {
        Request {
            partstat: rsvp.partstat().to_string(),
            ..request(false, "")
        }
    }

    impl App {
        fn click(&mut self, rsvp: Rsvp) {
            self.click_in(ONE, rsvp);
        }

        fn click_in(&mut self, account: u32, rsvp: Rsvp) {
            let req = asked(rsvp);
            match self.in_flight.click(account, KEY, rsvp, &req) {
                Click::Same => {}
                Click::Queued => self.emails.entry(account).or_default().push(rsvp),
                Click::Start => {
                    self.emails.entry(account).or_default().push(rsvp);
                    self.archives.push(account);
                    self.running.insert(account, req);
                }
            }
        }

        fn emails_of(&self, account: u32) -> Vec<Rsvp> {
            self.emails.get(&account).cloned().unwrap_or_default()
        }

        fn notices_of(&self, account: u32) -> Vec<Rsvp> {
            self.notices.get(&account).cloned().unwrap_or_default()
        }

        /// Let account 1's running save finish, and every save queued after it.
        fn settle(&mut self, store: &Arc<FakeStore>) {
            self.settle_in(ONE, store);
        }

        fn settle_in(&mut self, account: u32, store: &Arc<FakeStore>) {
            while let Some(req) = self.running.remove(&account) {
                let rsvp = rsvp_of(&req.partstat);
                run(store, &own_calendar(), &req);
                match self.in_flight.done(account, KEY) {
                    Some((_, next)) => {
                        self.running.insert(account, next);
                    }
                    None => self.notices.entry(account).or_default().push(rsvp),
                }
            }
        }
    }

    fn rsvp_of(partstat: &str) -> Rsvp {
        [Rsvp::Accepted, Rsvp::Tentative, Rsvp::Declined]
            .into_iter()
            .find(|r| r.partstat() == partstat)
            .unwrap()
    }

    fn calendar_answer(store: &FakeStore) -> Option<String> {
        store
            .modified()
            .last()
            .and_then(|m| my_partstat(&m.ics, &[ME.to_string()]))
    }

    #[test]
    fn double_click_one_email_one_write() {
        let store = fake(FakeStore::new().with_event(SOURCE, &series(MINE)));
        let mut app = App::default();
        app.click(Rsvp::Accepted);
        app.click(Rsvp::Accepted);
        app.settle(&store);
        assert_eq!(app.emails_of(ONE), vec![Rsvp::Accepted]);
        assert_eq!(app.archives, vec![ONE]);
        assert_eq!(store.modified().len(), 1);
        assert_eq!(app.notices_of(ONE), vec![Rsvp::Accepted]);
        // Once it's done, the invitation can be answered again.
        assert!(!app.in_flight.contains(ONE, KEY));
        app.click(Rsvp::Accepted);
        assert_eq!(app.emails_of(ONE).len(), 2);
    }

    /// Accept, then Decline while Accept is still being saved: both are
    /// emailed at once, the invitation is archived once, the calendar ends
    /// on Decline, and the one notice is about Decline.
    #[test]
    fn a_different_answer_while_saving_is_emailed_and_saved_last() {
        let store = fake(FakeStore::new().with_event(SOURCE, &series(MINE)));
        let mut app = App::default();
        app.click(Rsvp::Accepted);
        app.click(Rsvp::Declined);
        app.click(Rsvp::Declined);
        assert_eq!(app.emails_of(ONE), vec![Rsvp::Accepted, Rsvp::Declined]);
        assert!(app.in_flight.contains(ONE, KEY));
        app.settle(&store);
        assert_eq!(app.archives, vec![ONE]);
        assert_eq!(calendar_answer(&store).as_deref(), Some("DECLINED"));
        assert_eq!(app.notices_of(ONE), vec![Rsvp::Declined]);
        assert!(!app.in_flight.contains(ONE, KEY));
    }

    /// Answers given while one is saved: only the newest is saved after it.
    #[test]
    fn answers_in_between_are_skipped_in_the_calendar() {
        let store = fake(FakeStore::new().with_event(SOURCE, &series(MINE)));
        let mut app = App::default();
        app.click(Rsvp::Accepted);
        app.click(Rsvp::Tentative);
        app.click(Rsvp::Declined);
        assert_eq!(
            app.emails_of(ONE),
            vec![Rsvp::Accepted, Rsvp::Tentative, Rsvp::Declined]
        );
        app.settle(&store);
        let written: Vec<Option<String>> = store
            .modified()
            .iter()
            .map(|m| my_partstat(&m.ics, &[ME.to_string()]))
            .collect();
        assert_eq!(
            written,
            vec![Some("ACCEPTED".to_string()), Some("DECLINED".to_string())]
        );
        assert_eq!(app.notices_of(ONE), vec![Rsvp::Declined]);
    }

    /// Back to the answer being saved: it is emailed (the organizer heard
    /// otherwise in between) and saved again after the running one.
    #[test]
    fn going_back_to_the_running_answer_is_a_new_answer() {
        let mut in_flight = InFlight::default();
        let (a, b) = (asked(Rsvp::Accepted), asked(Rsvp::Declined));
        assert_eq!(in_flight.click(ONE, KEY, Rsvp::Accepted, &a), Click::Start);
        assert_eq!(in_flight.click(ONE, KEY, Rsvp::Declined, &b), Click::Queued);
        assert_eq!(in_flight.click(ONE, KEY, Rsvp::Accepted, &a), Click::Queued);
        assert_eq!(in_flight.click(ONE, KEY, Rsvp::Accepted, &a), Click::Same);
        let (rsvp, next) = in_flight.done(ONE, KEY).unwrap();
        assert_eq!((rsvp, next.partstat.as_str()), (Rsvp::Accepted, "ACCEPTED"));
        assert_eq!(in_flight.done(ONE, KEY), None);
        assert!(!in_flight.contains(ONE, KEY));
    }

    #[test]
    fn an_answer_in_flight_is_known_until_it_finishes() {
        let mut in_flight = InFlight::default();
        let req = asked(Rsvp::Accepted);
        assert!(!in_flight.contains(ONE, "a"));
        assert_eq!(
            in_flight.click(ONE, "a", Rsvp::Accepted, &req),
            Click::Start
        );
        assert!(in_flight.contains(ONE, "a"));
        assert!(!in_flight.contains(TWO, "a"), "another account's copy");
        assert_eq!(in_flight.done(ONE, "a"), None);
        assert!(!in_flight.contains(ONE, "a"));
    }

    /// The same meeting invites two of the user's addresses, one per
    /// account. Account 2's answer while account 1's save runs is its own:
    /// emailed from account 2 and its message archived, whatever the answer,
    /// and account 1's answers go on as they would alone.
    #[test]
    fn the_same_meeting_in_two_accounts_is_answered_in_each() {
        for answer_two in [Rsvp::Accepted, Rsvp::Declined] {
            let (one, two) = (
                fake(FakeStore::new().with_event(SOURCE, &series(MINE))),
                fake(FakeStore::new().with_event(SOURCE, &series(MINE))),
            );
            let mut app = App::default();
            app.click_in(ONE, Rsvp::Accepted);
            app.click_in(TWO, answer_two);
            assert_eq!(app.emails_of(TWO), vec![answer_two], "{answer_two:?}");
            assert_eq!(app.archives, vec![ONE, TWO]);
            // Account 1 goes on as alone: its own change of mind is queued.
            app.click_in(ONE, Rsvp::Accepted);
            app.click_in(ONE, Rsvp::Tentative);
            assert_eq!(app.emails_of(ONE), vec![Rsvp::Accepted, Rsvp::Tentative]);
            app.settle_in(TWO, &two);
            assert!(app.in_flight.contains(ONE, KEY), "account 1 still saving");
            app.settle_in(ONE, &one);
            assert_eq!(calendar_answer(&one).as_deref(), Some("TENTATIVE"));
            assert_eq!(
                calendar_answer(&two).as_deref(),
                Some(answer_two.partstat())
            );
            assert_eq!(app.notices_of(ONE), vec![Rsvp::Tentative]);
            assert_eq!(app.notices_of(TWO), vec![answer_two]);
            assert_eq!(app.archives, vec![ONE, TWO]);
        }
    }
}
