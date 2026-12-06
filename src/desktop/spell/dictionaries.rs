//! Which hunspell dictionaries are installed, and which ones checking runs
//! with: the configured languages, else the session locale's.

/// The dictionaries checking actually runs with: the configured languages,
/// else the session locale, mapped onto the installed dictionaries.
pub(crate) fn resolved_spell_languages() -> Vec<String> {
    let prefs = crate::config::privacy_snapshot();
    resolved_spell_languages_for(&prefs.spellcheck_langs)
}

/// [`resolved_spell_languages`] under the language setting `configured`,
/// for a caller already holding the preferences.
pub(crate) fn resolved_spell_languages_for(configured: &str) -> Vec<String> {
    super::resolve_languages(configured, locale_language(), &installed_dictionaries())
}

/// The dictionaries "System language" stands for: the session locale's.
pub(crate) fn system_spell_languages() -> Vec<String> {
    super::resolve_languages("", locale_language(), &installed_dictionaries())
}

/// The session locale as a dictionary-style code ("en_US.UTF-8" → "en_US").
fn locale_language() -> Option<String> {
    crate::i18n::locale_env(false)
        .map(|l| l.split('.').next().unwrap_or_default().to_string())
        .find(|l| !l.is_empty() && l != "C" && l != "POSIX")
}

/// The hunspell dictionaries that resolve to real files. Inside the Flatpak
/// most of `/usr/share/hunspell` is dangling symlinks until the locale
/// extension carries the language; `metadata()` follows symlinks, so a
/// dangling one errs out and is rightly skipped.
pub(crate) fn installed_dictionaries() -> Vec<String> {
    INSTALLED.with(|held| {
        cached_scan(
            held,
            &dictionary_dirs(),
            std::time::Instant::now(),
            scan_dictionaries,
        )
    })
}

/// The longest a scan is trusted with no directory having changed. A
/// `.dic` link into another directory (the Flatpak's locale extension)
/// starts or stops resolving without its own directory changing, so the
/// directory times alone would never see it; a fresh scan this often
/// does, at a cost no keystroke notices.
const SCAN_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(5);

/// A scan as kept: the directories' times then, when it ran, what it found.
type HeldScan = std::cell::RefCell<
    Option<(
        Vec<Option<std::time::SystemTime>>,
        std::time::Instant,
        Vec<String>,
    )>,
>;

/// `scan` of `dirs`, run again only once one of them changed since the
/// scan `held` keeps, or once that scan is [`SCAN_MAX_AGE`] old at `now`.
fn cached_scan(
    held: &HeldScan,
    dirs: &[std::path::PathBuf],
    now: std::time::Instant,
    scan: impl FnOnce(&[std::path::PathBuf]) -> Vec<String>,
) -> Vec<String> {
    let stamps = dir_stamps(dirs);
    let mut held = held.borrow_mut();
    if let Some((seen, at, codes)) = held.as_ref() {
        if *seen == stamps && now.saturating_duration_since(*at) < SCAN_MAX_AGE {
            return codes.clone();
        }
    }
    let codes = scan(dirs);
    *held = Some((stamps, now, codes.clone()));
    codes
}

thread_local! {
    /// The installed dictionaries as last scanned (#58). Each spell check
    /// of the subject, every keystroke, used to list every hunspell
    /// directory and `stat` each file in it. Now that happens again only
    /// when a directory changed (a dictionary added or removed) or the
    /// scan is [`SCAN_MAX_AGE`] old (a linked dictionary's target came or
    /// went). This list decides which languages are checked; the checker
    /// built for a language stays in `CHECKERS` for the session, dropped
    /// only when the personal word lists change.
    static INSTALLED: HeldScan = const { std::cell::RefCell::new(None) };
}

/// Each directory's modification time, `None` where it does not exist.
fn dir_stamps(dirs: &[std::path::PathBuf]) -> Vec<Option<std::time::SystemTime>> {
    dirs.iter()
        .map(|d| std::fs::metadata(d).and_then(|m| m.modified()).ok())
        .collect()
}

/// Exactly the places enchant's hunspell provider reads (verified
/// empirically — a listed dictionary the checker can't use is the silent
/// failure this feature avoids): the classic locations, every SYSTEM XDG
/// data dir (which is how the Flatpak's bundled /app/share/hunspell set
/// is found), and enchant's per-user drop-in under the config dir. The
/// user DATA dir is deliberately absent: enchant does not search it.
fn dictionary_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = vec![
        std::path::PathBuf::from("/usr/share/hunspell"),
        std::path::PathBuf::from("/usr/share/myspell"),
    ];
    for d in gtk::glib::system_data_dirs() {
        dirs.push(d.join("hunspell"));
    }
    dirs.push(
        gtk::glib::user_config_dir()
            .join("enchant")
            .join("hunspell"),
    );
    dirs
}

/// The dictionary codes the `.dic` files in `dirs` stand for.
fn scan_dictionaries(dirs: &[std::path::PathBuf]) -> Vec<String> {
    let mut codes: std::collections::BTreeSet<String> = Default::default();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            let is_dic = p.extension().is_some_and(|x| x == "dic");
            if is_dic && p.metadata().map(|m| m.is_file()).unwrap_or(false) {
                if let Some(s) = p.file_stem().and_then(|s| s.to_str()) {
                    codes.insert(s.to_string());
                }
            }
        }
    }
    // The runtime ships English many times over (eighteen region variants,
    // all hardlinks to the same data); the list keeps the five anyone looks
    // for. Other languages are shown as installed.
    const KEPT_ENGLISH: &[&str] = &["en_US", "en_GB", "en_CA", "en_AU", "en_NZ"];
    codes
        .into_iter()
        .filter(|c| c.split('_').next() != Some("en") || KEPT_ENGLISH.contains(&c.as_str()))
        .collect()
}

/// Dictionary codes as the names people read, joined: "Deutsch
/// (Deutschland), Français (France)".
pub(crate) fn spell_language_names(codes: &[String]) -> String {
    codes
        .iter()
        .map(|c| super::language_display_name(c))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::{cached_scan, scan_dictionaries, HeldScan, SCAN_MAX_AGE};
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hylki-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Typing in the subject checks each keystroke (#58): the hunspell
    /// directories are listed once, and again only once one of them
    /// changed, a dictionary added or removed.
    #[test]
    fn dictionaries_are_listed_again_only_after_a_directory_changes() {
        let dir = temp_dir("dicts-58");
        std::fs::write(dir.join("de_DE.dic"), "").unwrap();
        let dirs = vec![dir.clone(), dir.join("missing")];
        let held = HeldScan::default();
        let scans = Cell::new(0);
        let scan = |d: &[PathBuf]| {
            scans.set(scans.get() + 1);
            scan_dictionaries(d)
        };
        let now = Instant::now();
        assert_eq!(cached_scan(&held, &dirs, now, scan), vec!["de_DE"]);
        for _ in 0..5 {
            assert_eq!(cached_scan(&held, &dirs, now, scan), vec!["de_DE"]);
        }
        assert_eq!(scans.get(), 1, "an unchanged directory is not listed again");

        // Directory times can be coarse: rewrite until a change shows.
        let before = std::fs::metadata(&dir).unwrap().modified().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let _ = std::fs::remove_file(dir.join("fr_FR.dic"));
            std::fs::write(dir.join("fr_FR.dic"), "").unwrap();
            if std::fs::metadata(&dir).unwrap().modified().unwrap() != before {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the directory time never changed"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(cached_scan(&held, &dirs, now, scan), vec!["de_DE", "fr_FR"]);
        assert_eq!(scans.get(), 2, "a new dictionary is found");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `.dic` that links into another directory (the Flatpak's locale
    /// extension) starts or stops resolving while its own directory stays
    /// the same: the next scan past the maximum age sees it, either way.
    #[test]
    fn a_linked_dictionary_coming_or_going_is_seen_within_the_maximum_age() {
        let dir = temp_dir("dicts-link-58");
        let listed = dir.join("listed");
        let target = dir.join("extension");
        std::fs::create_dir_all(&listed).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(target.join("nl_NL.dic"), listed.join("nl_NL.dic")).unwrap();
        let dirs = vec![listed.clone()];
        let held = HeldScan::default();
        let start = Instant::now();
        let empty: Vec<String> = Vec::new();

        // Dangling: not installed.
        assert_eq!(cached_scan(&held, &dirs, start, scan_dictionaries), empty);

        // The target appears; `listed` itself is untouched.
        std::fs::write(target.join("nl_NL.dic"), "").unwrap();
        let soon = start + SCAN_MAX_AGE / 2;
        assert_eq!(
            cached_scan(&held, &dirs, soon, scan_dictionaries),
            empty,
            "within the maximum age the kept scan stands"
        );
        let later = start + SCAN_MAX_AGE;
        assert_eq!(
            cached_scan(&held, &dirs, later, scan_dictionaries),
            vec!["nl_NL"],
            "a target that appeared is found"
        );

        // The target goes away again.
        std::fs::remove_file(target.join("nl_NL.dic")).unwrap();
        let after = later + SCAN_MAX_AGE;
        assert_eq!(
            cached_scan(&held, &dirs, after, scan_dictionaries),
            empty,
            "a target that went away is dropped"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
