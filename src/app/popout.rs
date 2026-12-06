//! Messages opened in their own window.

use adw::prelude::*;
use relm4::prelude::*;

use crate::config;
use crate::models::{Attachment, FolderKind, Message};
use crate::ui::message_window::{
    MessageWindow, MessageWindowInit, MessageWindowInput, MessageWindowOutput,
};
use crate::worker::MailRequest;

use super::conversation::{body_key, display_thread, BodyKey};
use super::hand_off::HandOffFiles;
use super::model::AppModel;
use super::msg::AppMsg;
use super::uri_queue::FILE_FOLDER;

/// A message displayed in its own top-level window (double-click to pop out).
pub(super) struct PopOut {
    pub(super) window: adw::Window,
    pub(super) controller: Controller<MessageWindow>,
    /// The popped-out message, where it lives (see [`body_key`]), for the
    /// events that arrive about it by folder and UID.
    pub(super) message: BodyKey,
    /// Every message the window shows, the same way, with its (account,
    /// id): the files of each are the window's to show.
    pub(super) members: Vec<(BodyKey, (u32, u32))>,
    /// Who each account id the window holds meant when it opened (#88). An
    /// account id is a place in the account list, so once an account above
    /// it is removed the same number names another account: the window's
    /// Delete, Archive and Move would then act on that one's folder and
    /// UID. [`AppModel::close_moved_popouts`] closes the window first.
    pub(super) owners: Vec<(u32, AccountOwner)>,
}

/// An account as a pop-out knew it (#88): see [`config::AccountRef`],
/// which composers share (#94).
pub(super) use crate::config::AccountRef as AccountOwner;

/// The accounts a pop-out's messages belong to, as `config` has them now:
/// the account ids among `ids`, each once, with who it is.
pub(super) fn popout_owners(
    config: &[config::AccountConfig],
    ids: impl IntoIterator<Item = u32>,
) -> Vec<(u32, AccountOwner)> {
    let mut owners: Vec<(u32, AccountOwner)> = Vec::new();
    for id in ids {
        if owners.iter().any(|(i, _)| *i == id) {
            continue;
        }
        if let Some(owner) = AccountOwner::at(config, id) {
            owners.push((id, owner));
        }
    }
    owners
}

/// Whether a pop-out opened with `owners` can stay open on `config`: every
/// account id it holds still names the same account.
pub(super) fn popout_still_valid(
    owners: &[(u32, AccountOwner)],
    config: &[config::AccountConfig],
) -> bool {
    owners
        .iter()
        .all(|(place, owner)| owner.still_at(config, *place))
}

/// The router acts on a queued pop-out report only while its window remains
/// and every account it held still names that same account.
fn popout_action_allowed(
    owners: Option<&[(u32, AccountOwner)]>,
    config: &[config::AccountConfig],
) -> bool {
    owners.is_some_and(|owners| !owners.is_empty() && popout_still_valid(owners, config))
}

/// A pop-out's attachments: those in hand per message, and the messages
/// whose attachments are on their way.
type PopoutAttachments = (Vec<((u32, u32), Vec<Attachment>)>, Vec<(u32, u32)>);

/// What a pop-out window reports, as the message it means here, carried
/// with the window's own (account, message) `key` (#94): it is acted on
/// only while that window is still open on the same accounts. A report
/// sent just before the account list changed, and read only after, would
/// otherwise act on whatever account its ids name by then.
fn popout_output_msg(key: (u32, u32), out: MessageWindowOutput) -> AppMsg {
    // Its closing only takes it off the map, which must happen whatever
    // became of its accounts.
    if matches!(out, MessageWindowOutput::Closed) {
        return AppMsg::PopoutClosed(key);
    }
    AppMsg::PopoutAction {
        key,
        msg: Box::new(popout_report(key, out)),
    }
}

/// What a pop-out window's report means here. `key` is the window's own
/// (account, message).
fn popout_report(key: (u32, u32), out: MessageWindowOutput) -> AppMsg {
    match out {
        MessageWindowOutput::Action { action, message } => {
            // The window's actions name the card they came from.
            AppMsg::RowAction {
                action,
                message,
                conversation: Vec::new(),
            }
        }
        MessageWindowOutput::AddToContacts { name, email } => {
            AppMsg::AddContactFrom { name, email }
        }
        MessageWindowOutput::LoadAttachments(message) => AppMsg::LoadAttachmentsFor(message),
        MessageWindowOutput::MarkSeen { account_id, id } => AppMsg::PopoutSeen { account_id, id },
        MessageWindowOutput::MoveTo { message, x, y } => {
            AppMsg::PopoutMoveTo { key, message, x, y }
        }
        MessageWindowOutput::Shortcut {
            action,
            message,
            thread,
        } => AppMsg::PopoutShortcut {
            action,
            message,
            thread,
        },
        MessageWindowOutput::SetTag {
            message,
            keyword,
            add,
        } => AppMsg::SetTag {
            message,
            keyword,
            add,
        },
        MessageWindowOutput::DeleteAttachment {
            message,
            attachment,
        } => AppMsg::DeletePopoutAttachment {
            key,
            message,
            attachment,
        },
        MessageWindowOutput::AllowSender(addr) => AppMsg::AllowSender(addr),
        MessageWindowOutput::ReloadBody(m) => AppMsg::ReloadBody(m),
        MessageWindowOutput::Notice(text) => AppMsg::Notice(text),
        MessageWindowOutput::Zoom(step) => AppMsg::ZoomMessage(step),
        MessageWindowOutput::Unsubscribe { message, info } => AppMsg::Unsubscribe { message, info },
        MessageWindowOutput::ReceiptAnswer { message, send } => {
            AppMsg::ReceiptAnswer { message, send }
        }
        MessageWindowOutput::FoundEvent(action) => AppMsg::FoundEvent(action),
        MessageWindowOutput::InviteAction {
            message,
            invite,
            action,
        } => AppMsg::InviteAction {
            message,
            invite,
            action,
        },
        MessageWindowOutput::ComposeTo(addr) => AppMsg::ComposeTo(addr),
        MessageWindowOutput::CardMenu { message, x, y, hit } => AppMsg::CardMenu {
            message,
            x,
            y,
            hit,
            popout: Some(key),
        },
        MessageWindowOutput::Closed => AppMsg::PopoutClosed(key),
    }
}

impl AppModel {
    /// Sends every popped-out reader window the message `msg` builds, one
    /// built per window.
    pub(super) fn popouts_emit(&self, msg: impl Fn() -> MessageWindowInput) {
        for p in self.popouts.values() {
            p.controller.emit(msg());
        }
    }

    /// Pop a message out into its own standalone window with a dedicated
    /// reader. `thread` is the whole conversation when `m` heads one (the
    /// window then shows every card); empty for a single message.
    pub(super) fn open_message_window(
        &mut self,
        m: Message,
        thread: Vec<Message>,
        sender: &ComponentSender<Self>,
    ) {
        let key = (m.account_id, m.id);
        // Already open? Just bring it forward.
        if let Some(p) = self.popouts.get(&key) {
            p.window.present();
            return;
        }
        let account_id = m.account_id;

        let cached_body = self.popout_body(&m);
        let needs_body = cached_body.is_none();

        let mut display = m.clone();
        display.unread = false;
        if let Some(body) = cached_body {
            display.body = body;
        }

        // Fetch the body unless the in-flight selection request already will
        // (single click precedes the double click), to avoid a duplicate fetch.
        // With the reading pane off a selection fetches nothing (#475).
        let already_loading = self.reader_shown()
            && self
                .current
                .as_ref()
                .is_some_and(|c| c.id == m.id && c.account_id == account_id);
        if needs_body && !already_loading {
            if let Some(path) = self.resolve_folder_path(&m) {
                self.send_to(
                    account_id,
                    MailRequest::LoadBody {
                        message_id: m.id,
                        path,
                        uid: m.uid,
                    },
                );
            }
        }

        let thread = self.popout_thread(&m, &display.body, thread);

        let shown: Vec<Message> = if thread.is_empty() {
            vec![display.clone()]
        } else {
            thread.clone()
        };
        let (atts, atts_loading) = self.popout_attachments(&shown);
        let members: Vec<(BodyKey, (u32, u32))> = shown
            .iter()
            .map(|m| (body_key(m), (m.account_id, m.id)))
            .collect();
        let owners = popout_owners(
            self.effective_config(),
            std::iter::once(account_id).chain(members.iter().map(|(_, (a, _))| *a)),
        );

        let init = self.popout_init(display, thread, needs_body, (atts, atts_loading));

        let controller = MessageWindow::builder()
            .launch(init)
            .forward(sender.input_sender(), move |out| {
                popout_output_msg(key, out)
            });

        let window = controller.widget().clone();
        window.set_transient_for(Some(&self.window));
        super::assistant::follow_focus(&window);
        window.present();
        controller.emit(MessageWindowInput::SetUnsubscribed(self.unsubscribed_map()));
        controller.emit(MessageWindowInput::SetReceiptMarks(self.receipt_marks()));
        controller.emit(MessageWindowInput::SetIdentities(self.identities_map()));
        controller.emit(MessageWindowInput::SetInviteAnswers(
            self.invite_answers_map(),
        ));
        controller.emit(MessageWindowInput::SetFoundEvents(Box::new(
            self.found_context(),
        )));
        // A verdict already in hand reaches the window now, not only one that
        // arrives later: its seal, and a decrypted message's subject (#493).
        if let Some(check) = self.sender_cache.get(&body_key(&m)).cloned() {
            let check = self.reader_check(&m, &check, true);
            controller.emit(MessageWindowInput::SetSenderCheck(check));
        }

        self.popouts.insert(
            key,
            PopOut {
                window,
                controller,
                message: body_key(&m),
                members,
                owners,
            },
        );
    }

    /// Whether the pop-out `key` is open, on the accounts it opened with:
    /// what it reports may be acted on (#94).
    pub(super) fn popout_live(&self, key: (u32, u32)) -> bool {
        popout_action_allowed(
            self.popouts.get(&key).map(|p| p.owners.as_slice()),
            self.effective_config(),
        )
    }

    /// Close every pop-out whose account ids no longer name the accounts
    /// they did (#88): an account above them was removed, or the list was
    /// otherwise changed. The account list changes only through a
    /// reconnect, which runs this first. Taken out of the map at once, so
    /// nothing from the window is acted on while it closes.
    pub(super) fn close_moved_popouts(&mut self) {
        let moved: Vec<(u32, u32)> = self
            .popouts
            .iter()
            .filter(|(_, p)| !popout_still_valid(&p.owners, self.effective_config()))
            .map(|(key, _)| *key)
            .collect();
        for key in moved {
            if let Some(p) = self.popouts.remove(&key) {
                self.file_raws.remove(&key);
                tracing::info!(
                    "closing the pop-out of message {} of account {}: the account list changed",
                    key.1,
                    key.0
                );
                p.window.close();
            }
        }
    }

    /// A body already fetched, so the window renders at once: on the
    /// message, on the reader's copy of it, or in the body cache.
    fn popout_body(&self, m: &Message) -> Option<String> {
        let account_id = m.account_id;
        if !m.body.is_empty() {
            Some(m.body.clone())
        } else if self
            .current
            .as_ref()
            .is_some_and(|c| c.id == m.id && c.account_id == account_id && !c.body.is_empty())
        {
            self.current.as_ref().map(|c| c.body.clone())
        } else {
            self.body_cache.get(&body_key(m)).cloned()
        }
    }

    /// The conversation for the window: the assembled cache when this
    /// thread has been opened before (cross-folder members and bodies
    /// included), else what the list handed over. Members still missing
    /// bodies get them fetched; the replies land via SetBody below.
    fn popout_thread(&self, m: &Message, body: &str, thread: Vec<Message>) -> Vec<Message> {
        let key = (m.account_id, m.id);
        let mut thread = if thread.len() > 1 {
            self.thread_cache
                .get(&body_key(m))
                .cloned()
                .unwrap_or(thread)
        } else {
            thread
        };
        for member in &mut thread {
            let mkey = (member.account_id, member.id);
            if mkey == key {
                member.body = body.to_string();
                member.unread = false;
                continue;
            }
            if member.body.is_empty() {
                if let Some(body) = self.body_cache.get(&body_key(member)) {
                    member.body = body.clone();
                } else if let Some(path) = self.resolve_folder_path(member) {
                    self.send_to(
                        member.account_id,
                        MailRequest::LoadBody {
                            message_id: member.id,
                            path,
                            uid: member.uid,
                        },
                    );
                }
            }
        }
        thread
    }

    /// Attachments, for every message the window shows: the in-memory
    /// cache where present; otherwise fetched (disk cache first, then the
    /// server) with the reply routed to this window, as the main reader
    /// does for a conversation.
    fn popout_attachments(&self, shown: &[Message]) -> PopoutAttachments {
        let mut atts: Vec<((u32, u32), Vec<Attachment>)> = Vec::new();
        let mut atts_loading: Vec<(u32, u32)> = Vec::new();
        for member in shown.iter().filter(|m| m.has_attachment) {
            let mkey = (member.account_id, member.id);
            if let Some(cached) = self.attachment_cache.get(&body_key(member)).cloned() {
                atts.push((mkey, cached));
            } else if let Some(path) = self.resolve_folder_path(member) {
                atts_loading.push(mkey);
                self.send_to(
                    member.account_id,
                    MailRequest::LoadAttachments {
                        message_id: member.id,
                        path,
                        uid: member.uid,
                        download: true,
                    },
                );
            }
        }
        (atts, atts_loading)
    }

    /// The pop-out's first state: the message, its conversation and
    /// attachments, and the reader settings as they stand.
    fn popout_init(
        &self,
        display: Message,
        thread: Vec<Message>,
        needs_body: bool,
        (atts, atts_loading): PopoutAttachments,
    ) -> MessageWindowInit {
        let account_id = display.account_id;
        let allow_remote = self.remote_allowed(&display);
        let folder_kind = self.folder_kind(display.account_id, display.folder_id);
        let init_from_file = display.folder_id == FILE_FOLDER;
        MessageWindowInit {
            message: display,
            thread,
            thread_newest_first: self.thread_newest_first,
            account_name: Some(self.account_name(account_id)),
            account_color: Some(self.account_color(account_id)),
            allow_remote,
            loading: needs_body,
            attachments: atts,
            attachments_loading: atts_loading,
            drawer_enabled: self.drawer_enabled,
            card_attachments: self.card_attachments,
            // A message from a file is in no folder: there is nothing to
            // star, file or delete on a server.
            toolbar: if init_from_file {
                config::ReaderToolbar {
                    left: vec![
                        config::ToolbarItem::Reply,
                        config::ToolbarItem::ReplyAll,
                        config::ToolbarItem::Forward,
                    ],
                    right: vec![config::ToolbarItem::Find, config::ToolbarItem::Print],
                }
            } else {
                self.reader_toolbar.clone()
            },
            toolbar_fold_right: self.toolbar_fold_right,
            in_junk: folder_kind == Some(FolderKind::Junk),
            restorable: matches!(folder_kind, Some(FolderKind::Trash | FolderKind::Junk)),
            snooze: if init_from_file {
                None
            } else {
                self.snooze_offer(account_id, folder_kind)
            },
            content_dark: self.message_theme.dark_override(),
            reader_style: self.reader_style(),
            reader_mode: self.effective_reader_mode(),
            zoom: self.zoom,
            zoom_default: self.zoom_default,
            reader_switch: self.reader_switch,
            theme_switch: self.theme_switch,
            account_chip: self.account_chip,
            reader_default: self.effective_reader_default(),
            tags: self.tags.clone(),
            pgp_labels: self.pgp_labels,
            fit_wide: self.fit_wide_mail,
            find_bottom: self.reader_find_bottom,
            single_key: self.single_key.clone(),
            gmail_keys: self.gmail_keys.clone(),
        }
    }

    /// The messages the router sends here (see `AppModel::route`).
    pub(super) fn on_popout(&mut self, msg: AppMsg, sender: ComponentSender<Self>) {
        match msg {
            AppMsg::OpenMessageWindow { message: m, thread } => {
                // Drafts open in the editor rather than a read-only window,
                // and a template opens a new message made from it (#360).
                if self.is_drafts_folder(m.account_id, m.folder_id) {
                    self.open_draft(m, false, HandOffFiles::default(), &sender);
                } else if self.folder_kind(m.account_id, m.folder_id) == Some(FolderKind::Templates)
                {
                    self.edit_as_new(m, &sender);
                } else {
                    self.mark_window_read(&m, thread.len() > 1);
                    // Popouts follow the reading pane's display order (#70).
                    let thread = display_thread(&thread, self.thread_newest_first);
                    self.open_message_window(m, thread, &sender);
                }
            }

            AppMsg::PopoutClosed(key) => {
                self.popouts.remove(&key);
                self.file_raws.remove(&key);
            }

            AppMsg::AddContactFrom { name, email } => {
                self.show_add_contact_dialog(&name, &email, &sender);
            }

            AppMsg::PopoutMoveTo { key, message, x, y } => {
                let Some(window) = self.popouts.get(&key).map(|p| p.window.clone()) else {
                    return;
                };
                let accounts =
                    self.picker_accounts(message.account_id, self.resolve_folder_path(&message));
                if accounts.is_empty() {
                    return;
                }
                let s = sender.input_sender().clone();
                let picked = (*message).clone();
                let closing = window.clone();
                crate::ui::folder_picker::show_folder_picker(
                    &window,
                    x,
                    y,
                    accounts,
                    None,
                    move |account_id, dest, _| {
                        let _ = s.send(AppMsg::MoveMessagesTo {
                            account_id,
                            dest,
                            messages: vec![picked.clone()],
                        });
                        // As Archive and Delete do: the message has left.
                        closing.close();
                    },
                );
            }

            AppMsg::PopoutCopyTo { key, message, x, y } => {
                let Some(window) = self.popouts.get(&key).map(|p| p.window.clone()) else {
                    return;
                };
                // A message from a file is in no folder: every folder of
                // every account that takes mail is somewhere to put it.
                let exclude = self.resolve_folder_path(&message);
                let accounts = self.copy_picker_accounts(message.account_id, exclude);
                if accounts.is_empty() {
                    return;
                }
                let s = sender.input_sender().clone();
                let picked = (*message).clone();
                crate::ui::folder_picker::show_folder_picker(
                    &window,
                    x,
                    y,
                    accounts,
                    None,
                    move |account_id, dest, _| {
                        let _ = s.send(AppMsg::CopyMessagesTo {
                            account_id,
                            dest,
                            messages: vec![picked.clone()],
                        });
                    },
                );
            }

            AppMsg::PopoutShortcut {
                action,
                message,
                thread,
            } => {
                self.run_popout_shortcut(action, *message, thread, &sender);
            }

            AppMsg::ViewSource => {
                if let Some(m) = self.current.clone() {
                    self.request_source(&m);
                }
            }
            _ => unreachable!("not routed to on_popout"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #94: what a pop-out reports carries its window's key, so a report
    /// read after the account list changed is dropped instead of acting
    /// on the account its ids name by then. Its closing always gets
    /// through: it only takes the window off the map.
    #[test]
    fn a_popout_report_carries_its_window() {
        match popout_output_msg((2, 7), MessageWindowOutput::Notice("hi".into())) {
            AppMsg::PopoutAction { key, msg } => {
                assert_eq!(key, (2, 7));
                assert!(matches!(*msg, AppMsg::Notice(ref t) if t == "hi"));
            }
            other => panic!("not carried with its window: {other:?}"),
        }
        assert!(matches!(
            popout_output_msg((2, 7), MessageWindowOutput::Closed),
            AppMsg::PopoutClosed((2, 7))
        ));
    }

    #[test]
    fn a_queued_popout_action_is_rejected_after_its_account_moves_or_window_closes() {
        let mut list = vec![
            account("id-a", "a@example.org"),
            account("id-b", "b@example.org"),
            account("id-c", "c@example.org"),
        ];
        let owners = popout_owners(&list, [2]);
        assert!(popout_action_allowed(Some(&owners), &list));
        list.remove(0);
        assert!(!popout_action_allowed(Some(&owners), &list));
        assert!(!popout_action_allowed(None, &list));
        assert!(!popout_action_allowed(Some(&[]), &list));
    }

    fn account(id: &str, email: &str) -> config::AccountConfig {
        config::AccountConfig {
            id: id.into(),
            email: email.into(),
            ..config::blank_account()
        }
    }

    /// The hazard (#88): a pop-out holds account ids, which are places in
    /// the list. Remove an account above it, and the place it holds names
    /// another account; the window must not stay open to act on it.
    #[test]
    fn a_removed_account_above_moves_the_others_and_closes_their_popouts() {
        let mut list = vec![
            account("id-a", "a@example.org"),
            account("id-b", "b@example.org"),
            account("id-c", "c@example.org"),
        ];
        let on_b = popout_owners(&list, [2]);
        let on_c = popout_owners(&list, [3]);
        list.remove(0);
        // Account id 2 now names C: B's pop-out would delete in C's folder.
        assert_eq!(
            AccountOwner::at(&list, 2),
            Some(AccountOwner {
                id: "id-c".into(),
                email: "c@example.org".into()
            })
        );
        assert!(!popout_still_valid(&on_b, &list), "B's window acts on C");
        assert!(!popout_still_valid(&on_c, &list), "C's account id is gone");
    }

    #[test]
    fn a_popout_stays_while_its_accounts_keep_their_places() {
        let mut list = vec![
            account("id-a", "a@example.org"),
            account("id-b", "b@example.org"),
            account("id-c", "c@example.org"),
        ];
        let on_a_and_b = popout_owners(&list, [1, 2, 1]);
        assert_eq!(on_a_and_b.len(), 2, "each account once");
        // An account below goes, and one is edited in place: same ids.
        list.remove(2);
        list[1].email = "b2@example.org".into();
        assert!(popout_still_valid(&on_a_and_b, &list));
        // The list put in another order is a change too.
        list.swap(0, 1);
        assert!(!popout_still_valid(&on_a_and_b, &list));
    }

    /// An account saved without an id goes by its address, and only while
    /// that address is its own.
    #[test]
    fn an_account_without_an_id_is_known_by_a_unique_address() {
        let mut list = vec![account("", "a@example.org"), account("", "b@example.org")];
        let on_a = popout_owners(&list, [1]);
        assert!(popout_still_valid(&on_a, &list));
        list.insert(0, account("", "b@example.org"));
        assert!(!popout_still_valid(&on_a, &list));
        let mut twins = vec![account("", "a@example.org"), account("", "a@example.org")];
        let on_first = popout_owners(&twins, [1]);
        assert!(
            !popout_still_valid(&on_first, &twins),
            "two accounts on one address"
        );
        twins.pop();
        assert!(popout_still_valid(&on_first, &twins));
        // An id given later is another account as far as the window knows.
        twins[0].id = "id-new".into();
        assert!(!popout_still_valid(&on_first, &twins));
    }
}
