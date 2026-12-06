//! Tests of privacy.toml's migrations, the keyring thread, accounts.toml
//! and state.toml.

use super::{
    decode_gallery_folder, encode_gallery_folder, ConfigFile, ListColumn, PrivacyFile, StateFile,
};

/// A section once kept in the unified section moves above the accounts
/// where its switch was on, and off where it was off; one already
/// placed stays put.
#[test]
fn unified_placements_move_out() {
    use super::{LegacySwitches, SectionPlacement::*};
    let text = "filtered_placement = \"all_inboxes\"\nunified_filtered = true\n\
                tags_placement = \"all_inboxes\"\nunified_tags = false\n\
                favorites_placement = \"below_accounts\"\nshow_contacts = false\n";
    let mut file: PrivacyFile = toml::from_str(text).unwrap();
    let old: LegacySwitches = toml::from_str(text).unwrap();
    assert!(old.place(&mut file));
    assert_eq!(file.filtered_placement, AboveAccounts);
    assert_eq!(file.tags_placement, Off);
    assert_eq!(file.favorites_placement, BelowAccounts);
    // A file from before the key: its old switch decides.
    assert_eq!(file.contacts_placement, Off);
    assert!(!old.place(&mut file));
    assert_eq!(PrivacyFile::default().contacts_placement, Footer);
}

/// Contacts moves to the footer once, from wherever it was put
/// unless it was off; afterwards it stays where it is put.
#[test]
fn contacts_moves_to_the_footer_once() {
    use super::SectionPlacement::*;
    let mut file: PrivacyFile =
        toml::from_str("contacts_placement = \"above_accounts\"\n").unwrap();
    assert!(super::apply_new_defaults(&mut file));
    assert_eq!(file.contacts_placement, Footer);
    file.contacts_placement = BelowAccounts;
    super::apply_new_defaults(&mut file);
    assert_eq!(file.contacts_placement, BelowAccounts);
    let mut off: PrivacyFile = toml::from_str("contacts_placement = \"off\"\n").unwrap();
    super::apply_new_defaults(&mut off);
    assert_eq!(off.contacts_placement, Off);
}

/// The keyring thread runs what is queued in order, a call made from
/// another thread waits behind it, one made on the keyring thread itself
/// runs at once, and the drain waits for the queue (#466).
#[test]
fn the_keyring_thread_keeps_the_order() {
    use std::sync::{Arc, Mutex};
    let seen = Arc::new(Mutex::new(Vec::new()));
    for i in 0..5 {
        let seen = seen.clone();
        super::keyring_later(move || {
            std::thread::sleep(std::time::Duration::from_millis(10));
            seen.lock().unwrap().push(i);
        });
    }
    let after = {
        let seen = seen.clone();
        super::on_keyring_thread(move || {
            let inline = super::on_keyring_thread(|| 7);
            seen.lock().unwrap().push(inline);
            seen.lock().unwrap().len()
        })
    };
    assert_eq!(after, 6, "the blocking call waited for the queue");
    let seen_late = seen.clone();
    super::keyring_later(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        seen_late.lock().unwrap().push(9);
    });
    assert!(super::keyring_drain(std::time::Duration::from_secs(5)));
    assert_eq!(*seen.lock().unwrap(), vec![0, 1, 2, 3, 4, 7, 9]);
}

/// An account with a protocol this build does not know (an EWS account
/// from 1.44.0-beta.5) leaves the others readable.
#[test]
fn an_unknown_protocol_keeps_the_file_readable() {
    let account = |email: &str, protocol: &str| {
        format!("[[accounts]]\nname = \"\"\nemail = \"{email}\"\nimap_host = \"\"\nusername = \"\"\nprotocol = \"{protocol}\"\n")
    };
    let text = account("a@x", "ews") + &account("b@x", "jmap");
    let cfg: ConfigFile = toml::from_str(&text).expect("parses");
    assert_eq!(cfg.accounts.len(), 2);
    assert_eq!(cfg.accounts[0].protocol, super::Protocol::Imap);
    assert_eq!(cfg.accounts[1].protocol, super::Protocol::Jmap);
}

/// #431: a file from before the badge choice keeps what its switch
/// said, and the choice, once made, wins over the switch.
#[test]
fn launcher_badge_follows_the_old_switch() {
    use super::LauncherBadge::*;
    let read = |text: &str| {
        toml::from_str::<PrivacyFile>(text)
            .unwrap()
            .launcher_badge()
    };
    assert_eq!(read(""), AllUnread);
    assert_eq!(read("launcher_count = true"), AllUnread);
    assert_eq!(read("launcher_count = false"), Off);
    assert_eq!(
        read("launcher_count = true\nlauncher_badge = \"new_since_front\""),
        NewSinceFront
    );
    assert_eq!(read("launcher_count = true\nlauncher_badge = \"off\""), Off);
    let saved = PrivacyFile {
        launcher_count: true,
        launcher_badge: Some(NewSinceFront),
        ..Default::default()
    };
    assert_eq!(read(&toml::to_string(&saved).unwrap()), NewSinceFront);
}

/// #367: a sidebar file from before Favorites has none, and the list
/// starts open; the entries come back in the order they were added.
#[test]
fn favorites_load_in_order() {
    let old: super::SidebarFile = toml::from_str("icon_only = false").expect("parses");
    assert!(old.favorites.is_empty() && old.favorites_expanded);
    let new: super::SidebarFile =
        toml::from_str("favorites = [\"b@x\\tWork\", \"a@x\\tINBOX\"]").expect("parses");
    assert_eq!(
        new.favorites,
        vec!["b@x\tWork".to_string(), "a@x\tINBOX".to_string()]
    );
}

/// #369: unified Junk and Trash are off in a file that predates them,
/// and list after Archive, in an account's own order. Snoozed (#542) is
/// on, and closes the run.
#[test]
fn unified_junk_and_trash_start_off() {
    use crate::models::FolderKind::*;
    let kinds: super::UnifiedKinds = toml::from_str("starred = false").expect("parses");
    assert!(!kinds.junk && !kinds.trash && kinds.snoozed && kinds.archive);
    assert_eq!(kinds.listed(), vec![Sent, Drafts, Archive, Snoozed]);
    let all = super::UnifiedKinds {
        junk: true,
        trash: true,
        ..Default::default()
    };
    assert_eq!(
        all.listed(),
        vec![Starred, Sent, Drafts, Archive, Junk, Trash, Snoozed]
    );
    assert_eq!(
        super::UnifiedKinds {
            trash: true,
            ..super::UnifiedKinds::NONE
        }
        .listed(),
        vec![Trash]
    );
}

/// #334: the saved columns come back in order; a name this version does
/// not know, or a repeat, is dropped, and the subject is never missing.
#[test]
fn list_columns_keep_their_order_and_the_subject() {
    let keys = |k: &[&str]| k.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        ListColumn::from_keys(&keys(&["date", "subject", "star", "date", "colour"])),
        vec![ListColumn::Date, ListColumn::Subject, ListColumn::Star]
    );
    assert_eq!(
        ListColumn::from_keys(&keys(&["star", "sender", "date"])),
        vec![
            ListColumn::Star,
            ListColumn::Sender,
            ListColumn::Subject,
            ListColumn::Date
        ]
    );
    assert_eq!(
        ListColumn::from_keys(&ListColumn::to_keys(&ListColumn::DEFAULT)),
        ListColumn::DEFAULT.to_vec()
    );
    // Dragged widths keep their column, within reason; an unknown
    // column's is dropped.
    let saved: std::collections::BTreeMap<String, i32> = [
        ("sender".into(), 240),
        ("date".into(), 5),
        ("colour".into(), 90),
    ]
    .into_iter()
    .collect();
    let widths = super::list_column_widths_from(&saved);
    assert_eq!(widths.len(), 2);
    assert_eq!(widths[&ListColumn::Sender], 240);
    assert_eq!(widths[&ListColumn::Date], 32);
    assert_eq!(
        super::list_column_widths_to(&widths).get("sender"),
        Some(&240)
    );
    // A settings file from before the columns has the old layout.
    let old: PrivacyFile = toml::from_str("list_layout = \"single_line\"").unwrap();
    assert_eq!(
        ListColumn::from_keys(&old.list_columns),
        ListColumn::DEFAULT.to_vec()
    );
}

/// Every gallery folder override survives the trip to the file and back,
/// including the paths servers really use: dots, slashes, spaces, UTF-7.
#[test]
fn a_gallery_folder_override_round_trips() {
    let cases = [
        (1, "INBOX", true),
        (2, "INBOX.Sent", false),
        (3, "Archive/2026", true),
        (7, "Saved Mail", false),
        (11, "INBOX.&AMQA5gDo-", true),
    ];
    for (id, path, on) in cases {
        let encoded = encode_gallery_folder(id, path, on);
        assert_eq!(
            decode_gallery_folder(&encoded),
            Some((id, path.to_string(), on)),
            "{path} did not survive the round trip",
        );
    }
}

/// A line that is not in the stored shape is dropped, not guessed at.
#[test]
fn a_malformed_gallery_override_is_skipped() {
    for bad in ["", "1", "1\tInbox", "notanid\tInbox\t1", "1\t\t1"] {
        assert_eq!(
            decode_gallery_folder(bad),
            None,
            "{bad:?} should not decode"
        );
    }
}

/// A first run with no state file must land on the `#[serde(default = …)]`
/// each field declares, not on the zero its type happens to have: the
/// gallery's two master switches start on, and the panes have real widths.
#[test]
fn a_missing_state_file_falls_back_to_the_declared_defaults() {
    let fresh: StateFile = toml::from_str("").expect("an empty state document must parse");
    assert!(fresh.gallery_archive);
    assert!(fresh.gallery_other);
    assert_eq!(
        fresh.gallery_thumb_width,
        super::default_gallery_thumb_width()
    );
    assert_eq!(fresh.list_pane_width, super::default_list_pane_width());
}

/// A share of the window the list cannot have reads as none, and the list
/// keeps its width instead (#648).
#[test]
fn a_list_share_out_of_range_reads_as_unset() {
    assert_eq!(super::list_share(0.4), 0.4);
    for bad in [0.0, 0.01, 0.99, 1.4, -0.3, f64::NAN] {
        assert_eq!(super::list_share(bad), 0.0, "{bad}");
    }
}

#[test]
fn plain_string_aliases_still_load() {
    // The pre-per-alias-SMTP format (#34): a bare array of identity strings.
    let cfg: ConfigFile = toml::from_str(
        r#"
        [[accounts]]
        name = "Ann"
        email = "ann@example.org"
        imap_host = "imap.example.org"
        username = "ann"
        aliases = ["Ann Work <ann@work.org>", "ann@shop.org"]
        "#,
    )
    .unwrap();
    let aliases = &cfg.accounts[0].aliases;
    assert_eq!(aliases.len(), 2);
    assert_eq!(aliases[0].identity, "Ann Work <ann@work.org>");
    assert_eq!(aliases[0].address(), "ann@work.org");
    assert!(
        !aliases[0].has_own_smtp(),
        "a plain alias rides the account's SMTP"
    );
    assert_eq!(aliases[1].address(), "ann@shop.org");
}

#[test]
fn aliases_can_carry_their_own_smtp() {
    let cfg: ConfigFile = toml::from_str(
        r#"
        [[accounts]]
        name = "Ann"
        email = "ann@example.org"
        imap_host = "imap.example.org"
        username = "ann"

        [[accounts.aliases]]
        identity = "Ann Work <ann@work.org>"
        smtp_host = "smtp.work.org"
        smtp_port = 465
        smtp_username = "ann@work.org"
        "#,
    )
    .unwrap();
    let alias = &cfg.accounts[0].aliases[0];
    assert!(alias.has_own_smtp());
    assert_eq!(alias.smtp_host, "smtp.work.org");
    assert_eq!(alias.smtp_port, 465);
    assert_eq!(alias.smtp_username, "ann@work.org");
    assert!(
        alias.smtp_password.is_empty(),
        "passwords live in the keyring"
    );
}

#[test]
fn an_alias_server_saves_switch_round_trips() {
    let toml_in = r#"
        [[accounts]]
        name = "Ann"
        email = "ann@example.org"
        imap_host = "imap.example.org"
        username = "ann"

        [[accounts.aliases]]
        identity = "ann@work.org"
        smtp_host = "smtp.work.org"
        smtp_username = "ann"
        server_saves_sent = true

        [[accounts.aliases]]
        identity = "ann@home.org"
        smtp_host = "smtp.home.org"
        smtp_username = "ann"
        "#;
    let cfg: ConfigFile = toml::from_str(toml_in).unwrap();
    // A config from before #647 has no key: Hylki keeps filing the copy.
    assert!(cfg.accounts[0].aliases[0].server_saves_sent);
    assert!(!cfg.accounts[0].aliases[1].server_saves_sent);
    let out = toml::to_string_pretty(&cfg).unwrap();
    assert_eq!(out.matches("server_saves_sent").count(), 1, "{out}");
    let back: ConfigFile = toml::from_str(&out).unwrap();
    assert!(back.accounts[0].aliases[0].server_saves_sent);
}

#[test]
fn alias_smtp_password_never_reaches_disk() {
    let mut cfg: ConfigFile = toml::from_str(
        r#"
        [[accounts]]
        name = "Ann"
        email = "ann@example.org"
        imap_host = "imap.example.org"
        username = "ann"

        [[accounts.aliases]]
        identity = "ann@work.org"
        smtp_host = "smtp.work.org"
        smtp_username = "ann"
        "#,
    )
    .unwrap();
    cfg.accounts[0].aliases[0].smtp_password = "hunter2".into();
    let out = toml::to_string_pretty(&cfg).unwrap();
    assert!(
        !out.contains("hunter2"),
        "password serialized to disk: {out}"
    );
    // And the round trip keeps the alias's transport settings.
    let back: ConfigFile = toml::from_str(&out).unwrap();
    let alias = &back.accounts[0].aliases[0];
    assert_eq!(alias.smtp_host, "smtp.work.org");
    assert_eq!(
        alias.smtp_port, 587,
        "unwritten port falls back to the default"
    );
}

#[test]
fn preview_lines_default_to_one_and_stay_in_range() {
    // An older privacy.toml has no key at all.
    let p: PrivacyFile = toml::from_str("").unwrap();
    assert_eq!(p.preview_lines, 1);
    // Hand-edited nonsense must not make the list build rows of 40 lines, or
    // of none: the setting offers 1–3 and that is what it is worth honouring.
    // 0 is a real setting — previews off — but nothing above 3 is.
    for (written, expected) in [(0, 0), (1, 1), (3, 3), (99, 3)] {
        let p: PrivacyFile = toml::from_str(&format!("preview_lines = {written}")).unwrap();
        assert_eq!(p.preview_lines.min(3), expected, "for {written}");
    }
}

#[test]
fn notifications_default_on_when_absent() {
    // An older privacy.toml with no `notifications` key opts in by default.
    let p: PrivacyFile = toml::from_str("").unwrap();
    assert!(p.notifications);
}

#[test]
fn new_mail_sound_names_a_builtin_or_falls_back() {
    let resource = |sound: &str| match (super::NewMailSound {
        enabled: true,
        sound: sound.into(),
        when_focused: false,
    })
    .source()
    {
        Some(super::SoundSource::Resource(p)) => p,
        _ => panic!("a built-in plays from the bundle"),
    };
    assert_eq!(resource("hum"), "/co/hyprlab/Hylki/sounds/hum.ogg");
    assert_eq!(resource("bogus"), "/co/hyprlab/Hylki/sounds/click.ogg");
    // A sound.toml from before the in-front switch (#337) still reads.
    let saved: super::NewMailSound = toml::from_str("enabled = true\nsound = \"swing\"").unwrap();
    assert_eq!(
        saved,
        super::NewMailSound {
            enabled: true,
            sound: "swing".into(),
            when_focused: false
        }
    );
    let saved: super::NewMailSound =
        toml::from_str("enabled = true\nsound = \"swing\"\nwhen_focused = true").unwrap();
    assert!(saved.when_focused);
}

#[test]
fn notification_buttons_default_to_all_and_round_trip() {
    // An older privacy.toml with no key carries every button.
    let p: PrivacyFile = toml::from_str("").unwrap();
    assert_eq!(
        super::NotificationButtons::from_list(&p.notification_buttons),
        super::NotificationButtons::default()
    );
    // An empty list is no buttons at all, not the default.
    let p: PrivacyFile = toml::from_str("notification_buttons = []").unwrap();
    let none = super::NotificationButtons::NONE;
    assert_eq!(
        super::NotificationButtons::from_list(&p.notification_buttons),
        none
    );
    let p: PrivacyFile =
        toml::from_str(r#"notification_buttons = ["delete", "bogus", "mark_read"]"#).unwrap();
    let b = super::NotificationButtons::from_list(&p.notification_buttons);
    assert_eq!(
        b,
        super::NotificationButtons {
            mark_read: true,
            delete: true,
            ..none
        }
    );
    assert_eq!(
        b.to_list(),
        vec!["mark_read".to_string(), "delete".to_string()]
    );
}

#[test]
fn notification_buttons_stop_at_three() {
    // A hand-edited file naming more than three keeps the first three
    // in button order, whatever order the file lists them in.
    let p: PrivacyFile = toml::from_str(
        r#"notification_buttons = ["spam", "forward", "reply", "delete", "archive"]"#,
    )
    .unwrap();
    let b = super::NotificationButtons::from_list(&p.notification_buttons);
    assert_eq!(
        b,
        super::NotificationButtons {
            archive: true,
            delete: true,
            reply: true,
            ..super::NotificationButtons::NONE
        }
    );
    assert!(b.full());
    assert_eq!(b.count(), 3);
}

#[test]
fn notifications_can_be_disabled() {
    let p: PrivacyFile = toml::from_str("notifications = false").unwrap();
    assert!(!p.notifications);
}

#[test]
fn reading_pane_reads_the_old_switch() {
    use super::ReadingPane;
    #[derive(serde::Deserialize)]
    struct F {
        reading_pane: ReadingPane,
    }
    let read = |s: &str| toml::from_str::<F>(s).unwrap().reading_pane;
    assert_eq!(read("reading_pane = true"), ReadingPane::Right);
    assert_eq!(read("reading_pane = false"), ReadingPane::Off);
    assert_eq!(read("reading_pane = \"below\""), ReadingPane::Below);
    assert_eq!(read("reading_pane = \"sideways\""), ReadingPane::Right);
}

#[test]
fn thread_order_keeps_the_existing_default_and_survives_restart() {
    let old: PrivacyFile = toml::from_str("threading = true\n").unwrap();
    assert!(
        !old.thread_newest_first,
        "existing readers keep newest at bottom"
    );

    let mut saved = old;
    saved.thread_newest_first = true;
    let text = toml::to_string_pretty(&saved).unwrap();
    let reopened: PrivacyFile = toml::from_str(&text).unwrap();
    assert!(
        reopened.thread_newest_first,
        "newest at top survives restart"
    );
}

/// #574: a folder's name holds a tab, and its sort has to come back from
/// the file under the same name.
#[test]
fn a_view_keeps_its_sort_through_the_file() {
    let mut file = super::PrivacyFile::default();
    file.list_sorts.insert(
        "a@x\tInbox/Work".to_string(),
        super::ListSort {
            order: "unread".to_string(),
            reversed: true,
        },
    );
    let text = toml::to_string_pretty(&file).unwrap();
    let back: super::PrivacyFile = toml::from_str(&text).unwrap();
    assert_eq!(back.list_sorts, file.list_sorts);
    // A file from before the key reads as no folder having its own.
    let old: super::PrivacyFile = toml::from_str("list_sort = \"unread\"").unwrap();
    assert!(old.list_sorts.is_empty());
    assert_eq!(old.list_sort, "unread");
}

/// An exported log or settings bundle replaces whatever file the user picked,
/// and is left readable by its owner only, even where the file was not.
#[cfg(unix)]
#[test]
fn a_private_file_is_tightened_before_it_is_filled() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let dir = std::env::temp_dir().join(format!("hylki-private-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    super::private_dir(&dir.join("a/b")).unwrap();
    assert_eq!(mode(&dir.join("a/b")), 0o700);
    std::fs::set_permissions(dir.join("a"), std::fs::Permissions::from_mode(0o755)).unwrap();
    super::private_dir(&dir.join("a")).unwrap();
    assert_eq!(mode(&dir.join("a")), 0o700);

    let file = dir.join("hylki-log.txt");
    std::fs::write(&file, b"an older, longer log").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    super::write_private(&file, "log").unwrap();
    assert_eq!(mode(&file), 0o600);
    assert_eq!(std::fs::read(&file).unwrap(), b"log");
    super::write_private_bytes(&dir.join("new.bin"), b"\x00\x01").unwrap();
    assert_eq!(mode(&dir.join("new.bin")), 0o600);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A rewrite replaces the file instead of truncating it in place, so a crash
/// between the truncate and the write cannot leave an empty config behind.
#[cfg(unix)]
#[test]
fn a_private_rewrite_replaces_the_file() {
    use std::os::unix::fs::MetadataExt;
    let dir = std::env::temp_dir().join(format!("hylki-atomic-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    super::private_dir(&dir).unwrap();
    let file = dir.join("accounts.toml");
    std::fs::write(&file, b"old").unwrap();
    let before = std::fs::metadata(&file).unwrap().ino();
    super::write_private(&file, "new").unwrap();
    let after = std::fs::metadata(&file).unwrap().ino();
    assert_ne!(before, after, "the file was truncated in place");
    assert_eq!(std::fs::read(&file).unwrap(), b"new");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn accepted_keys_keep_the_address_with_the_fingerprint() {    let key = |addr: &str, fingerprint: &str| super::AcceptedKey {
        addr: addr.into(),
        fingerprint: fingerprint.into(),
    };
    let saved = toml::to_string_pretty(&super::remembered::AcceptedKeysFile {
        keys: vec![key("ada@example.org", "AAAA")],
    })
    .unwrap();
    let file: super::remembered::AcceptedKeysFile = toml::from_str(&saved).unwrap();
    assert!(file.keys.contains(&key("ada@example.org", "AAAA")));
    // Another key for the address is not the one accepted.
    assert!(!file.keys.contains(&key("ada@example.org", "BBBB")));
    assert!(!file.keys.contains(&key("eve@example.org", "AAAA")));
}

/// A settings file is replaced whole (#642): a failed write leaves the old
/// one as it was and no stray file beside it, and a file kept as a link
/// stays a link.
#[cfg(unix)]
#[test]
fn a_settings_file_is_replaced_whole() {
    let dir = std::env::temp_dir().join(format!("hylki-replace-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("state.toml");
    std::fs::write(&file, "old").unwrap();

    super::replace_file(&file, |tmp| std::fs::write(tmp, "new")).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");

    let failed = super::replace_file(&file, |tmp| {
        std::fs::write(tmp, "half")?;
        Err(std::io::Error::other("disk full"))
    });
    assert!(failed.is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

    let link = dir.join("window.toml");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    super::replace_file(&link, |tmp| std::fs::write(tmp, "through")).unwrap();
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "through");
    let _ = std::fs::remove_dir_all(&dir);
}

/// f099: one unreadable value used to reset every preference (the whole file
/// fell back to its defaults) and the next save wrote those over the file.
/// Now only the broken key gives way, and the file that did not read whole is
/// kept beside itself.
#[test]
fn one_unreadable_privacy_value_costs_only_that_key() {
    let dir = std::env::temp_dir().join(format!("hylki-privacy-bad-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("privacy.toml");
    let text = "auto_remote_content = true\npreview_lines = \"many\"\nreader_find_bottom = true\n";
    let file = super::privacy::read_privacy(&path, text);
    assert!(file.auto_remote_content, "a good key stays");
    assert!(file.reader_find_bottom, "a good key after it stays");
    assert_eq!(
        file.preview_lines,
        super::privacy::PrivacyFile::default().preview_lines,
        "only the broken key falls back"
    );
    let kept = std::fs::read_to_string(dir.join("privacy.toml.bad")).expect("kept copy");
    assert_eq!(kept, text, "the unreadable file is kept as written");

    // A file that is not TOML at all still reads as the defaults, and is kept.
    let file = super::privacy::read_privacy(&path, "this is not toml [[[");
    assert!(!file.auto_remote_content);
    assert_eq!(
        std::fs::read_to_string(dir.join("privacy.toml.bad")).unwrap(),
        "this is not toml [[["
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// #69: an account id is a version-4 UUID, a new one every time.
#[test]
fn account_ids_are_random_uuids() {
    let a = super::new_account_id().unwrap();
    let b = super::new_account_id().unwrap();
    assert_ne!(a, b);
    let parts: Vec<&str> = a.split('-').collect();
    assert_eq!(
        parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
        [8, 4, 4, 4, 12]
    );
    assert!(a.chars().all(|c| c == '-' || c.is_ascii_hexdigit()));
    assert!(parts[2].starts_with('4'));
    assert!(matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'));
}

fn two_accounts() -> Vec<super::AccountConfig> {
    let mut accounts = vec![super::blank_account(), super::blank_account()];
    accounts[0].email = "a@x".into();
    accounts[1].email = "b@x".into();
    accounts
}

/// #69: a config from before gets ids once; they are kept from then on, and
/// an id two accounts share (a config copied by hand) is made one of a kind.
#[test]
fn ids_are_given_once_and_kept() {
    let mut accounts = two_accounts();
    assert_eq!(super::ensure_ids(&mut accounts), [0, 1]);
    let first: Vec<String> = accounts.iter().map(|a| a.id.clone()).collect();
    assert!(first.iter().all(|id| !id.is_empty()));
    assert_ne!(first[0], first[1]);
    assert!(super::ensure_ids(&mut accounts).is_empty());
    assert_eq!(
        accounts.iter().map(|a| a.id.clone()).collect::<Vec<_>>(),
        first
    );
    accounts[1].id = accounts[0].id.clone();
    assert_eq!(super::ensure_ids(&mut accounts), [1]);
    assert_eq!(accounts[0].id, first[0]);
    assert_ne!(accounts[1].id, first[0]);
}

fn refused(_: &[super::AccountConfig]) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "read-only",
    ))
}

/// Review B3 on PR #53: ids that cannot be written are taken back, so the
/// session goes by address and nothing is tied to an id the next start
/// would not know; ids written are known as made at this start.
#[test]
fn ids_not_saved_are_taken_back() {
    let mut accounts = two_accounts();
    accounts[0].id = "kept".into();
    assert!(super::give_ids_and_write(&mut accounts, refused, true).is_err());
    assert_eq!(accounts[0].id, "kept");
    assert!(accounts[1].id.is_empty());

    let mut written = Vec::new();
    super::give_ids_and_write(
        &mut accounts,
        |c| {
            written = c.to_vec();
            Ok(())
        },
        true,
    )
    .unwrap();
    let given = accounts[1].id.clone();
    assert!(!given.is_empty());
    assert_eq!(written[1].id, given);
    assert!(super::id_given_at_start(&given));
    assert!(!super::id_given_at_start("kept"));
}

/// Review B3 on PR #53: at start a save after GNOME Online Accounts' changes
/// follows the one that gives the ids. With the config not writable, each
/// takes its ids back: none is ever left in the accounts the workers get.
#[test]
fn every_refused_save_takes_its_ids_back() {
    let mut accounts = two_accounts();
    for _ in 0..3 {
        assert!(super::give_ids_and_write(&mut accounts, refused, true).is_err());
        assert!(accounts.iter().all(|a| a.id.is_empty()));
    }
    // A save that changes nothing about the ids still writes, and keeps them.
    super::give_ids_and_write(&mut accounts, |_| Ok(()), true).unwrap();
    let ids: Vec<String> = accounts.iter().map(|a| a.id.clone()).collect();
    assert!(ids.iter().all(|id| !id.is_empty()));
    assert!(super::give_ids_and_write(&mut accounts, refused, true).is_err());
    assert_eq!(
        accounts.iter().map(|a| a.id.clone()).collect::<Vec<_>>(),
        ids
    );
}

/// Review B6 on PR #53: an account added in Settings or the welcome wizard
/// is a new one. Its id is not taken for one made at this start, even on a
/// run whose cache was never claimed (no account at its start), so it
/// never takes over a removed account's rows by address.
#[test]
fn an_account_added_later_is_not_made_at_start() {
    let mut accounts = two_accounts();
    super::give_ids_and_write(&mut accounts, |_| Ok(()), false).unwrap();
    assert!(accounts.iter().all(|a| !a.id.is_empty()));
    assert!(accounts.iter().all(|a| !super::id_given_at_start(&a.id)));
}

/// #69: the id is written to accounts.toml and read back; a file from
/// before, with none, reads with an empty one.
#[test]
fn the_account_id_round_trips() {
    let mut a = super::blank_account();
    a.email = "a@x".into();
    a.id = "1234".into();
    let text = toml::to_string(&ConfigFile { accounts: vec![a] }).unwrap();
    assert!(text.contains("id = \"1234\""));
    let back: ConfigFile = toml::from_str(&text).unwrap();
    assert_eq!(back.accounts[0].id, "1234");
    let old: ConfigFile =
        toml::from_str("[[accounts]]\nname = \"A\"\nemail = \"a@x\"\nimap_host = \"h\"\nusername = \"u\"\n")
            .unwrap();
    assert!(old.accounts[0].id.is_empty());
}

/// #69 (decision 1A): an address another account is on is refused, letter
/// case and spaces aside; the account being edited may keep its own.
#[test]
fn an_address_in_use_is_refused() {
    let mut accounts = vec![super::blank_account(), super::blank_account()];
    accounts[0].email = "Ann@x".into();
    accounts[1].email = "bob@x".into();
    assert!(super::address_taken(&accounts, " ann@X ", None));
    assert!(super::address_taken(&accounts, "ann@x", Some(1)));
    assert!(!super::address_taken(&accounts, "ann@x", Some(0)));
    assert!(!super::address_taken(&accounts, "cat@x", None));
    assert!(!super::address_taken(&accounts, "", None));
}

/// Code that reads one setting on every keystroke (the subject's spell
/// check, #58) used to read and parse privacy.toml whole each time. Now an
/// unchanged file is read once, and a save, an import or an edit made in
/// place is seen at the next read.
#[test]
fn privacy_is_read_again_only_after_the_file_changes() {
    use super::privacy::{privacy_snapshot_in, HeldSnapshot};
    let dir = std::env::temp_dir().join(format!("hylki-privacy-snap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("privacy.toml");
    let held = HeldSnapshot::default();

    // No file: the defaults, nothing kept.
    assert!(privacy_snapshot_in(&held, &path)
        .spellcheck_langs
        .is_empty());

    // Written the way the app saves: renamed over the old file.
    let mut file = super::privacy::PrivacyFile::default();
    file.spellcheck_langs = "de_DE".into();
    let toml = toml::to_string_pretty(&file).unwrap();
    super::replace_file(&path, |tmp| super::write_private(tmp, &toml)).unwrap();
    let first = privacy_snapshot_in(&held, &path);
    assert_eq!(first.spellcheck_langs, "de_DE");
    for _ in 0..5 {
        let again = privacy_snapshot_in(&held, &path);
        assert!(
            std::sync::Arc::ptr_eq(&first, &again),
            "an unchanged file is not parsed again"
        );
    }

    file.spellcheck_langs = "fr_FR".into();
    let toml = toml::to_string_pretty(&file).unwrap();
    super::replace_file(&path, |tmp| super::write_private(tmp, &toml)).unwrap();
    assert_eq!(privacy_snapshot_in(&held, &path).spellcheck_langs, "fr_FR");

    // Edited in place by hand, the size changing.
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("\"fr_FR\"", "\"fr_FR,en_US\"")).unwrap();
    assert_eq!(
        privacy_snapshot_in(&held, &path).spellcheck_langs,
        "fr_FR,en_US"
    );

    // Removed: back to the defaults.
    std::fs::remove_file(&path).unwrap();
    assert!(privacy_snapshot_in(&held, &path)
        .spellcheck_langs
        .is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
