//! Finding a search's words past the list's own text (#509): in the index
//! of the bodies on disk, on another thread, and on each account's server.
//! What is found goes back to the list by (account, folder id, uid) and by
//! Message-ID, which also finds the copy a search across folders shows.

use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard};

use relm4::prelude::*;

use crate::models::FolderKind;
use crate::ui::message_list::{HitSet, MessageListInput, ServerScope};
use crate::worker::MailRequest;

use super::model::AppModel;
use super::msg::AppMsg;

/// The most messages the bodies on disk answer one term with: a word of
/// two letters can be in most of them.
const BODY_HITS: usize = 50_000;

type BodySearchJob = Box<dyn FnOnce(&BodySearch) + Send>;

/// Run one search at a time and keep only the newest request waiting.
#[derive(Clone, Default)]
pub(super) struct BodySearch(Arc<Mutex<BodySearchQueue>>);

#[derive(Default)]
struct BodySearchQueue {
    running: bool,
    pending: Option<BodySearchJob>,
}

impl BodySearch {
    fn queue(&self) -> MutexGuard<'_, BodySearchQueue> {
        self.0.lock().unwrap_or_else(|err| {
            // Publication calls out with the lock held but does not change the queue.
            self.0.clear_poison();
            err.into_inner()
        })
    }

    fn submit(&self, job: impl FnOnce(&Self) + Send + 'static) {
        let mut queue = self.queue();
        queue.pending = Some(Box::new(job));
        if queue.running {
            return;
        }
        queue.running = true;
        drop(queue);

        let worker = self.clone();
        std::thread::spawn(move || {
            while let Some(job) = worker.next() {
                // A job owns its connection and partial hits. Let them unwind
                // while the worker keeps draining requests or goes idle.
                let _ = catch_unwind(AssertUnwindSafe(|| job(&worker)));
            }
        });
    }

    fn next(&self) -> Option<BodySearchJob> {
        let mut queue = self.queue();
        let job = queue.pending.take();
        queue.running = job.is_some();
        job
    }

    fn superseded(&self) -> bool {
        self.queue().pending.is_some()
    }

    fn publish_if_current(&self, publish: impl FnOnce()) {
        // Order the send against submitting a replacement. The list still
        // checks the terms because the entry can change before its next request.
        let queue = self.queue();
        if queue.pending.is_none() {
            publish();
        }
    }
}

/// A server search under way: its number, its words, and the accounts
/// still to answer.
#[derive(Debug, Default)]
pub(super) struct ServerSearch {
    gen: u64,
    terms: Vec<String>,
    waiting: HashSet<u32>,
}

/// At start (#509): the names a search finds recipients by, and the words
/// of the bodies saved before the index, a batch at a time on another
/// thread once the first syncs are under way.
pub(super) fn prepare_text_search(cache_ready: bool) {
    if std::env::var_os("HYLKI_DEMO").is_some() {
        return;
    }
    crate::ui::message_list::load_address_names();
    crate::contacts::load_sent_names();
    if !cache_ready {
        return;
    }
    gtk::glib::timeout_add_seconds_local_once(30, || {
        std::thread::spawn(|| {
            let cache = match crate::cache::Cache::open_backfill_writer() {
                Ok(cache) => cache,
                Err(e) => {
                    tracing::warn!("search: could not open the body-index writer: {e}");
                    return;
                }
            };
            let t = std::time::Instant::now();
            if let Err(e) = cache.backfill_missing_bodies() {
                tracing::warn!("search: could not index the bodies on disk: {e}");
                return;
            }
            tracing::debug!("search: bodies on disk indexed in {:?}", t.elapsed());
        });
    });
}

impl AppModel {
    /// Every folder's id, by account and path.
    fn folder_ids(&self) -> HashMap<(u32, String), u32> {
        self.folders
            .iter()
            .flat_map(|(aid, fs)| fs.iter().map(move |f| ((*aid, f.path.clone()), f.id)))
            .collect()
    }

    /// The folders each account is asked to search.
    fn server_paths(&self, scope: &ServerScope) -> Vec<(u32, Vec<String>)> {
        self.folders
            .iter()
            .map(|(aid, fs)| {
                let paths = fs
                    .iter()
                    .filter(|f| match scope {
                        ServerScope::Here(here) => here.contains(&(*aid, f.id)),
                        ServerScope::All { waste, account } => {
                            account.is_none_or(|a| a == *aid)
                                && (*waste
                                    || !matches!(f.kind, FolderKind::Trash | FolderKind::Junk))
                        }
                    })
                    .map(|f| f.path.clone())
                    .collect();
                (*aid, paths)
            })
            .filter(|(_, paths): &(u32, Vec<String>)| !paths.is_empty())
            .collect()
    }

    /// The messages the router sends here (see `AppModel::route`).
    pub(super) fn on_text_search(&mut self, msg: AppMsg, sender: ComponentSender<Self>) {
        match msg {
            AppMsg::FindInBodies { terms } => {
                let ids = self.folder_ids();
                let reply = sender.input_sender().clone();
                self.body_search.submit(move |search| {
                    let Ok(cache) = crate::cache::Cache::open_reader() else {
                        return;
                    };
                    let t = std::time::Instant::now();
                    let mut hits = Vec::with_capacity(terms.len());
                    for term in &terms {
                        if search.superseded() {
                            return;
                        }
                        let mut set = HitSet::default();
                        // One letter is in nearly every body.
                        if term.chars().count() >= 2 {
                            let rows = cache.find_body_text(term, BODY_HITS);
                            if search.superseded() {
                                return;
                            }
                            for (aid, path, uid, id) in rows {
                                let folder = ids.get(&(aid, path)).copied().unwrap_or(u32::MAX);
                                set.insert(aid, folder, uid, &id);
                            }
                        }
                        hits.push(set);
                    }
                    tracing::debug!("search: bodies on disk searched in {:?}", t.elapsed());
                    search.publish_if_current(|| {
                        let _ = reply.send(AppMsg::BodiesFound { terms, hits });
                    });
                });
            }
            AppMsg::BodiesFound { terms, hits } => {
                self.message_list
                    .emit(MessageListInput::BodyHits { terms, hits });
            }
            AppMsg::FindOnServers { terms, scope } => {
                self.server_search.gen += 1;
                let gen = self.server_search.gen;
                crate::worker::begin_text_search(gen);
                let asked: Vec<(u32, Vec<String>)> = self
                    .server_paths(&scope)
                    .into_iter()
                    .filter(|(aid, _)| self.workers.contains_key(aid))
                    .collect();
                self.server_search.terms = terms.clone();
                self.server_search.waiting = asked.iter().map(|(aid, _)| *aid).collect();
                if asked.is_empty() {
                    self.message_list.emit(MessageListInput::ServerHits {
                        terms,
                        hits: HitSet::default(),
                        done: true,
                    });
                    return;
                }
                for (aid, paths) in asked {
                    self.send_to(
                        aid,
                        MailRequest::FindText {
                            gen,
                            terms: terms.clone(),
                            paths,
                        },
                    );
                }
            }
            AppMsg::TextFound {
                account_id,
                gen,
                hits,
                done,
            } => {
                if gen != self.server_search.gen {
                    return;
                }
                if done {
                    self.server_search.waiting.remove(&account_id);
                }
                let ids = self.folder_ids();
                let mut set = HitSet::default();
                for (path, uid, id) in hits {
                    let folder = ids.get(&(account_id, path)).copied().unwrap_or(u32::MAX);
                    set.insert(account_id, folder, uid, &id);
                }
                self.message_list.emit(MessageListInput::ServerHits {
                    terms: self.server_search.terms.clone(),
                    hits: set,
                    done: self.server_search.waiting.is_empty(),
                });
            }
            _ => unreachable!("not routed to on_text_search"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::BodySearch;

    use std::sync::mpsc::{channel, RecvTimeoutError};
    use std::time::{Duration, Instant};

    const WAIT: Duration = Duration::from_secs(2);

    #[test]
    fn startup_backfill_timer_uses_writer_after_primary_cache_opens() {
        let init = include_str!("../app.rs");
        assert!(init.contains("text_search::prepare_text_search(model.cache.is_some())"));
        let prepare = include_str!("text_search.rs")
            .split_once("pub(super) fn prepare_text_search(")
            .unwrap()
            .1
            .split_once("impl AppModel")
            .unwrap()
            .0;
        let (setup, timer) = prepare
            .split_once("timeout_add_seconds_local_once")
            .unwrap();
        assert!(setup.contains("if !cache_ready"));
        assert!(timer.contains("Cache::open_backfill_writer()"));
        assert!(timer.contains("cache.backfill_missing_bodies()"));
    }

    fn wait_for_idle(worker: &BodySearch) {
        let deadline = Instant::now() + WAIT;
        loop {
            if !worker
                .0
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .running
            {
                return;
            }
            assert!(Instant::now() < deadline, "body worker never became idle");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn submit_and_receive(worker: &BodySearch) {
        let (reply, replies) = channel();
        worker.submit(move |search| {
            search.publish_if_current(|| reply.send(()).unwrap());
        });
        replies.recv_timeout(WAIT).unwrap();
    }

    #[test]
    fn body_worker_restarts_after_becoming_idle() {
        let worker = BodySearch::default();
        submit_and_receive(&worker);
        wait_for_idle(&worker);
        submit_and_receive(&worker);
    }

    #[test]
    fn body_worker_restarts_after_a_panic_during_publication() {
        let worker = BodySearch::default();
        let (done, finished) = channel::<()>();
        worker.submit(move |search| {
            let _done = done;
            search.publish_if_current(|| panic!("simulated publication panic"));
        });
        assert_eq!(
            finished.recv_timeout(WAIT),
            Err(RecvTimeoutError::Disconnected)
        );
        wait_for_idle(&worker);
        submit_and_receive(&worker);
    }

    #[test]
    fn body_worker_continues_with_latest_pending_job_after_a_panic() {
        let worker = BodySearch::default();
        let (started, first_started) = channel();
        let (release, blocked) = channel();
        let (reply, replies) = channel();
        worker.submit(move |_| {
            started.send(()).unwrap();
            blocked.recv_timeout(WAIT).unwrap();
            panic!("simulated lookup panic");
        });
        first_started.recv_timeout(WAIT).unwrap();

        let obsolete = reply.clone();
        worker.submit(move |_| obsolete.send("obsolete").unwrap());
        worker.submit(move |search| {
            search.publish_if_current(|| reply.send("latest").unwrap());
        });
        release.send(()).unwrap();

        assert_eq!(replies.recv_timeout(WAIT).unwrap(), "latest");
        assert_eq!(
            replies.recv_timeout(WAIT),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn body_worker_runs_only_the_latest_pending_job() {
        let worker = BodySearch::default();
        let (started, first_started) = channel();
        let (release, blocked) = channel();
        let (reply, replies) = channel();

        let stale_reply = reply.clone();
        worker.submit(move |search| {
            started.send(()).unwrap();
            blocked.recv().unwrap();
            search.publish_if_current(|| stale_reply.send("first").unwrap());
        });
        first_started.recv_timeout(WAIT).unwrap();

        let superseded_reply = reply.clone();
        worker.submit(move |_| superseded_reply.send("middle").unwrap());
        worker.submit(move |search| {
            search.publish_if_current(|| reply.send("latest").unwrap());
        });
        release.send(()).unwrap();

        assert_eq!(replies.recv_timeout(WAIT).unwrap(), "latest");
        assert_eq!(
            replies.recv_timeout(WAIT),
            Err(RecvTimeoutError::Disconnected)
        );
    }
}
