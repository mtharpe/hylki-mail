//! The search bar and the quick filters.

use super::filters::{QuickFilter, QuickFilters};
use super::query::Query;
use super::search::{
    HitSet, PoolFolder, SearchHits, SearchScope, SearchText, ServerScope, TextHits,
};
use super::types::{MessageListInput, MessageListOutput};
use super::MessageList;
use crate::models::Message;
use adw::prelude::*;
use relm4::prelude::*;
use std::rc::Rc;

/// How long typing pauses before the servers are asked (#509): each ask
/// is a search of every folder on an IMAP server.
const SERVER_PAUSE: std::time::Duration = std::time::Duration::from_millis(700);

/// The newest entry edit waiting for one frame. Several edits made together
/// (including clearing the field) need only one local search.
#[derive(Default)]
pub(super) struct PendingSearch(Option<String>);

impl PendingSearch {
    fn push(&mut self, query: String) -> bool {
        let schedule = self.0.is_none();
        self.0 = Some(query);
        schedule
    }

    fn take(&mut self) -> Option<String> {
        self.0.take()
    }

    pub(super) fn clear(&mut self) {
        self.0 = None;
    }
}

impl MessageList {
    /// SearchEntry's `search_changed` waits after typing. `changed` arrives
    /// immediately; fold edits made within a frame into one search.
    pub(super) fn queue_search(&mut self, query: String) {
        if !self.pending_search.push(query) {
            return;
        }
        let input = self.input.clone();
        gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(16), move || {
            let _ = input.send(MessageListInput::ApplySearch);
        });
    }

    pub(super) fn apply_search(&mut self, sender: &ComponentSender<Self>) {
        let Some(query) = self.pending_search.take() else {
            return;
        };
        // Closing the search can overtake an entry signal already in the
        // component channel. Only the field's current text may be applied.
        if self
            .search_entry
            .as_ref()
            .is_some_and(|entry| entry.text().as_str() != query)
        {
            return;
        }
        if query != self.query {
            self.on_local_search(query, sender);
        }
    }

    /// Keep body and server lookup on SearchEntry's existing delayed signal.
    pub(super) fn on_search_text(&mut self, query: String, sender: &ComponentSender<Self>) {
        if query == self.query {
            self.find_text(sender);
        }
    }

    fn on_local_search(&mut self, q: String, sender: &ComponentSender<Self>) {
        let was_active = self.wants_pool();
        let old_terms = self.parsed.terms.clone();
        self.query = q;
        self.parsed = Query::parse(&self.query);
        let now_active = self.wants_pool();
        // On the empty↔non-empty edge, tell the app to supply or drop the
        // cross-folder pool.
        if was_active != now_active {
            let _ = sender.output(MessageListOutput::SearchActive(now_active));
        }
        if self.query.is_empty() {
            *self.search_text.borrow_mut() = Default::default();
            self.search_hits = None;
            self.text_hits = None;
        }
        if self.parsed.terms != old_terms {
            self.stop_server_search();
        }
        // A large list is searched on another thread, and its rows
        // stay as they are until the answer is in: typing held the
        // main loop for as long as each search took (#515).
        if !self.start_search() {
            self.rebuild();
            self.scroll_top();
        }
    }

    /// Look for the query's words past the list's own text (#509): in the
    /// bodies on disk at once, and on the servers once typing pauses. The
    /// answers for words no longer asked are dropped.
    fn find_text(&mut self, sender: &ComponentSender<Self>) {
        if self
            .text_hits
            .as_ref()
            .is_some_and(|h| h.terms == self.parsed.terms)
        {
            return;
        }
        self.stop_server_search();
        let before = self.text_hits.take();
        self.text_hits = (!self.parsed.terms.is_empty())
            .then(|| Rc::new(TextHits::carried(before.as_deref(), &self.parsed.terms)));
        if self.parsed.terms.is_empty() {
            return;
        }
        let _ = sender.output(MessageListOutput::FindInBodies {
            terms: self.parsed.terms.clone(),
        });
        let round = self.server_round;
        let input = self.input.clone();
        gtk::glib::timeout_add_local_once(SERVER_PAUSE, move || {
            input.emit(MessageListInput::SearchServers { round });
        });
    }

    /// Forget a server search asked for or under way: its answers no
    /// longer count, and its timer does nothing when it fires.
    pub(super) fn stop_server_search(&mut self) {
        self.server_round += 1;
        self.server_searching = false;
    }

    /// Typing paused: ask the servers, if this is still the search.
    pub(super) fn on_search_servers(&mut self, round: u64, sender: &ComponentSender<Self>) {
        if round != self.server_round || self.parsed.terms.is_empty() {
            return;
        }
        let scope = match self.scope {
            SearchScope::ThisFolder if self.parsed.folder.is_empty() => {
                let mut here: Vec<(u32, u32)> = self
                    .all
                    .iter()
                    .map(|m| (m.account_id, m.folder_id))
                    .collect();
                here.sort_unstable();
                here.dedup();
                ServerScope::Here(here)
            }
            SearchScope::Everywhere => ServerScope::All {
                waste: true,
                account: None,
            },
            SearchScope::Account => ServerScope::All {
                waste: true,
                account: self.search_kept_to(),
            },
            _ => ServerScope::All {
                account: self.search_kept_to(),
                waste: !self.parsed.folder.is_empty()
                    || self.all.iter().any(|m| {
                        self.pool_folders
                            .get(&(m.account_id, m.folder_id))
                            .is_some_and(|f| f.waste)
                    }),
            },
        };
        self.server_searching = true;
        let _ = sender.output(MessageListOutput::FindOnServers {
            terms: self.parsed.terms.clone(),
            scope,
        });
    }

    /// What the index of the bodies on disk found, a set for each term.
    pub(super) fn on_body_hits(&mut self, terms: Vec<String>, hits: Vec<HitSet>) {
        let Some(found) = self.text_hits.as_mut().filter(|h| h.terms == terms) else {
            return;
        };
        tracing::debug!(
            "search: bodies on disk hold {:?} of {:?}",
            hits.iter().map(HitSet::len).collect::<Vec<_>>(),
            terms
        );
        // Mostly what stood in already, or nothing again: a rebuild of a
        // whole mailbox's results for no change is felt as typing lags.
        let none = HitSet::default();
        let same = (0..found.body.len().max(hits.len()))
            .all(|i| found.body.get(i).map_or(&none, |a| &**a) == hits.get(i).unwrap_or(&none));
        Rc::make_mut(found).body = hits.into_iter().map(Rc::new).collect();
        if !same {
            self.rebuild();
        }
    }

    /// What a server found for every term; `done` once every account has
    /// answered.
    pub(super) fn on_server_hits(&mut self, terms: Vec<String>, hits: HitSet, done: bool) {
        let Some(found) = self.text_hits.as_mut().filter(|h| h.terms == terms) else {
            return;
        };
        if done {
            self.server_searching = false;
        }
        let found = Rc::make_mut(found);
        if !found.server_own {
            // The first answer for these words: what stood in goes.
            let carried = !found.server.is_empty();
            found.server = hits;
            found.server_own = true;
            if carried || !found.server.is_empty() {
                self.rebuild();
            }
            return;
        }
        if hits.is_empty() {
            return;
        }
        found.server.extend(hits);
        self.rebuild();
    }

    pub(super) fn on_search_matched(
        &mut self,
        gen: u64,
        query: String,
        text: std::sync::Arc<Vec<Box<str>>>,
        hits: Vec<u64>,
    ) {
        if gen == self.search_gen.load(std::sync::atomic::Ordering::Relaxed) && query == self.query
        {
            self.search_hits = Some(SearchHits { query, text, hits });
            self.rebuild();
            self.scroll_top();
        }
    }

    /// `scope` as the view on show can have it: with one account only,
    /// "Everywhere" in its folders is "This account", which the picker
    /// offers in its place (#699).
    fn offered(&self, scope: SearchScope) -> SearchScope {
        if scope == SearchScope::Everywhere && self.lone_account && self.search_account.is_some() {
            SearchScope::Account
        } else {
            scope
        }
    }

    fn sync_picker(&self) {
        if let Some(picker) = &self.scope_picker {
            picker.sync(self.scope, self.search_account.is_some(), self.lone_account);
        }
    }

    pub(super) fn on_set_scope(&mut self, scope: SearchScope, sender: &ComponentSender<Self>) {
        let scope = self.offered(scope);
        if let Some(picker) = &self.scope_picker {
            picker.sync(scope, self.search_account.is_some(), self.lone_account);
        }
        if self.scope != scope {
            let was_active = self.wants_pool();
            self.scope = scope;
            // "This folder" has no use for the pool, which can run to
            // every message of every account (#472).
            if was_active != self.wants_pool() {
                let _ = sender.output(MessageListOutput::SearchActive(!was_active));
            }
            // Scope only affects the view while a query is present.
            if self.searching() {
                self.sync_look();
                self.rebuild();
                self.scroll_top();
                // The servers are asked again, where the new scope looks;
                // what they found already still stands.
                if !self.parsed.terms.is_empty() {
                    self.server_round += 1;
                    self.on_search_servers(self.server_round, sender);
                }
            }
        }
    }

    pub(super) fn on_set_search_account(&mut self, account: Option<u32>, lone: bool) {
        if self.search_account == account && self.lone_account == lone {
            return;
        }
        self.search_account = account;
        self.lone_account = lone;
        // "This account" has no meaning across accounts.
        if account.is_none() && self.scope == SearchScope::Account {
            self.scope = SearchScope::AllFolders;
        }
        self.scope = self.offered(self.scope);
        self.sync_picker();
        if self.searching_pool() && self.scope.per_account() {
            self.sync_look();
            self.rebuild();
        }
    }

    pub(super) fn on_set_search_pool(
        &mut self,
        pool: Vec<Message>,
        folders: std::collections::HashMap<(u32, u32), PoolFolder>,
        text: Vec<Box<str>>,
    ) {
        let start = std::time::Instant::now();
        self.search_pool = pool.into_iter().map(Rc::new).collect();
        self.search_text.borrow_mut()[1] =
            (text.len() == self.search_pool.len() && !text.is_empty()).then(|| SearchText {
                of: self.search_pool.iter().map(Rc::as_ptr).collect(),
                text: std::sync::Arc::new(text),
            });
        self.pool_folders = Rc::new(folders);
        self.drop_threads();
        let converted = start.elapsed();
        let rebuild = self.searching() && self.scope != SearchScope::ThisFolder;
        self.apply_look(rebuild);
        let install = start.elapsed();
        if rebuild {
            self.rebuild();
        }
        tracing::trace!(
            target: "hylki::search_timing",
            rows = self.search_pool.len(),
            convert_us = converted.as_micros(),
            look_us = (install - converted).as_micros(),
            install_us = install.as_micros(),
            total_us = start.elapsed().as_micros(),
            "SetSearchPool"
        );
    }

    pub(super) fn on_set_quick_filters(
        &mut self,
        filters: QuickFilters,
        contacts: Option<std::sync::Arc<std::collections::HashSet<String>>>,
    ) {
        let contacts_changed = filters.has(QuickFilter::Contacts)
            && match (&self.contact_addresses, &contacts) {
                (Some(a), Some(b)) => !std::sync::Arc::ptr_eq(a, b),
                (a, b) => a.is_some() != b.is_some(),
            };
        self.contact_addresses = contacts;
        if self.quick != filters || contacts_changed {
            self.quick = filters;
            self.rebuild();
        }
    }

    pub(super) fn on_showcase_search(
        &mut self,
        text: String,
        scope: u32,
        sender: &ComponentSender<Self>,
    ) {
        self.search_open = true;
        if let Some(scope) = SearchScope::ALL.get(scope as usize) {
            sender.input(MessageListInput::SetScope(*scope));
        }
        if let Some(entry) = &self.search_entry {
            entry.set_text(&text);
        }
        // HYLKI_SHOWCASE_SCOPE_MENU=<png> opens the scope popover and
        // captures it.
        if let (Ok(path), Some(picker)) = (
            std::env::var("HYLKI_SHOWCASE_SCOPE_MENU"),
            &self.scope_picker,
        ) {
            picker.button.popup();
            if let Some(popover) = picker.button.popover() {
                gtk::glib::timeout_add_seconds_local_once(1, move || {
                    crate::ui::showcase::showcase_capture(popover.upcast_ref(), &path);
                });
            }
        }
    }

    pub(super) fn on_focus_search(&mut self, sender: &ComponentSender<Self>) {
        // A field that is always there has nothing to open or close.
        if self.search_pinned {
            if let Some(entry) = &self.search_entry {
                entry.grab_focus();
            }
            return;
        }
        // Toggle (#102): the header button closes an open search too.
        if self.search_open {
            sender.input(MessageListInput::CloseSearch);
            return;
        }
        // Clicking the button blurs an empty entry, whose focus-leave
        // just closed the bar — that same click must not reopen it.
        if self
            .search_closed_at
            .take()
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(300))
        {
            return;
        }
        self.search_open = true;
        if let Some(entry) = &self.search_entry {
            let entry = entry.clone();
            // After the revealer maps it; focusing an unmapped entry
            // is a no-op.
            gtk::glib::idle_add_local_once(move || {
                entry.grab_focus();
            });
        }
    }

    pub(super) fn on_close_search(&mut self, sender: &ComponentSender<Self>) {
        if self.search_pinned {
            // Esc in the field hands the keyboard back to the list;
            // an empty field losing focus has gone somewhere already.
            let had_focus = self
                .search_entry
                .as_ref()
                .is_some_and(|e| e.has_focus() || e.focus_child().is_some());
            if !self.query.is_empty() {
                self.clear_search(sender);
                self.rebuild();
                self.scroll_top();
            }
            if had_focus {
                self.preserving_scroll(|this| {
                    this.list_view.grab_focus();
                });
            }
            return;
        }
        self.search_open = false;
        self.search_closed_at = Some(std::time::Instant::now());
        self.clear_search(sender);
        self.rebuild();
    }
}

#[cfg(test)]
mod search_queue_tests {
    use super::PendingSearch;

    #[test]
    fn rapid_edits_apply_only_the_latest_query() {
        let mut pending = PendingSearch::default();
        assert!(pending.push("b".into()));
        assert!(!pending.push("bu".into()));
        assert!(!pending.push("bulk".into()));
        assert_eq!(pending.take().as_deref(), Some("bulk"));
        assert!(pending.push("next".into()));
    }

    #[test]
    fn clearing_and_closing_discard_queued_searches() {
        let mut pending = PendingSearch::default();
        assert!(pending.push("search".into()));
        assert!(!pending.push(String::new()));
        assert_eq!(pending.take().as_deref(), Some(""));
        assert!(pending.push("stale".into()));
        pending.clear();
        assert_eq!(pending.take(), None);
    }
}
