//! Printable single-key overrides, separate for the standard and Gmail maps.
use super::{KeyMode, Shortcut, WindowCompose};
use gtk::gdk::Key;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Bindings {
    pub(crate) standard: BTreeMap<String, String>,
    pub(crate) gmail: BTreeMap<String, String>,
}

pub(crate) struct Action {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) shortcut: Shortcut,
    pub(crate) key: Option<char>,
}

pub(crate) fn actions(gmail: bool) -> Vec<Action> {
    let mut out = Vec::new();
    let mut add = |id: &str, title: &str, standard, alternate, a, b| {
        let shortcut = if gmail { alternate } else { standard };
        if let Some(shortcut) = shortcut {
            out.push(Action {
                id: id.into(),
                title: title.into(),
                shortcut,
                key: if gmail { b } else { a },
            });
        }
    };
    use Shortcut::*;
    for (id, title, a, b, ka, kb) in [
        ("next", "Next message", NextMessage, MoveCursor(1), 'j', 'j'),
        (
            "previous",
            "Previous message",
            PrevMessage,
            MoveCursor(-1),
            'k',
            'k',
        ),
        ("open", "Open message", OpenMessage, OpenCursor, 'l', 'o'),
        ("back", "Back to list", BackToList, BackToList, 'h', 'u'),
        (
            "next_in_thread",
            "Next in conversation",
            NextInThread,
            NextInThread,
            'w',
            'n',
        ),
        (
            "previous_in_thread",
            "Previous in conversation",
            PrevInThread,
            PrevInThread,
            'b',
            'p',
        ),
        (
            "select",
            "Toggle selection",
            ToggleSelect,
            ToggleSelect,
            'x',
            'x',
        ),
        ("reply", "Reply", Reply, Reply, 'r', 'r'),
        ("reply_all", "Reply all", ReplyAll, ReplyAll, 'R', 'a'),
        ("forward", "Forward", Forward, Forward, 'f', 'f'),
        ("archive", "Archive", Archive, Archive, 'a', 'e'),
        ("delete", "Move to Trash", Delete, Delete, 'd', '#'),
        ("spam", "Mark as Spam", Spam, Spam, '!', '!'),
        ("star", "Toggle star", Star, Star, 's', 's'),
        ("compose", "New message", Compose, Compose, 'c', 'c'),
        ("search", "Search", Search, Search, '/', '/'),
        ("help", "Keyboard shortcuts", Shortcuts, Shortcuts, '?', '?'),
        ("snooze", "Snooze", Snooze, Snooze, 'z', 'b'),
        (
            "clear_tags",
            "Remove all tags",
            ClearTags,
            ClearTags,
            '0',
            '0',
        ),
    ] {
        add(id, title, Some(a), Some(b), Some(ka), Some(kb));
    }
    add(
        "toggle_read",
        "Toggle read",
        Some(ToggleRead),
        None,
        Some('m'),
        None,
    );
    add(
        "delete_forever",
        "Delete permanently",
        Some(DeleteForever),
        None,
        Some('D'),
        None,
    );
    for (id, title, action, key) in [
        ("undo", "Undo", Undo, 'z'),
        ("move", "Move to folder", MoveTo, 'v'),
        ("labels", "Choose tags", Label, 'l'),
        ("mark_read", "Mark as read", MarkRead(true), 'I'),
        ("mark_unread", "Mark as unread", MarkRead(false), 'U'),
        ("unread_from", "Mark unread from here", MarkUnreadFrom, '_'),
        ("expand", "Expand conversation", FoldAll(false), ';'),
        ("collapse", "Collapse conversation", FoldAll(true), ':'),
        ("refresh", "Refresh", Refresh, 'N'),
        (
            "reply_window",
            "Reply in a new window",
            InWindow(WindowCompose::Reply),
            'R',
        ),
        (
            "reply_all_window",
            "Reply all in a new window",
            InWindow(WindowCompose::ReplyAll),
            'A',
        ),
        (
            "forward_window",
            "Forward in a new window",
            InWindow(WindowCompose::Forward),
            'F',
        ),
        (
            "compose_window",
            "Compose in a new window",
            InWindow(WindowCompose::New),
            'd',
        ),
    ] {
        add(id, title, None, Some(action), None, Some(key));
    }
    for n in 1..=9 {
        out.push(Action {
            id: format!("tag_{n}"),
            title: format!("Tag {n}"),
            shortcut: Tag(n),
            key: char::from_digit(n.into(), 10),
        });
    }
    out
}

impl Bindings {
    pub(crate) fn profile(&self, gmail: bool) -> &BTreeMap<String, String> {
        if gmail {
            &self.gmail
        } else {
            &self.standard
        }
    }
    pub(crate) fn profile_mut(&mut self, gmail: bool) -> &mut BTreeMap<String, String> {
        if gmail {
            &mut self.gmail
        } else {
            &mut self.standard
        }
    }
}

fn character(value: &str) -> Result<Option<char>, String> {
    if value.is_empty() {
        return Ok(None);
    }
    let mut chars = value.chars();
    let c = chars.next().unwrap();
    if chars.next().is_some() || (c.is_whitespace() || c.is_control()) {
        return Err("Use one printable character, or leave empty to disable.".into());
    }
    Ok(Some(c))
}

fn key(c: char) -> Key {
    // SAFETY: GDK returns a valid key value for this Unicode scalar.
    unsafe { gtk::glib::translate::from_glib(gtk::gdk::ffi::gdk_unicode_to_keyval(c as u32)) }
}

fn base(c: char, gmail: bool) -> Option<Shortcut> {
    if gmail {
        super::gmail_shortcut_for(key(c), c.is_ascii_uppercase())
    } else {
        super::shortcut_for(key(c), c.is_ascii_uppercase())
    }
}

pub(crate) fn validate(profile: &BTreeMap<String, String>, gmail: bool) -> Result<(), String> {
    let catalog = actions(gmail);
    let mut used = BTreeMap::new();
    for (id, value) in profile {
        let action = catalog
            .iter()
            .find(|a| a.id == *id)
            .ok_or_else(|| format!("Unknown shortcut: {id}"))?;
        let Some(c) = character(value)? else { continue };
        if gmail && matches!(c, 'g' | '*') {
            return Err("g and * are reserved for Gmail key sequences.".into());
        }
        if let Some(other) = used.insert(c, &action.title) {
            return Err(format!(
                "{c} is assigned to both {other} and {}.",
                action.title
            ));
        }
        if let Some(default) = base(c, gmail).filter(|s| *s != action.shortcut) {
            let owner = catalog.iter().find(|a| a.shortcut == default);
            if owner.is_none_or(|a| !profile.contains_key(&a.id)) {
                return Err(format!(
                    "{c} is already assigned. Reassign or disable its existing action first."
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn resolve(bindings: &Bindings, gmail: bool, key: Key, shift: bool) -> Option<Shortcut> {
    let profile = bindings.profile(gmail);
    if profile.is_empty() {
        return if gmail {
            super::gmail_shortcut_for(key, shift)
        } else {
            super::shortcut_for(key, shift)
        };
    }
    let catalog = actions(gmail);
    if let Some(c) = key.to_unicode() {
        for action in &catalog {
            if profile
                .get(&action.id)
                .is_some_and(|v| character(v).ok().flatten() == Some(c))
            {
                return Some(action.shortcut);
            }
        }
    }
    let action = if gmail {
        super::gmail_shortcut_for(key, shift)
    } else {
        super::shortcut_for(key, shift)
    }?;
    if catalog
        .iter()
        .any(|a| a.shortcut == action && profile.contains_key(&a.id))
    {
        None
    } else {
        Some(action)
    }
}

thread_local! { static CUSTOM: std::cell::RefCell<Bindings> = Default::default(); }

pub(crate) fn load() {
    let mut bindings: Bindings =
        crate::config::read_toml(crate::config::config_file("shortcuts.toml")).unwrap_or_default();
    for gmail in [false, true] {
        if let Err(e) = validate(bindings.profile(gmail), gmail) {
            tracing::warn!("ignoring invalid shortcut overrides: {e}");
            bindings.profile_mut(gmail).clear();
        }
    }
    CUSTOM.with(|c| *c.borrow_mut() = bindings);
}

pub(crate) fn current() -> Bindings {
    CUSTOM.with(|c| c.borrow().clone())
}

pub(crate) fn save(bindings: Bindings) -> Result<(), String> {
    let path = crate::config::config_file("shortcuts.toml").ok_or("No configuration directory")?;
    write_bindings(&path, &bindings)?;
    CUSTOM.with(|c| *c.borrow_mut() = bindings);
    Ok(())
}

fn write_bindings(path: &std::path::Path, bindings: &Bindings) -> Result<(), String> {
    validate(&bindings.standard, false)?;
    validate(&bindings.gmail, true)?;
    std::fs::create_dir_all(path.parent().ok_or("No configuration directory")?)
        .map_err(|e| e.to_string())?;
    let text = toml::to_string_pretty(bindings).map_err(|e| e.to_string())?;
    let temporary = path.with_extension("toml.tmp");
    crate::config::write_private(&temporary, &text).map_err(|e| e.to_string())?;
    std::fs::rename(&temporary, path).map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) fn mapped(key: Key, shift: bool, gmail: bool) -> Option<Shortcut> {
    CUSTOM.with(|c| resolve(&c.borrow(), gmail, key, shift))
}

/// Tag keys must reach the window before the list's type-ahead or WebKit.
/// System/modifier combinations are never single-key tag actions.
pub(crate) fn tag_press(key: Key, state: gtk::gdk::ModifierType, gmail: bool) -> Option<Shortcut> {
    use gtk::gdk::ModifierType as M;
    if state
        .intersects(M::CONTROL_MASK | M::ALT_MASK | M::SUPER_MASK | M::META_MASK | M::HYPER_MASK)
    {
        return None;
    }
    mapped(key, state.contains(M::SHIFT_MASK), gmail)
        .filter(|s| matches!(s, Shortcut::Tag(_) | Shortcut::ClearTags))
}

pub(crate) fn tag_hint(index: usize) -> Option<String> {
    let gmail = match super::key_mode() {
        KeyMode::Off => return None,
        KeyMode::Gmail => true,
        KeyMode::Single => false,
    };
    if index >= 9 {
        return None;
    }
    Some(CUSTOM.with(|c| {
        c.borrow()
            .profile(gmail)
            .get(&format!("tag_{}", index + 1))
            .cloned()
            .unwrap_or_else(|| (index + 1).to_string())
    }))
    .filter(|s: &String| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remapping_removes_old_aliases_and_survives_roundtrip() {
        let mut b = Bindings::default();
        b.standard.insert("tag_1".into(), "q".into());
        assert!(validate(&b.standard, false).is_ok());
        assert_eq!(resolve(&b, false, Key::q, false), Some(Shortcut::Tag(1)));
        assert_eq!(resolve(&b, false, Key::_1, false), None);
        assert_eq!(resolve(&b, false, Key::KP_1, false), None);
        assert_eq!(
            toml::from_str::<Bindings>(&toml::to_string(&b).unwrap()).unwrap(),
            b
        );
    }
    #[test]
    fn conflicts_reserved_sequences_and_invalid_keys_are_rejected() {
        let mut p = BTreeMap::from([("reply".into(), "a".into())]);
        assert!(validate(&p, false).is_err());
        p.insert("archive".into(), "".into());
        assert!(validate(&p, false).is_ok());
        p.insert("tag_1".into(), "a".into());
        assert!(validate(&p, false).is_err());
        for bad in ["g", "*", "Ctrl+r", " ", "\n"] {
            assert!(validate(&BTreeMap::from([("reply".into(), bad.into())]), true).is_err());
        }
    }
    #[test]
    fn unicode_keys_and_uppercase_bindings_are_distinct() {
        let mut b = Bindings::default();
        b.standard.insert("tag_1".into(), "é".into());
        b.standard.insert("tag_2".into(), "Q".into());
        assert!(validate(&b.standard, false).is_ok());
        assert_eq!(resolve(&b, false, key('é'), false), Some(Shortcut::Tag(1)));
        assert_eq!(resolve(&b, false, Key::Q, true), Some(Shortcut::Tag(2)));
        assert_eq!(resolve(&b, false, Key::q, false), None);
    }

    #[test]
    fn tag_capture_leaves_modifier_combinations_alone() {
        use gtk::gdk::ModifierType as M;
        assert_eq!(
            tag_press(Key::KP_1, M::empty(), false),
            Some(Shortcut::Tag(1))
        );
        for modifier in [M::CONTROL_MASK, M::ALT_MASK, M::SUPER_MASK, M::META_MASK] {
            assert_eq!(tag_press(Key::_1, modifier, false), None);
        }
        assert_eq!(tag_press(Key::r, M::empty(), false), None);
    }

    #[test]
    fn saved_bindings_are_private_and_invalid_changes_leave_them_intact() {
        let dir = std::env::temp_dir().join(format!(
            "hylki-shortcuts-{}",
            crate::rng::token(16).unwrap()
        ));
        let path = dir.join("shortcuts.toml");
        let mut bindings = Bindings::default();
        bindings.standard.insert("tag_1".into(), "q".into());
        write_bindings(&path, &bindings).unwrap();
        let original = std::fs::read_to_string(&path).unwrap();
        assert_eq!(toml::from_str::<Bindings>(&original).unwrap(), bindings);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
                0
            );
        }
        bindings.standard.insert("reply".into(), "q".into());
        assert!(write_bindings(&path, &bindings).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn profiles_and_disabled_actions_are_independent() {
        let mut b = Bindings::default();
        b.standard.insert("reply".into(), "".into());
        assert_eq!(resolve(&b, false, Key::r, false), None);
        assert_eq!(resolve(&b, true, Key::r, false), Some(Shortcut::Reply));
    }
}

/// Edit the active map using the app's existing libadwaita preference rows.
pub(crate) fn show(parent: &gtk::Window) {
    use crate::i18n::i18n;
    use adw::prelude::*;
    let gmail = super::key_mode() == KeyMode::Gmail;
    let bindings = current();
    let win = adw::Window::builder()
        .transient_for(parent)
        .modal(true)
        .title(i18n("Custom shortcuts"))
        .default_width(480)
        .default_height(620)
        .build();
    let layout = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new(
        &i18n("Custom shortcuts"),
        &i18n(if gmail { "Gmail keys" } else { "Standard keys" }),
    )));
    let reset = gtk::Button::with_label(&i18n("Reset"));
    let apply = gtk::Button::with_label(&i18n("Save"));
    apply.add_css_class("suggested-action");
    header.pack_start(&reset);
    header.pack_end(&apply);
    layout.append(&header);
    let page = adw::PreferencesPage::new();
    let group = adw::PreferencesGroup::new();
    group.set_description(Some(&i18n("Use one printable character per action. Uppercase means Shift. Leave empty to disable. Changes affect this key layout only; Ctrl/Alt shortcuts and Gmail sequences keep their defaults.")));
    let rows = std::rc::Rc::new(
        actions(gmail)
            .into_iter()
            .map(|action| {
                let row = adw::EntryRow::new();
                row.set_title(&i18n(&action.title));
                let default = action.key.map(|c| c.to_string()).unwrap_or_default();
                row.set_text(bindings.profile(gmail).get(&action.id).unwrap_or(&default));
                group.add(&row);
                (action, row)
            })
            .collect::<Vec<_>>(),
    );
    page.add(&group);
    layout.append(&page);
    page.set_vexpand(true);
    let error = gtk::Label::new(None);
    error.set_wrap(true);
    error.add_css_class("error");
    error.set_visible(false);
    error.set_margin_start(12);
    error.set_margin_end(12);
    error.set_margin_bottom(12);
    layout.append(&error);
    let reset_rows = rows.clone();
    reset.connect_clicked(move |_| {
        for (action, row) in reset_rows.iter() {
            row.set_text(&action.key.map(|c| c.to_string()).unwrap_or_default());
        }
    });
    let close = win.downgrade();
    apply.connect_clicked(move |_| {
        let mut bindings = current();
        let profile = bindings.profile_mut(gmail);
        profile.clear();
        for (action, row) in rows.iter() {
            let value = row.text().to_string();
            if value != action.key.map(|c| c.to_string()).unwrap_or_default() {
                profile.insert(action.id.clone(), value);
            }
        }
        match save(bindings) {
            Ok(()) => {
                if let Some(win) = close.upgrade() {
                    win.close();
                }
            }
            Err(e) => {
                error.set_text(&e);
                error.set_visible(true);
            }
        }
    });
    win.set_content(Some(&layout));
    win.present();
}

#[cfg(test)]
mod editor_tests {
    use super::*;
    use adw::prelude::*;

    #[test]
    #[ignore = "needs a GTK display"]
    fn polish_shortcut_editor_reset_and_cancel_do_not_change_live_bindings() {
        gtk::init().unwrap();
        adw::init().unwrap();
        let mut before = Bindings::default();
        before.standard.insert("tag_1".into(), "q".into());
        CUSTOM.with(|c| *c.borrow_mut() = before.clone());
        super::super::set_key_mode(true, false);
        let parent = gtk::Window::new();
        show(&parent);
        let tops = gtk::Window::toplevels();
        let win = (0..tops.n_items())
            .filter_map(|i| tops.item(i).and_downcast::<adw::Window>())
            .find(|w| w.title().is_some_and(|s| s == "Custom shortcuts"))
            .unwrap();
        fn walk(widget: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
            out.push(widget.clone());
            let mut child = widget.first_child();
            while let Some(w) = child {
                child = w.next_sibling();
                walk(&w, out);
            }
        }
        let mut widgets = Vec::new();
        walk(win.upcast_ref(), &mut widgets);
        let entry = widgets
            .iter()
            .find_map(|w| {
                w.clone()
                    .downcast::<adw::EntryRow>()
                    .ok()
                    .filter(|r| r.title() == "Tag 1")
            })
            .unwrap();
        assert_eq!(entry.text(), "q");
        let reset = widgets
            .iter()
            .find_map(|w| {
                w.clone()
                    .downcast::<gtk::Button>()
                    .ok()
                    .filter(|b| b.label().is_some_and(|s| s == "Reset"))
            })
            .unwrap();
        reset.emit_clicked();
        assert_eq!(entry.text(), "1");
        assert_eq!(current(), before, "Reset must wait for Save");
        win.close();
        assert_eq!(current(), before, "closing without Save must discard edits");
        CUSTOM.with(|c| *c.borrow_mut() = Bindings::default());
    }
}
