//! Worker events about one message: its body, source, attachments and
//! sender check.

use relm4::prelude::*;

use crate::models::{Attachment, Message};
use crate::ui::attachments_gallery::GalleryInput;
use crate::ui::compose::ComposeInput;
use crate::ui::message_view::MessageViewInput;
use crate::ui::message_window::MessageWindowInput;
use crate::worker::MailRequest;

use super::conversation::{body_key, is_event_target, BodyKey};
use super::model::AppModel;
use super::msg::AppMsg;
use super::prefill::reply_prefill;


/// Whether an arrived body, filed under `path`, belongs to the message a
/// waiter holds. A UID is unique only within its folder, so the folder has
/// to agree; a waiter whose folder the app does not know keeps the old
/// id-only match.
fn body_matches(
    m: &crate::models::Message,
    account_id: u32,
    message_id: u32,
    folder: Option<&str>,
    path: &str,
) -> bool {
    m.account_id == account_id
        && m.id == message_id
        && folder.is_none_or(|p| p == path)
}


/// How many sender verdicts are kept in memory. Prefetch delivers one per
/// rendered body, so a long session would otherwise grow this without end;
/// a verdict that fell off is asked for again when the message is opened.
const SENDER_CACHE_MAX: usize = 4096;

/// Insert into the sender-verdict cache, dropping the old contents when a
/// new key arrives at the cap.
fn remember_sender<K: Eq + std::hash::Hash, V>(
    map: &mut std::collections::HashMap<K, V>,
    key: K,
    value: V,
    max: usize,
) {
    if map.len() >= max && !map.contains_key(&key) {
        map.clear();
    }
    map.insert(key, value);
}

impl AppModel {
    /// The messages the router sends here (see `AppModel::route`).
    pub(super) fn on_events_bodies(&mut self, msg: AppMsg, sender: ComponentSender<Self>) {
        match msg {
            AppMsg::SenderChecked {
                account_id,
                path,
                message_id,
                check,
            } => {
                // Remember it: prefetch delivers the verdict long before the
                // message is opened, and opening it renders from the in-memory
                // body cache without asking the worker for anything.
                let key = self.event_key(account_id, &path, message_id);
                if let Some(k) = key {
                    remember_sender(&mut self.sender_cache, k, check.clone(), SENDER_CACHE_MAX);
                }
                // Learn the account's provider from it. Cards already shown
                // with a verdict this changes are shown again.
                if self.vouchers.note(account_id, &check) {
                    self.refresh_shown_checks();
                }
                // Read receipts asked for on mail sent, and ones that came
                // back (#520).
                self.note_receipts(key, &check);
                // A filter's forward of a message with no preview waits for
                // this to know it is not encrypted.
                self.resume_auto_forwards(account_id, message_id, key, false);
                // An answer, cancellation or update the account files
                // away as it arrives.
                if self.file_calendar_notice(key, &check) {
                    return;
                }
                let is_target = |m: &Message| is_event_target(m, key, account_id, message_id);
                // Only the message actually on screen; a verdict that arrives
                // from a background prefetch must not relabel a different one.
                if self.current.as_ref().is_some_and(is_target) {
                    let mut shown = check.clone();
                    self.vouchers.gate(Some(account_id), &mut shown);
                    self.message_view
                        .emit(MessageViewInput::SetSenderCheck(shown));
                }
                // Light the header seal on whichever on-screen card this
                // verdict belongs to (#88) — the open single message included
                // (it never fills current_thread). The card goes by the id
                // it has here, which for a member from another folder is not
                // its UID.
                // A read receipt (#520) is asked about only where the card
                // should ask, and one the setting sends goes as it is shown.
                let card = self
                    .current_thread
                    .iter()
                    .chain(self.current.iter())
                    .find(|m| is_target(m))
                    .cloned();
                if let Some(m) = card {
                    let check = self.reader_check(&m, &check, true);
                    self.message_view.emit(MessageViewInput::SenderCheckFor {
                        account_id,
                        id: m.id,
                        check,
                    });
                }
                if let Some(k) = key.filter(|k| self.popouts.values().any(|p| p.message == *k)) {
                    let check = self.reader_check_by_key(k, &check);
                    for p in self.popouts.values().filter(|p| p.message == k) {
                        p.controller
                            .emit(MessageWindowInput::SetSenderCheck(check.clone()));
                    }
                }
            }

            AppMsg::Body {
                account_id,
                message_id,
                path,
                body,
            } => self.on_body(account_id, message_id, path, body, sender),

            AppMsg::Source {
                account_id,
                message_id,
                text,
            } => self.on_source(account_id, message_id, text),

            AppMsg::Attachments {
                account_id,
                path,
                message_id,
                items,
            } => self.on_attachments_arrived(account_id, path, message_id, items, sender),

            AppMsg::AttachmentsPending {
                account_id,
                path,
                message_id,
            } => {
                // Attachments exist but weren't on disk. Opening the message
                // was the request — fetch them now rather than asking for a
                // click (the old "load attachments" button). Every reader path
                // now downloads outright, so this is a safety net for any
                // cache-only probe that still answers "present, not fetched".
                let key = self.event_key(account_id, &path, message_id);
                let is_target = |m: &Message| is_event_target(m, key, account_id, message_id);
                let msg = self
                    .current
                    .as_ref()
                    .filter(|c| is_target(c))
                    .cloned()
                    .or_else(|| self.current_thread.iter().find(|m| is_target(m)).cloned());
                if let Some(m) = msg {
                    if let Some(path) = self.resolve_folder_path(&m) {
                        self.attachments_loading = true;
                        self.send_to(
                            account_id,
                            MailRequest::LoadAttachments {
                                message_id,
                                path,
                                uid: m.uid,
                                download: true,
                            },
                        );
                    }
                }
                for p in self.popouts.values() {
                    let member = p.members.iter().find(|(k, (a, id))| {
                        key.map_or(*a == account_id && *id == message_id, |key| *k == key)
                    });
                    if let Some((_, (a, id))) = member {
                        p.controller.emit(MessageWindowInput::AttachmentsPending {
                            account_id: *a,
                            id: *id,
                        });
                    }
                }
            }

            AppMsg::NoAttachments {
                account_id,
                path,
                message_id,
            } => {
                // Clear a false paperclip live: on this message, in its own
                // folder. A UID names a message only within its folder, so
                // the same number elsewhere is a different message.
                let key = self.event_key(account_id, &path, message_id);
                let is_target = |m: &Message| is_event_target(m, key, account_id, message_id);
                self.set_has_attachment(key, false);
                self.resume_auto_forwards(account_id, message_id, key, true);
                if let Some(c) = self.current.as_mut() {
                    if is_target(c) {
                        c.has_attachment = false;
                    }
                }
                // A copy waiting on files that do not exist: open it anyway,
                // rather than leave the menu entry looking dead.
                if let Some(mut pending) = self.pending_edit_as_new.take() {
                    if is_target(&pending) {
                        pending.has_attachment = false;
                        self.edit_as_new(pending, &sender);
                    } else {
                        self.pending_edit_as_new = Some(pending);
                    }
                }
                if let Some((mut pending, inline)) = self.pending_forward.take() {
                    if is_target(&pending) {
                        pending.has_attachment = false;
                        self.forward(pending, inline, &sender);
                    } else {
                        self.pending_forward = Some((pending, inline));
                    }
                }
            }

            AppMsg::HasAttachments {
                account_id,
                path,
                message_id,
            } => {
                // The mirror of NoAttachments: a message whose structure didn't
                // advertise its attachments (an inline PDF, say — issue #9) is
                // given its paperclip once the body has proved they are there.
                let key = self.event_key(account_id, &path, message_id);
                let is_target = |m: &Message| is_event_target(m, key, account_id, message_id);
                self.set_has_attachment(key, true);
                // If it is the message on screen, fetch the files too: the reader
                // only asks for them when the flag was already set, which by
                // definition it wasn't.
                let already = self
                    .current
                    .as_ref()
                    .is_some_and(|c| is_target(c) && c.has_attachment);
                let open = self.current.as_mut().filter(|c| is_target(c));
                if let (false, Some(current)) = (already, open) {
                    current.has_attachment = true;
                    let message = current.clone();
                    if let Some(cached) = self.attachment_cache.get(&body_key(&message)).cloned() {
                        self.attachments = cached;
                        self.sync_attachment_drawer();
                    } else if let Some(path) = self.resolve_folder_path(&message) {
                        self.attachments_loading = true;
                        self.send_to(
                            account_id,
                            MailRequest::LoadAttachments {
                                message_id,
                                path,
                                uid: message.uid,
                                download: true,
                            },
                        );
                    }
                }
            }
            _ => unreachable!("not routed to on_events_bodies"),
        }
    }

    /// These, like `Body`, name the folder: a UID means a message only
    /// within its folder.
    fn on_attachments_arrived(
        &mut self,
        account_id: u32,
        path: String,
        message_id: u32,
        items: Vec<Attachment>,
        sender: ComponentSender<Self>,
    ) {
        let key = self.event_key(account_id, &path, message_id);
        if let Some(k) = key {
            self.attachment_cache.insert(k, items.clone());
        }
        self.resume_auto_forwards(account_id, message_id, key, false);
        let is_target = |m: &Message| is_event_target(m, key, account_id, message_id);
        // A file the gallery asked for: hand the bytes straight over so
        // the thumbnail and the preview fill in without a reload, which
        // would throw away the user's place in the list.
        if self.showing_gallery {
            self.gallery.emit(GalleryInput::SetFetching(false));
            self.gallery.emit(GalleryInput::Fetched {
                account_id,
                path: path.clone(),
                uid: key.map_or(message_id, |k| k.2),
                items: items.clone(),
            });
        }
        if self.current.as_ref().is_some_and(is_target) {
            self.attachments_loading = false;
            self.attachments = items.clone();
            self.sync_attachment_drawer();
        }
        // With a conversation open the drawer spans the whole thread, so
        // any member's arrival re-merges the union (this supersedes the
        // single-message assignment above when both apply).
        if self.current_thread.len() > 1 && self.current_thread.iter().any(is_target) {
            self.attachments_loading = false;
            self.refresh_thread_attachments();
        }
        for p in self.popouts.values() {
            let member = p.members.iter().find(|(k, (a, id))| {
                key.map_or(*a == account_id && *id == message_id, |key| *k == key)
            });
            if let Some((_, (a, id))) = member {
                p.controller.emit(MessageWindowInput::SetAttachments {
                    account_id: *a,
                    id: *id,
                    items: items.clone(),
                });
            }
        }
        // These files were fetched to be carried into a copy of the
        // message; they are cached now, so the second pass stages them.
        if let Some(pending) = self.pending_edit_as_new.take() {
            if is_target(&pending) {
                self.edit_as_new(pending, &sender);
            } else {
                self.pending_edit_as_new = Some(pending);
            }
        }
        // The same for a forward that carries them (#240).
        if let Some((pending, inline)) = self.pending_forward.take() {
            if is_target(&pending) {
                self.forward(pending, inline, &sender);
            } else {
                self.pending_forward = Some((pending, inline));
            }
        }
    }

    /// A message body, fetched for the reader or by the prefetch.
    fn on_body(
        &mut self,
        account_id: u32,
        message_id: u32,
        path: String,
        body: String,
        sender: ComponentSender<Self>,
    ) {
        // Interior NULs abort glib string conversion (labels and the
        // WebView document alike); decoded mail bodies can carry them.
        let body = if body.contains('\0') {
            body.replace('\0', " ")
        } else {
            body
        };
        // A UID is unique only within its folder, and the background
        // prefetch pushes bodies from every folder it syncs, so the
        // body is filed by folder and UID. A folder the app does not
        // know yet has no key; the body is still on disk for when it
        // does.
        let key = self.event_key(account_id, &path, message_id);
        if let Some(k) = key {
            self.body_cache.insert(k, body.clone());
        }
        self.print_body_arrived(account_id, message_id, &body);
        self.resume_auto_forwards(account_id, message_id, key, false);
        if self.hand_body_to_waiter(account_id, message_id, &path, &body, &sender) {
            return;
        }
        self.show_arrived_body(key, account_id, message_id, &body, &sender);
        // Re-render any popped-out window showing this message — a
        // conversation window may hold it as any member of its thread,
        // so every popout gets the offer (non-members ignore it).
        self.popouts_emit(|| MessageWindowInput::SetBody {
            account_id,
            id: message_id,
            body: body.clone(),
        });
    }

    /// Hands an arrived body to whatever was waiting for it: a draft to
    /// open, a copy to edit as new, a forward, a reply from a notification
    /// button or one picked for handed-in files. True when one took it and
    /// the reader has nothing more to do with it.
    fn hand_body_to_waiter(
        &mut self,
        account_id: u32,
        message_id: u32,
        path: &str,
        body: &str,
        sender: &ComponentSender<Self>,
    ) -> bool {
        // If this body was fetched to open a draft, open the editor now.
        // One waiting for its bytes ignores a body the prefetch sent.
        if let Some((pd, inline, extra)) = self
            .pending_draft
            .take_if(|_| self.pending_draft_token.is_none())
        {
            if body_matches(&pd, account_id, message_id, self.folder_path(account_id, pd.folder_id).as_deref(), path) {
                self.compose_from_draft(pd, body.to_string(), inline, extra, sender);
                return true;
            }
            self.pending_draft = Some((pd, inline, extra));
        }
        // A template being inserted into a composer that is already open.
        if let Some((composer_id, template)) = self.pending_template_insert.take() {
            if body_matches(&template, account_id, message_id, self.folder_path(account_id, template.folder_id).as_deref(), path) {
                self.emit_to_composer(composer_id, ComposeInput::TemplateBody(body.to_string()));
                return true;
            }
            self.pending_template_insert = Some((composer_id, template));
        }
        // Likewise a copy being edited as a new message: the body is
        // in the cache now, so the second pass finds it there.
        if let Some(pending) = self.pending_edit_as_new.take() {
            if body_matches(&pending, account_id, message_id, self.folder_path(account_id, pending.folder_id).as_deref(), path) {
                self.edit_as_new(pending, sender);
                return true;
            }
            self.pending_edit_as_new = Some(pending);
        }
        // And a forward waiting on the body it quotes.
        if let Some((pending, inline)) = self.pending_forward.take() {
            if body_matches(&pending, account_id, message_id, self.folder_path(account_id, pending.folder_id).as_deref(), path) {
                self.forward(pending, inline, sender);
                return true;
            }
            self.pending_forward = Some((pending, inline));
        }
        // An event or a task made from it (#564); the reader may be
        // showing it too, so the body goes on.
        self.resume_to_calendar(account_id, message_id, body, sender);
        // A reply from a notification's button (#244): the message
        // is opening in the reader too, so the body goes on to be
        // shown as usual.
        if let Some(mut m) = self.pending_notified_reply.take() {
            if body_matches(&m, account_id, message_id, self.folder_path(account_id, m.folder_id).as_deref(), path) {
                m.body = body.to_string();
                self.open_reply(
                    m.account_id,
                    self.reply_context(&m, reply_prefill(&m, &self.reply_header)),
                    (m.account_id, m.id),
                    sender,
                );
            } else {
                self.pending_notified_reply = Some(m);
            }
        }
        // Likewise a reply picked for handed-in files.
        if let Some((mut m, extra)) = self.pending_reply.take() {
            if body_matches(&m, account_id, message_id, self.folder_path(account_id, m.folder_id).as_deref(), path) {
                m.body = body.to_string();
                self.open_hand_off_reply(m, extra, sender);
                return true;
            }
            self.pending_reply = Some((m, extra));
        }
        false
    }

    /// The reader takes an arrived body: the lone message re-renders, a
    /// conversation queues one render for a burst of them.
    fn show_arrived_body(
        &mut self,
        key: Option<BodyKey>,
        account_id: u32,
        message_id: u32,
        body: &str,
        sender: &ComponentSender<Self>,
    ) {
        let is_target = |m: &Message| is_event_target(m, key, account_id, message_id);
        // Keep the primary's body up to date in either mode.
        if let Some(current) = self.current.as_mut() {
            if is_target(current) {
                current.body = body.to_string();
            }
        }
        if self.current_thread.len() > 1 {
            // Conversation mode: fill the matching message's body. The
            // whole conversation renders as one document holding every
            // body, so a burst of arrivals is coalesced into a single
            // re-render rather than one per body.
            let mut changed = false;
            for tm in self.current_thread.iter_mut() {
                if is_target(tm) {
                    tm.body = body.to_string();
                    changed = true;
                }
            }
            if changed {
                self.queue_thread_render(sender);
            }
        } else if self.current.as_ref().is_some_and(is_target) {
            let current = self.current.clone();
            self.show_message(current, false);
            // Opened before its body came: it can be read from now on (#638).
            if let Some(m) = self.read_mark_waiting.take_if(|m| is_target(m)) {
                self.start_read_mark(&m, sender);
            }
        }
    }
}

#[cfg(test)]
mod body_match_tests {
    use super::body_matches;
    use crate::models::test_util::msg;

    #[test]
    fn a_body_from_another_folder_does_not_satisfy_a_waiting_message() {
        let m = msg(1, 7, 42);
        assert!(body_matches(&m, 1, 42, Some("INBOX"), "INBOX"));
        assert!(!body_matches(&m, 1, 42, Some("INBOX"), "Sent"));
        assert!(!body_matches(&m, 2, 42, Some("INBOX"), "INBOX"));
        // The folder is unknown to the app: keep the old id-only match.
        assert!(body_matches(&m, 1, 42, None, "Sent"));
    }
}

#[cfg(test)]
mod sender_cap_tests {
    use super::remember_sender;
    use std::collections::HashMap;

    #[test]
    fn the_sender_cache_drops_old_entries_at_its_cap() {
        let mut map: HashMap<u32, u32> = HashMap::new();
        for i in 0..4 {
            remember_sender(&mut map, i, i, 4);
        }
        assert_eq!(map.len(), 4);
        remember_sender(&mut map, 9, 9, 4);
        assert_eq!(map.len(), 1);
        assert_eq!(map.get(&9), Some(&9));
        // Replacing a key already held does not throw the cache away.
        remember_sender(&mut map, 9, 10, 4);
        assert_eq!(map.get(&9), Some(&10));
    }
}
