//! Chrome's profiles, so an account's links can open in that account's own profile.
//!
//! Read from Chrome's `Local State` (the Flatpak's, then a native install's): each profile's
//! directory, its name and the address it is signed in as. The sandbox reads the home folder
//! read-only, so this needs no extra permission. A link is then handed to the host as
//! `x-chrome-account:?profile=<dir>&url=<link>`, which the host's `chrome-account-open` handler
//! (mtharpe/chrome-profile-router) opens in Chrome with that profile.
//!
//! That handler is an optional extra (docs/CHROME-PROFILES.md). Without one registered for
//! `x-scheme-handler/x-chrome-account`, nothing is routed: the "Open links in" choice is hidden
//! and every link opens in the default browser, whatever an account has saved.

/// One Chrome profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChromeProfile {
    /// Its directory under Chrome's config, e.g. "Default" or "Profile 2".
    pub(crate) dir: String,
    /// The name it shows in Chrome, e.g. "Work".
    pub(crate) name: String,
    /// The address it is signed in as; empty when signed out.
    pub(crate) email: String,
}

impl ChromeProfile {
    /// How the profile is listed in an account's settings.
    pub(crate) fn label(&self) -> String {
        match (self.name.is_empty(), self.email.is_empty()) {
            (false, false) => format!("Chrome: {} ({})", self.name, self.email),
            (false, true) => format!("Chrome: {}", self.name),
            _ => format!("Chrome: {}", self.dir),
        }
    }
}

fn local_state_paths() -> Vec<std::path::PathBuf> {
    let home = gtk::glib::home_dir();
    vec![
        home.join(".var/app/com.google.Chrome/config/google-chrome/Local State"),
        home.join(".config/google-chrome/Local State"),
    ]
}

/// The profiles in Chrome's `Local State` text, sorted by name.
pub(crate) fn parse(local_state: &str) -> Vec<ChromeProfile> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(local_state) else {
        return Vec::new();
    };
    let Some(cache) = value
        .get("profile")
        .and_then(|p| p.get("info_cache"))
        .and_then(|c| c.as_object())
    else {
        return Vec::new();
    };
    let text = |v: &serde_json::Value, key: &str| {
        v.get(key)
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let mut out: Vec<ChromeProfile> = cache
        .iter()
        .map(|(dir, info)| ChromeProfile {
            dir: dir.clone(),
            name: text(info, "name"),
            email: text(info, "user_name").to_lowercase(),
        })
        .collect();
    out.sort_by_key(|p| p.name.to_lowercase());
    out
}

/// The installed Chrome's profiles; empty without Chrome.
pub(crate) fn list() -> Vec<ChromeProfile> {
    local_state_paths()
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
        .map(|s| parse(&s))
        .unwrap_or_default()
}

/// `AccountConfig::chrome_profile` for "the default browser, not Chrome's profiles".
pub(crate) const DEFAULT_BROWSER: &str = "default";

/// Keep a saved directory selectable even if Chrome's state is temporarily unreadable.
pub(crate) fn choices(mut profiles: Vec<ChromeProfile>, saved: &str) -> Vec<ChromeProfile> {
    if !saved.is_empty() && saved != DEFAULT_BROWSER && !profiles.iter().any(|p| p.dir == saved) {
        profiles.push(ChromeProfile {
            dir: saved.to_string(),
            name: crate::i18n::i18n_f("{profile} (unavailable)", &[("profile", saved)]),
            email: String::new(),
        });
    }
    profiles
}

/// The link to hand the desktop so `url` opens in the Chrome profile signed in as `email`.
pub(crate) fn routed_uri_for_account(email: &str, url: &str) -> String {
    format!(
        "x-chrome-account:?account={}&url={}",
        crate::encoding::percent::encode(&email.trim().to_lowercase()),
        crate::encoding::percent::encode(url)
    )
}

/// The link to hand the desktop so `url` opens in Chrome profile `dir`.
pub(crate) fn routed_uri(dir: &str, url: &str) -> String {
    format!(
        "x-chrome-account:?profile={}&url={}",
        crate::encoding::percent::encode(dir),
        crate::encoding::percent::encode(url)
    )
}

/// The URI scheme the optional `chrome-account-open` handler registers for.
pub(crate) const SCHEME: &str = "x-chrome-account";

/// The MIME type a desktop registers that scheme's handler under.
const SCHEME_MIME: &str = "x-scheme-handler/x-chrome-account";

/// What one `mimeapps.list` says about [`SCHEME`]'s handlers: the desktop file ids it names
/// under `[Default Applications]` or `[Added Associations]`, and those it lists under
/// `[Removed Associations]`.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct MimeappsEntries {
    pub(crate) named: Vec<String>,
    pub(crate) removed: Vec<String>,
}

/// Read [`MimeappsEntries`] from a `mimeapps.list`'s text.
pub(crate) fn mimeapps_entries(text: &str) -> MimeappsEntries {
    #[derive(Clone, Copy)]
    enum Section {
        Named,
        Removed,
        Other,
    }
    let mut out = MimeappsEntries::default();
    let mut section = Section::Other;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            section = match line {
                "[Default Applications]" | "[Added Associations]" => Section::Named,
                "[Removed Associations]" => Section::Removed,
                _ => Section::Other,
            };
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != SCHEME_MIME {
            continue;
        }
        let ids = value
            .split(';')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        match section {
            Section::Named => out.named.extend(ids),
            Section::Removed => out.removed.extend(ids),
            Section::Other => {}
        }
    }
    out
}

/// Whether a `.desktop` entry declares that it handles [`SCHEME`] links.
pub(crate) fn desktop_entry_handles(text: &str) -> bool {
    let mut in_entry = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if in_entry {
            if let Some(types) = line.strip_prefix("MimeType=") {
                return types.split(';').any(|t| t.trim() == SCHEME_MIME);
            }
        }
    }
    false
}

/// The `mimeapps.list` files of the host user, most important first.
fn host_mimeapps_lists(home: &std::path::Path) -> Vec<std::path::PathBuf> {
    let config = home.join(".config");
    let mut lists = Vec::new();
    if let Ok(desktops) = std::env::var("XDG_CURRENT_DESKTOP") {
        for d in desktops.split(':').filter(|d| !d.is_empty()) {
            lists.push(config.join(format!("{}-mimeapps.list", d.to_lowercase())));
        }
    }
    lists.push(config.join("mimeapps.list"));
    lists.push(host_applications(home).join("mimeapps.list"));
    lists
}

fn host_applications(home: &std::path::Path) -> std::path::PathBuf {
    home.join(".local/share/applications")
}

/// The host's own registrations, read from its home folder: inside the Flatpak the sandbox's
/// GIO only sees the runtime's applications, never the host's handler. A handler counts only
/// if its `.desktop` file is installed in `~/.local/share/applications` (an uninstalled
/// router leaves its `gio mime` entry behind) and no `[Removed Associations]` drops it.
/// Handlers installed system-wide are not visible from the sandbox; missing one only means
/// links open in the default browser.
fn host_handler_registered(home: &std::path::Path) -> bool {
    let read = |p: &std::path::Path| std::fs::read_to_string(p).unwrap_or_default();
    let apps = host_applications(home);
    let mut named = Vec::new();
    let mut removed = Vec::new();
    for list in host_mimeapps_lists(home) {
        let entries = mimeapps_entries(&read(&list));
        named.extend(entries.named);
        removed.extend(entries.removed);
    }
    let usable = |id: &str| {
        !removed.iter().any(|r| r == id)
            && !id.contains('/')
            && desktop_entry_handles(&read(&apps.join(id)))
    };
    if named.iter().any(|id| usable(id)) {
        return true;
    }
    // A handler that only declares the scheme in its MimeType, with no mimeapps entry.
    std::fs::read_dir(&apps)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|id| id.ends_with(".desktop"))
        .any(|id| usable(&id))
}

/// What the host registration check depends on: the modification times of the
/// `mimeapps.list` files and of the applications folder (which changes when a `.desktop` file
/// is added or removed). The same key means the same answer.
fn host_registration_key(home: &std::path::Path) -> Vec<Option<std::time::SystemTime>> {
    let mtime = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut key: Vec<_> = host_mimeapps_lists(home).iter().map(|p| mtime(p)).collect();
    key.push(mtime(&host_applications(home)));
    key
}

/// [`host_handler_registered`], reused while [`host_registration_key`] is unchanged, so a link
/// click does not rescan the applications folder on the UI thread.
fn host_handler_registered_cached(home: &std::path::Path) -> bool {
    type Cached = Option<(std::path::PathBuf, Vec<Option<std::time::SystemTime>>, bool)>;
    static CACHE: std::sync::Mutex<Cached> = std::sync::Mutex::new(None);
    let key = host_registration_key(home);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((h, k, answer)) = cache.as_ref() {
        if h == home && *k == key {
            return *answer;
        }
    }
    let answer = host_handler_registered(home);
    *cache = Some((home.to_path_buf(), key, answer));
    answer
}

/// Whether something on this desktop opens `x-chrome-account:` links. Checked each time it
/// matters, so installing or removing the handler takes effect without a restart.
pub(crate) fn handler_registered() -> bool {
    if crate::desktop::platform::is_flatpak() {
        crate::desktop::platform::home().is_some_and(|h| host_handler_registered_cached(&h))
    } else {
        gtk::gio::AppInfo::default_for_uri_scheme(SCHEME).is_some()
    }
}

/// The routed link for `url`, a web link from an account whose "Open links in" is
/// `chrome_profile` and address is `email`; `None` opens `url` in the default browser.
/// Without the handler, nothing is routed: a saved profile cannot be honoured there.
pub(crate) fn route(chrome_profile: &str, email: &str, url: &str, handler: bool) -> Option<String> {
    if !handler || chrome_profile == DEFAULT_BROWSER {
        return None;
    }
    if !chrome_profile.is_empty() {
        return Some(routed_uri(chrome_profile, url));
    }
    let email = email.trim();
    (!email.is_empty()).then(|| routed_uri_for_account(email, url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_handler_routes_nothing() {
        let url = "https://a.example/";
        assert_eq!(route("", "me@example.com", url, false), None);
        assert_eq!(route("Profile 2", "me@example.com", url, false), None);
        assert_eq!(route(DEFAULT_BROWSER, "me@example.com", url, false), None);
    }

    #[test]
    fn with_the_handler_routing_is_unchanged() {
        let url = "https://a.example/";
        assert_eq!(
            route("", " Me@Example.com ", url, true).as_deref(),
            Some("x-chrome-account:?account=me%40example.com&url=https%3A%2F%2Fa.example%2F")
        );
        assert_eq!(
            route("Profile 2", "me@example.com", url, true),
            Some(routed_uri("Profile 2", url))
        );
        assert_eq!(route(DEFAULT_BROWSER, "me@example.com", url, true), None);
        assert_eq!(route("", "  ", url, true), None);
    }

    #[test]
    fn reads_the_handler_from_mimeapps() {
        let set = "[Default Applications]\nx-scheme-handler/x-chrome-account=chrome-account-open.desktop\n";
        assert_eq!(mimeapps_entries(set).named, ["chrome-account-open.desktop"]);
        let added =
            "[Added Associations]\nx-scheme-handler/x-chrome-account=a.desktop;b.desktop;\n";
        assert_eq!(mimeapps_entries(added).named, ["a.desktop", "b.desktop"]);
        let removed =
            "[Removed Associations]\nx-scheme-handler/x-chrome-account=chrome-account-open.desktop\n";
        let entries = mimeapps_entries(removed);
        assert!(entries.named.is_empty());
        assert_eq!(entries.removed, ["chrome-account-open.desktop"]);
        let empty = "[Default Applications]\nx-scheme-handler/x-chrome-account=\n";
        assert_eq!(mimeapps_entries(empty), MimeappsEntries::default());
        let other = "[Default Applications]\nx-scheme-handler/https=firefox.desktop\n";
        assert_eq!(mimeapps_entries(other), MimeappsEntries::default());
        assert_eq!(mimeapps_entries(""), MimeappsEntries::default());
    }

    #[test]
    fn reads_the_handler_from_a_desktop_entry() {
        let entry = "[Desktop Entry]\nType=Application\nExec=chrome-account-open %u\n\
                     MimeType=x-scheme-handler/x-chrome-account;\n";
        assert!(desktop_entry_handles(entry));
        let browser = "[Desktop Entry]\nMimeType=x-scheme-handler/http;x-scheme-handler/https;\n";
        assert!(!desktop_entry_handles(browser));
        let action = "[Desktop Entry]\nType=Application\n\
                      [Desktop Action x]\nMimeType=x-scheme-handler/x-chrome-account;\n";
        assert!(!desktop_entry_handles(action));
    }

    const HANDLER_ENTRY: &str = "[Desktop Entry]\nMimeType=x-scheme-handler/x-chrome-account;\n";
    const DEFAULT_LIST: &str =
        "[Default Applications]\nx-scheme-handler/x-chrome-account=chrome-account-open.desktop\n";

    fn home() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(host_applications(dir.path())).unwrap();
        std::fs::create_dir_all(dir.path().join(".config")).unwrap();
        dir
    }

    #[test]
    fn finds_an_installed_host_handler() {
        let dir = home();
        let home = dir.path();
        let apps = host_applications(home);
        assert!(!host_handler_registered(home));

        std::fs::write(apps.join("chrome-account-open.desktop"), HANDLER_ENTRY).unwrap();
        assert!(
            host_handler_registered(home),
            "declared by its MimeType alone"
        );

        std::fs::write(home.join(".config/mimeapps.list"), DEFAULT_LIST).unwrap();
        assert!(
            host_handler_registered(home),
            "named as the default and installed"
        );
    }

    #[test]
    fn a_stale_mimeapps_entry_without_its_desktop_file_is_no_handler() {
        let dir = home();
        let home = dir.path();
        // What uninstalling the router leaves: the `gio mime` default, no .desktop file.
        std::fs::write(home.join(".config/mimeapps.list"), DEFAULT_LIST).unwrap();
        assert!(!host_handler_registered(home));
        // A file of that name that does not handle the scheme does not count either.
        std::fs::write(
            host_applications(home).join("chrome-account-open.desktop"),
            "[Desktop Entry]\nMimeType=x-scheme-handler/https;\n",
        )
        .unwrap();
        assert!(!host_handler_registered(home));
    }

    #[test]
    fn a_removed_association_is_no_handler() {
        let dir = home();
        let home = dir.path();
        std::fs::write(
            host_applications(home).join("chrome-account-open.desktop"),
            HANDLER_ENTRY,
        )
        .unwrap();
        std::fs::write(
            home.join(".config/mimeapps.list"),
            "[Removed Associations]\nx-scheme-handler/x-chrome-account=chrome-account-open.desktop\n",
        )
        .unwrap();
        assert!(!host_handler_registered(home));
    }

    #[test]
    fn the_cached_answer_follows_installs_and_removals() {
        let dir = home();
        let home = dir.path();
        let apps = host_applications(home);
        assert!(!host_handler_registered_cached(home));
        assert!(!host_handler_registered_cached(home));

        let key = host_registration_key(home);
        std::fs::write(apps.join("chrome-account-open.desktop"), HANDLER_ENTRY).unwrap();
        // Coarse filesystem clocks can leave the folder's mtime unchanged within a tick.
        if host_registration_key(home) != key {
            assert!(host_handler_registered_cached(home));
            let key = host_registration_key(home);
            std::fs::remove_file(apps.join("chrome-account-open.desktop")).unwrap();
            if host_registration_key(home) != key {
                assert!(!host_handler_registered_cached(home));
            }
        }
    }

    #[test]
    fn reads_profiles_and_their_addresses() {
        let state = r#"{"profile":{"info_cache":{
            "Profile 2":{"name":"Work","user_name":"Me@Work.example"},
            "Default":{"name":"Personal","user_name":"me@example.com"},
            "Profile 3":{"name":"Guest"}}}}"#;
        let p = parse(state);
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].name, "Guest");
        assert_eq!(p[1].dir, "Default");
        assert_eq!(p[2].email, "me@work.example");
        assert_eq!(p[2].label(), "Chrome: Work (me@work.example)");
        assert!(parse("not json").is_empty());
    }

    #[test]
    fn routes_through_the_handler() {
        assert_eq!(
            routed_uri("Profile 2", "https://a.example/?x=1&y=2"),
            "x-chrome-account:?profile=Profile%202&url=https%3A%2F%2Fa.example%2F%3Fx%3D1%26y%3D2"
        );
    }

    #[test]
    fn an_unavailable_saved_profile_remains_a_choice() {
        let profiles = choices(Vec::new(), "Profile 7");
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].dir, "Profile 7");
        assert!(profiles[0].label().contains("unavailable"));
    }

    #[test]
    fn a_missing_profile_is_kept_alongside_discovered_profiles() {
        let profiles = choices(
            parse(r#"{"profile":{"info_cache":{"Default":{"name":"Personal"}}}}"#),
            "Profile 7",
        );
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0].name, "Personal");
        assert_eq!(profiles[1].dir, "Profile 7");
    }

    #[test]
    fn an_available_saved_profile_is_not_duplicated() {
        let profiles = choices(
            parse(r#"{"profile":{"info_cache":{"Profile 2":{"name":"Work"}}}}"#),
            "Profile 2",
        );
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].label(), "Chrome: Work");
    }

    #[test]
    fn automatic_and_default_browser_do_not_create_profile_directories() {
        assert!(choices(Vec::new(), "").is_empty());
        assert!(choices(Vec::new(), DEFAULT_BROWSER).is_empty());
    }
}
