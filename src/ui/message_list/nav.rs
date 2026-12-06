//! The selection and the keyboard: positions, the cursor, focus, and
//! stepping through conversations.

use super::layout::hold_top;
use super::threading::thread_slot;
use super::types::{MessageListInput, MessageListOutput, SelectionProbe};
use super::MessageList;
use crate::ui::message_row::Slot;
use adw::prelude::*;
use relm4::prelude::*;
use std::collections::HashSet;

/// What GTK held before a model replacement rebounded its row widgets.
pub(super) struct RowHandoff {
    focused: Option<Slot>,
    selected: Vec<Slot>,
    had_list_focus: bool,
}

impl MessageList {
    pub(super) fn capture_row_handoff(&self) -> RowHandoff {
        RowHandoff {
            focused: self
                .cursor_position()
                .and_then(|pos| self.shared.model.row(pos).map(|row| row.slot())),
            selected: self.slots_at(&self.selected_positions()),
            had_list_focus: self
                .list_view
                .root()
                .and_then(|root| root.focus())
                .is_some_and(|focus| {
                    focus == *self.list_view.upcast_ref::<gtk::Widget>()
                        || focus.is_ancestor(&self.list_view)
                }),
        }
    }

    /// Restore exact selection and keep keyboard focus on its message. If
    /// neither it nor a selected row survives, leave no row armed for Enter.
    pub(super) fn restore_row_handoff(&self, before: RowHandoff) {
        self.select_current_from_slots(&before.selected);
        if let Some(slot) = before.focused {
            let still_focused = self
                .cursor_position()
                .and_then(|pos| self.shared.model.row(pos))
                .is_some_and(|row| row.slot() == slot);
            if !still_focused {
                let target = self
                    .shown
                    .iter()
                    .position(|m| thread_slot(m) == slot)
                    .or_else(|| self.selected_positions().first().copied());
                if let Some(pos) = target {
                    self.focus_row(pos);
                } else {
                    self.clear_row_focus(before.had_list_focus);
                }
            }
        }
    }

    pub(crate) fn selection_probe(&self) -> SelectionProbe {
        SelectionProbe {
            selection: self.shared.selection.clone(),
            model: self.shared.model.clone(),
        }
    }

    /// The row the keyboard is on, if it is on one.
    pub(super) fn cursor_position(&self) -> Option<usize> {
        self.shared
            .bound_rows()
            .into_iter()
            .find(|r| r.has_focus_within())
            .and_then(|r| r.position())
    }

    /// The selected rows' positions, in list order.
    pub(super) fn selected_positions(&self) -> Vec<usize> {
        let set = self.shared.selection.selection();
        match gtk::BitsetIter::init_first(&set) {
            Some((iter, first)) => std::iter::once(first)
                .chain(iter)
                .map(|p| p as usize)
                .collect(),
            None => Vec::new(),
        }
    }

    pub(super) fn keys_at(&self, positions: &[usize]) -> Vec<(u32, u32)> {
        positions
            .iter()
            .filter(|&&p| !self.is_stub_at(p))
            .filter_map(|&p| self.shown.get(p).map(|m| (m.account_id, m.id)))
            .collect()
    }

    pub(super) fn slots_at(&self, positions: &[usize]) -> Vec<Slot> {
        positions
            .iter()
            .filter(|&&p| !self.is_stub_at(p))
            .filter_map(|&p| self.shown.get(p).map(|m| thread_slot(m)))
            .collect()
    }

    /// Select exactly these rows, telling GTK only if that changes anything.
    pub(super) fn select_positions(&self, positions: &[usize]) {
        let mut wanted: Vec<usize> = positions
            .iter()
            .copied()
            .filter(|&p| p < self.shown.len())
            .collect();
        wanted.sort_unstable();
        wanted.dedup();
        if wanted == self.selected_positions() {
            return;
        }
        let set = gtk::Bitset::new_empty();
        for p in &wanted {
            set.add(*p as u32);
        }
        let mask = gtk::Bitset::new_range(0, self.shown.len() as u32);
        self.shared.selection.set_selection(&set, &mask);
    }

    /// Select row `idx` and put the keyboard focus on it.
    ///
    /// Focus matters after a removal: GTK would otherwise pick a fallback of
    /// its own, which can be the top of the list — and moving focus scrolls
    /// the viewport with it, so the list appears to jump away from where the
    /// user was working (#19). Taking focus deliberately also means the
    /// single-key shortcuts carry on from the row that is now selected.
    pub(super) fn select_and_focus(&self, idx: usize) {
        if idx < self.shown.len() {
            self.shared.selection.select_item(idx as u32, false);
            self.focus_row(idx);
        }
    }

    /// Bring row `idx` into view and give it the keyboard. Scrolling with
    /// FOCUS only moves the list's own focus item; the keyboard follows it
    /// only when the list already has it.
    pub(super) fn focus_row(&self, idx: usize) {
        if idx < self.shown.len() {
            self.list_view
                .scroll_to(idx as u32, gtk::ListScrollFlags::FOCUS, None);
            self.reveal_first_heading(idx);
            self.list_view.grab_focus();
        }
    }

    /// A swapped-away focused message with no selected survivor must leave
    /// no row armed for Enter. The window can focus the list again by Tab.
    ///
    /// Unsetting the focus alone is not enough (#40). When the model swap
    /// hides the focused row's widget, GtkWindow arms a deferred "move
    /// focus" for it, and at the next after-paint walks up from that row
    /// and grabs focus on the first parent that takes it: the list view,
    /// which hands it to the item at its own focus position, row 0. Setting
    /// focus to `None` does not disarm that; only focusing a visible widget
    /// does. So the root takes the focus for a moment, which cancels the
    /// pending move, and then lets it go.
    pub(super) fn clear_row_focus(&self, had_list_focus: bool) {
        self.shared.set_cursor(None);
        if let Some(root) = self.list_view.root() {
            if had_list_focus
                || root.focus().is_some_and(|focus| {
                    focus == *self.list_view.upcast_ref::<gtk::Widget>()
                        || focus.is_ancestor(&self.list_view)
                })
            {
                root.set_focus(Some(root.upcast_ref::<gtk::Widget>()));
                root.set_focus(gtk::Widget::NONE);
            }
        }
    }

    /// A `scroll_to` the first row lines it up with the top, leaving the
    /// date heading over it out of sight (#435): the list goes back to its
    /// very top once laid out.
    pub(super) fn reveal_first_heading(&self, idx: usize) {
        if let (0, true, Some(s)) = (idx, self.day_headings, &self.scroller) {
            hold_top(&s.vadjustment(), &self.shared);
        }
    }

    /// End Gmail's checking (#392): the row now selected, if it is one, opens.
    pub(super) fn stop_checking(&mut self, sender: &ComponentSender<Self>) {
        if std::mem::take(&mut self.checking) {
            let _ = sender.output(MessageListOutput::Checked(None));
            // Told even when GTK's selection stays as it was: a lone checked
            // row is selected already, and opening it changes nothing there.
            sender.input(MessageListInput::SelectionChanged);
        }
    }

    /// The row `delta` conversations away from `from`, clamped to the list:
    /// the replies of a conversation opened out in the list are stepped
    /// over, as Gmail's j and k move between conversations (#392), and so
    /// are folded date headings (#659). From no row, the first step lands on
    /// the top or the bottom one.
    pub(super) fn conversation_step(&self, from: Option<usize>, delta: i32) -> usize {
        let pos = self.conversation_step_any(from, delta);
        if !self.is_stub_at(pos) {
            return pos;
        }
        self.mail_row_from(pos, delta)
            .or_else(|| self.mail_row_from(pos, -delta))
            .unwrap_or(pos)
    }

    fn conversation_step_any(&self, from: Option<usize>, delta: i32) -> usize {
        let last = self.shown.len().saturating_sub(1);
        let is_child = |p: usize| {
            self.is_stub_at(p) || self.shared.model.row(p).is_some_and(|r| r.meta.is_child)
        };
        let Some(mut pos) = from.filter(|&p| p <= last) else {
            let mut p = if delta > 0 { 0 } else { last };
            while p > 0 && is_child(p) {
                p -= 1;
            }
            return p;
        };
        for _ in 0..delta.unsigned_abs() {
            let mut p = pos;
            loop {
                if delta > 0 {
                    if p == last {
                        break;
                    }
                    p += 1;
                } else {
                    if p == 0 {
                        break;
                    }
                    p -= 1;
                }
                if !is_child(p) {
                    break;
                }
            }
            if is_child(p) {
                // Only replies past here: stay on the conversation already
                // reached.
                break;
            }
            pos = p;
        }
        pos
    }

    /// Where deletion advances to, once the row at `idx` is gone: the row now
    /// occupying that slot when the user was moving down the list, the row
    /// above it when they were moving up. Clamped to the list either way.
    pub(super) fn advance_index(&self, idx: usize) -> usize {
        let next = if self.nav_direction < 0 {
            idx.saturating_sub(1)
        } else {
            idx
        };
        let next = next.min(self.shown.len().saturating_sub(1));
        // Not onto a folded date heading (#659): the next message past it.
        let step = if self.nav_direction < 0 { -1 } else { 1 };
        self.mail_row_from(next, step)
            .or_else(|| self.mail_row_from(next, -step))
            .unwrap_or(next)
    }

    /// Put keyboard focus on row `idx` without touching selection — the
    /// counterpart to `select_and_focus` for a row that wasn't the one being
    /// viewed. Used when a removed row held focus but wasn't the viewed
    /// message (e.g. deleted via its own row action while browsing further
    /// down the list).
    pub(super) fn focus_only(&self, idx: usize) {
        self.focus_row(idx);
        self.hide_focus_ring();
    }

    /// Drop the window's focus-visible flag after a *programmatic* focus grab:
    /// the reclaimed row keeps keyboard focus (arrow keys resume from it), but
    /// no accent focus ring appears around a row the user never navigated to.
    /// The next real key press turns the ring back on, as normal.
    pub(super) fn hide_focus_ring(&self) {
        if let Some(win) = self
            .list_view
            .root()
            .and_then(|r| r.downcast::<gtk::Window>().ok())
        {
            win.set_focus_visible(false);
        }
    }

    /// Re-apply the whole selection (the viewed message plus any multi-selected
    /// rows) so it persists across rebuilds — background syncs included — until
    /// the user clicks away.
    pub(super) fn select_current(&self) {
        let positions: Vec<usize> = self
            .selected_ids
            .iter()
            .filter_map(|key| {
                let folder = (self.selected_id == Some(*key))
                    .then_some(self.selected_folder)
                    .flatten();
                self.shown.iter().position(|m| {
                    (m.account_id, m.id) == *key
                        && folder.is_none_or(|folder| folder == m.folder_id)
                })
            })
            .collect();
        self.select_positions(&positions);
    }

    /// Any model replacement may move two rows with the same account and UID
    /// to different places. Prefer the exact slots GTK selected before it;
    /// unresolved logical keys still serve programmatic reader selections.
    pub(super) fn select_current_from_slots(&self, before: &[Slot]) {
        let mut pending: HashSet<_> = self.selected_ids.iter().copied().collect();
        let exact: HashSet<_> = before
            .iter()
            .copied()
            .filter(|&(account, _, id)| pending.contains(&(account, id)))
            .collect();
        for &(account, _, id) in &exact {
            pending.remove(&(account, id));
        }
        let positions: Vec<_> = self
            .shown
            .iter()
            .enumerate()
            .filter_map(|(pos, m)| {
                (exact.contains(&thread_slot(m)) || pending.remove(&(m.account_id, m.id)))
                    .then_some(pos)
            })
            .collect();
        self.select_positions(&positions);
    }
}
