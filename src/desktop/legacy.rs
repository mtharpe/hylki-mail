//! Carrying an earlier install across.
//!
//! The app was Veem through 1.5.1 and Vireo through 1.34.0, and this fork
//! ran as `co.hyprlab.Hylki` through 1.50.x before taking an app ID of its
//! own (#111). An install finds whatever those left behind and brings it
//! over on its first start — accounts, settings, the mail cache,
//! credentials, the GNOME Files extension — without changing or removing
//! anything of theirs, so the old app keeps working until the user removes
//! it.
//!
//! Three shapes of predecessor data:
//!
//! * **Under the same base** (`~/.config/vireo` beside `~/.config/hylki`):
//!   a native install, or a Flatpak that `flatpak update` rebased from the
//!   old ID (Flatpak renames `~/.var/app/co.hyprlab.Vireo` to the new ID
//!   and leaves the inner `config/vireo` as it was). Renamed in place.
//! * **In the old app's own sandbox** (`~/.var/app/co.hyprlab.Vireo`),
//!   which the manifest mounts read-only: copied.
//! * **Keyring entries** under the old service name: copied lazily as each
//!   is first needed (`config::load_key`).

use std::path::{Path, PathBuf};

/// A name this app went by.
#[derive(Debug)]
pub(crate) struct Predecessor {
    /// Its Flatpak / desktop ID.
    pub(crate) app_id: &'static str,
    /// The subdirectory it used under the XDG bases.
    dir: &'static str,
    /// Its Secret Service service name.
    pub(crate) keyring_service: &'static str,
    /// Its GNOME Files extension file, installed on the host.
    nautilus_file: &'static str,
    /// The marker key in a launcher copy it wrote (see `app_icon`).
    launcher_mark: &'static str,
    /// What to call it.
    pub(crate) name: &'static str,
}

/// Newest first, so the most recent data wins when more than one is found.
pub(crate) const PREDECESSORS: &[Predecessor] = &[
    // This app under its old ID. It kept its data under the same `hylki`
    // directory and its GNOME Files extension and launcher mark under the
    // same names as today's, so only its sandbox, keyring service and
    // app-ID-named files tell it apart: see `shares_our_files`.
    Predecessor {
        app_id: "co.hyprlab.Hylki",
        dir: "hylki",
        keyring_service: "co.hyprlab.Hylki",
        nautilus_file: "hylki-nautilus.py",
        launcher_mark: "X-Hylki-Icon-Launcher",
        name: "Hylki",
    },
    Predecessor {
        app_id: "co.hyprlab.Vireo",
        dir: "vireo",
        keyring_service: "co.hyprlab.Vireo",
        nautilus_file: "vireo-nautilus.py",
        launcher_mark: "X-Vireo-Icon-Launcher",
        name: "Vireo",
    },
    Predecessor {
        app_id: "com.getveem.Veem",
        dir: "veem",
        keyring_service: "com.getveem.Veem",
        nautilus_file: "veem-nautilus.py",
        launcher_mark: "X-Veem-Icon-Launcher",
        name: "Veem",
    },
];

/// Which predecessor this start brought data across from, if any — set
/// once by [`migrate_dirs`], read by the first-run notice.
static MIGRATED_FROM: std::sync::OnceLock<Option<&'static Predecessor>> =
    std::sync::OnceLock::new();

pub(crate) fn migrated_from() -> Option<&'static Predecessor> {
    MIGRATED_FROM.get().copied().flatten()
}

/// Whether a predecessor kept files under the very names this app uses
/// (this app under its old ID: the same data directory, Files extension
/// and launcher mark). Those are this app's own now, so the tidying that
/// removes a predecessor's files must leave them alone.
pub(crate) fn shares_our_files(pred: &Predecessor) -> bool {
    pred.nautilus_file == crate::desktop::nautilus_ext::FILE_NAME || pred.dir == "hylki"
}

/// Whether a predecessor is this same app under its old ID, rather than
/// one of its earlier names: the carry-over notice words it differently.
pub(crate) fn same_name(pred: &Predecessor) -> bool {
    pred.name == "Hylki"
}

/// The XDG bases the app keeps state under, with the subdirectory of the
/// old app's sandbox each corresponds to.
fn bases() -> Vec<(&'static str, PathBuf)> {
    [
        ("config", crate::config::config_base()),
        ("cache", crate::config::cache_base()),
        ("data", crate::config::data_base()),
    ]
    .into_iter()
    .filter_map(|(sub, base)| base.map(|b| (sub, b)))
    .collect()
}

/// What [`migrate_dirs`] did.
#[derive(Clone, Copy)]
pub(crate) enum Migration {
    /// Carried over what there was, or found nothing to carry.
    Done,
    /// An earlier app still has its mail cache open: nothing was copied,
    /// and nothing of this app's own was made. The app shows a notice and
    /// quits rather than start empty, which would block the next try.
    OldAppRunning(&'static Predecessor),
}

/// Bring an earlier install's directories across, once: for each base, the
/// first predecessor with data there fills in `<base>/hylki` when it does
/// not exist yet. Runs before anything reads its settings.
pub(crate) fn migrate_dirs() -> Migration {
    let mut from: Option<&'static Predecessor> = None;
    let in_flatpak = crate::desktop::platform::is_flatpak();
    let home = dirs::home_dir();
    if in_flatpak {
        if let Some(pred) = home
            .as_deref()
            .and_then(|home| running_predecessor(home, &bases(), PREDECESSORS))
        {
            return Migration::OldAppRunning(pred);
        }
    }
    for (sub, base) in bases() {
        if let Some(pred) = migrate_base(sub, &base, home.as_deref(), in_flatpak, PREDECESSORS) {
            from.get_or_insert(pred);
        }
    }
    let _ = MIGRATED_FROM.set(from);
    Migration::Done
}

/// The predecessor a copy would come from that still has its mail cache
/// open, if any: copying a live SQLite cache (its database, write-ahead log
/// and index) can tear it. Only asked while the data base, where the cache
/// lives, has nothing of this app's own: once it has carried over, an old
/// app running beside this one (upstream's, which keeps the old ID) must
/// never stop a start. The other bases do not count: the cache base, for
/// one, is made only when first needed, and may stay empty for good.
///
/// Limitation: an old app that runs with its cache closed is not seen. It
/// then writes nothing to the cache, so there is nothing to tear.
fn running_predecessor(
    home: &Path,
    bases: &[(&'static str, PathBuf)],
    preds: &'static [Predecessor],
) -> Option<&'static Predecessor> {
    let data_pending = bases.iter().any(|(sub, base)| {
        let new = base.join("hylki");
        *sub == "data" && (!new.exists() || is_empty_dir(&new))
    });
    if !data_pending {
        return None;
    }
    preds.iter().find(|pred| {
        let data = home
            .join(".var/app")
            .join(pred.app_id)
            .join("data")
            .join(pred.dir);
        match cache_in_use(&data.join("cache.db")) {
            CacheUse::Free => false,
            CacheUse::Locked => {
                tracing::warn!(
                    "{}'s mail cache is open: not carrying it over yet",
                    pred.app_id
                );
                true
            }
            CacheUse::Unknown(why) => {
                tracing::warn!(
                    "{}'s mail cache may be open ({why}): not carrying it over yet",
                    pred.app_id
                );
                true
            }
        }
    })
}

/// Whether something has a SQLite cache open, asked of the kernel's record
/// locks: no new permission, and it works on the read-only mount of another
/// app's sandbox (the locks belong to the file, not the mount).
#[derive(Debug, PartialEq, Eq)]
enum CacheUse {
    Free,
    /// A SQLite connection holds its locks: the app is running.
    Locked,
    /// The locks could not be asked, and the write-ahead log or its index
    /// is there: it may be running. Why, without paths.
    Unknown(String),
}

/// SQLite's lock layout (`os_unix.c`): every connection in WAL mode holds a
/// read lock on the index's "DMS" byte, and a shared lock on the database's
/// SHARED range, for as long as it is open.
const SHM_DMS_BYTE: i64 = 128;
const DB_SHARED_FIRST: i64 = 0x4000_0000 + 2;
const DB_SHARED_SIZE: i64 = 510;

fn cache_in_use(db: &Path) -> CacheUse {
    if !db.exists() {
        return CacheUse::Free;
    }
    let side = |suffix: &str| {
        let mut name = db.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    let (wal, shm) = (side("-wal"), side("-shm"));
    let probed = (
        lock_held(db, DB_SHARED_FIRST, DB_SHARED_SIZE),
        lock_held(&shm, SHM_DMS_BYTE, 1),
    );
    match probed {
        (Ok(true), _) | (_, Ok(true)) => CacheUse::Locked,
        (Ok(false), Ok(false)) => CacheUse::Free,
        (db_probe, shm_probe) => {
            if !wal.exists() && !shm.exists() {
                // No journal beside it: the database is whole on disk.
                return CacheUse::Free;
            }
            let why = |r: &std::io::Result<bool>| match r {
                Ok(_) => "ok".to_owned(),
                Err(e) => e.kind().to_string(),
            };
            CacheUse::Unknown(format!(
                "lock probe failed: database {}, index {}",
                why(&db_probe),
                why(&shm_probe)
            ))
        }
    }
}

/// Whether another process holds a lock that a write lock on `len` bytes
/// at `start` of `path` would conflict with. The file is opened read-only:
/// F_GETLK only asks, it takes nothing.
fn lock_held(path: &Path, start: i64, len: i64) -> std::io::Result<bool> {
    use std::os::fd::AsRawFd;
    let file = std::fs::File::open(path)?;
    // SAFETY: a zeroed flock is valid; every field the call reads is set.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as _;
    lock.l_whence = libc::SEEK_SET as _;
    lock.l_start = start as _;
    lock.l_len = len as _;
    // SAFETY: the descriptor is open for the call, and `lock` outlives it.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut lock) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(i32::from(lock.l_type) != libc::F_UNLCK)
}

/// [`migrate_dirs`] for one XDG base (`sub` is its name inside a sandbox:
/// config, cache or data): which predecessor's data now fills
/// `<base>/hylki`, if any did.
fn migrate_base(
    sub: &str,
    base: &Path,
    home: Option<&Path>,
    in_flatpak: bool,
    preds: &'static [Predecessor],
) -> Option<&'static Predecessor> {
    let new = base.join("hylki");
    // An empty directory holds nothing to keep: something made it before
    // the carry-over ran (#111). Clear it so the rename or copy can fill it.
    if is_empty_dir(&new) {
        let _ = std::fs::remove_dir(&new);
    }
    if new.exists() {
        return None;
    }
    for pred in preds {
        // Same base: a native install, or a rebased Flatpak. Never the
        // directory this app itself uses (this app under its old ID kept
        // its data under the same name).
        let old = base.join(pred.dir);
        if old != new && old.is_dir() {
            match std::fs::rename(&old, &new) {
                Ok(()) => {
                    tracing::info!("carried {} over to {}", old.display(), new.display());
                    return Some(pred);
                }
                Err(e) => tracing::warn!("could not carry {} over: {e}", old.display()),
            }
            return None;
        }
        // The old app's own sandbox, mounted read-only: copy.
        if !in_flatpak {
            continue;
        }
        let Some(home) = home else { continue };
        let old = home
            .join(".var/app")
            .join(pred.app_id)
            .join(sub)
            .join(pred.dir);
        if !old.is_dir() || same_tree(&old, &new) {
            continue;
        }
        // One copy at a time: a second launch during a long copy waits for
        // it, then finds the copy in place, rather than removing it under
        // the first. The lock file stays: removing it would let a third
        // start lock a new one while a second still holds the old.
        let _lock = lock_base(base);
        if new.exists() {
            return None;
        }
        // Into a directory beside it, renamed into place once whole: a
        // half copy under the real name would stop every later start from
        // trying again, and the rest of the mail would be missing for good.
        // One an earlier start did not finish (killed, logged out) is done
        // over.
        let partial = base.join(PARTIAL);
        if partial.symlink_metadata().is_ok() {
            tracing::info!("redoing an interrupted carry-over into {}", new.display());
            let _ = std::fs::remove_dir_all(&partial);
        }
        let carried = copy_dir(&old, &partial).and_then(|()| std::fs::rename(&partial, &new));
        if let Err(e) = &carried {
            tracing::warn!("could not carry {} over: {e}", old.display());
            let _ = std::fs::remove_dir_all(&partial);
        }
        if carried.is_ok() {
            tracing::info!("carried {} over to {}", old.display(), new.display());
            return Some(pred);
        }
        return None;
    }
    None
}

/// Where a copy is made before it is renamed to `hylki` in the same base.
const PARTIAL: &str = "hylki.carry-over";
/// The lock file of a carry-over in progress, in the same base.
const LOCK: &str = "hylki.carry-over.lock";

/// An exclusive lock on the carry-over of one base, held until dropped;
/// `None` when the lock file cannot be made (a read-only base: then there
/// is nothing to carry into either).
fn lock_base(base: &Path) -> Option<std::fs::File> {
    std::fs::create_dir_all(base).ok()?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(base.join(LOCK))
        .ok()?;
    file.lock().ok()?;
    Some(file)
}

fn is_empty_dir(path: &Path) -> bool {
    std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none())
}

/// Whether `old` is, through symlinks, the very place `new` would be
/// (Flatpak leaves `~/.var/app/<old id>` pointing at the new one after a
/// rebase): copying a tree into itself is not a migration.
fn same_tree(old: &Path, new: &Path) -> bool {
    let Ok(old) = old.canonicalize() else {
        return false;
    };
    let Some(parent) = new.parent() else {
        return false;
    };
    let Ok(parent) = parent.canonicalize() else {
        return false;
    };
    old.starts_with(&parent) || parent.starts_with(&old)
}

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let to = dst.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            // Kept as the link it was, whatever it points at (a directory,
            // or nothing any more): following it could copy a tree from
            // anywhere, and one odd link must not stop the whole carry-over.
            let copied = std::fs::read_link(entry.path())
                .and_then(|target| std::os::unix::fs::symlink(target, &to));
            if let Err(e) = copied {
                tracing::warn!("skipped the link {}: {e}", entry.path().display());
            }
        } else if kind.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            // Reflinks where the filesystem has them (btrfs, XFS): the mail
            // cache then costs nothing until one side changes.
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// Whether a predecessor is still installed, as far as this process can
/// see: its user-scope Flatpak export, or a binary on the usual paths. A
/// system-scope Flatpak is not visible from inside the sandbox, so
/// "not seen" is not "gone" — callers only act on what they can verify.
fn predecessor_seen(pred: &Predecessor) -> bool {
    let mut paths = vec![PathBuf::from("/var/lib/flatpak/exports/bin").join(pred.app_id)];
    if let Some(home) = crate::desktop::platform::home() {
        paths.push(
            home.join(".local/share/flatpak/exports/bin")
                .join(pred.app_id),
        );
        paths.push(home.join(".local/bin").join(pred.dir));
    }
    paths.push(PathBuf::from("/usr/bin").join(pred.dir));
    paths.push(PathBuf::from("/usr/local/bin").join(pred.dir));
    paths.iter().any(|p| p.exists())
}

/// Tidy what an earlier install left on the host, where it is safe to:
///
/// * Its GNOME Files extension is replaced by ours (the new file serves
///   the new app; two files would give Files two "Send with…" entries).
/// * Its per-user launcher copy and icon files (Settings → App icon) go
///   once its launch target is gone from a place this process can see,
///   so a predecessor still installed keeps the icon it was given.
pub(crate) fn tidy_host() {
    tidy_nautilus_extension();
    tidy_launchers();
}

fn tidy_nautilus_extension() {
    if let Some(dir) = crate::desktop::nautilus_ext::dir() {
        tidy_nautilus_extension_in(&dir);
    }
}

fn tidy_nautilus_extension_in(dir: &Path) {
    for pred in PREDECESSORS {
        // Under today's name the file is this app's own: Settings offers to
        // update it when it is an older copy.
        if shares_our_files(pred) {
            continue;
        }
        let old = dir.join(pred.nautilus_file);
        if !old.exists() {
            continue;
        }
        let ours = dir.join(crate::desktop::nautilus_ext::FILE_NAME);
        if !ours.exists() {
            if let Err(e) = std::fs::write(&ours, crate::desktop::nautilus_ext::SOURCE) {
                tracing::warn!(
                    "could not install the Files extension in place of {}: {e}",
                    old.display()
                );
                continue;
            }
            tracing::info!(
                "Files extension installed at {} in place of {}",
                ours.display(),
                old.display()
            );
        }
        let _ = std::fs::remove_file(dir.join(format!(
            ".{}.loaded",
            pred.nautilus_file.trim_end_matches(".py")
        )));
        match std::fs::remove_file(&old) {
            Ok(()) => tracing::info!("removed {}", old.display()),
            Err(e) => tracing::warn!("could not remove {}: {e}", old.display()),
        }
    }
}

fn tidy_launchers() {
    let Some(home) = crate::desktop::platform::home() else {
        return;
    };
    let share = home.join(".local/share");
    for pred in PREDECESSORS {
        if predecessor_seen(pred) || pred.app_id == crate::APP_ID {
            continue;
        }
        let launcher = share
            .join("applications")
            .join(format!("{}.desktop", pred.app_id));
        let ours = std::fs::read_to_string(&launcher)
            .map(|t| t.lines().any(|l| l.starts_with(pred.launcher_mark)))
            .unwrap_or(false);
        if !ours {
            continue;
        }
        // The launcher names its launch target; only act when that is gone.
        let try_exec = std::fs::read_to_string(&launcher).ok().and_then(|t| {
            t.lines()
                .find_map(|l| l.strip_prefix("TryExec=").map(str::to_string))
        });
        if try_exec.as_deref().is_some_and(|p| Path::new(p).exists()) {
            continue;
        }
        match std::fs::remove_file(&launcher) {
            Ok(()) => {
                tracing::info!("removed {}", launcher.display());
                crate::desktop::app_icon::sync_mime_cache(&share.join("applications"));
            }
            Err(e) => tracing::warn!("could not remove {}: {e}", launcher.display()),
        }
        let prefix = format!("{}-", pred.app_id);
        for size in ["512x512", "256x256"] {
            let dir = share.join("icons/hicolor").join(size).join("apps");
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with(&prefix) && name.ends_with(".png") {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
}

/// The predecessor the desktop still opens `mailto:` links with, if any:
/// read from the host's `mimeapps.list`. The sandbox cannot change that
/// setting, so the user is pointed at Settings → Default Apps instead.
pub(crate) fn default_mailer() -> Option<&'static Predecessor> {
    let mut files = Vec::new();
    if let Some(home) = crate::desktop::platform::home() {
        files.push(home.join(".config/mimeapps.list"));
        files.push(home.join(".local/share/applications/mimeapps.list"));
    }
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let mut in_defaults = false;
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_defaults = line == "[Default Applications]";
                continue;
            }
            if !in_defaults {
                continue;
            }
            if let Some(value) = line.strip_prefix("x-scheme-handler/mailto=") {
                let first = value.split(';').next().unwrap_or("").trim();
                return PREDECESSORS
                    .iter()
                    .find(|p| first == format!("{}.desktop", p.app_id));
            }
        }
    }
    None
}

/// The class and data-attribute names the app wrote into mail before they
/// took its own name: in drafts, templates and sent mail on the server, and in
/// bodies cached on disk.
const OLD_MARKUP_NAMES: &[(&str, &str)] = &[
    ("vireo-quote-attr", "hylki-quote-attr"),
    ("vireo-quote-mail", "hylki-quote-mail"),
    ("vireo-sig", "hylki-sig"),
    ("vireo-plain", "hylki-plain"),
    ("vireo-inline", "hylki-inline"),
    ("data-vireo-fit", "data-hylki-fit"),
];

/// A message body with the markup names an earlier version wrote replaced by
/// today's, so its signature, quote and plain-text parts are still known for
/// what they are. Only tags and style sheets are touched: a message that
/// merely mentions one of the names, such as a diff of this code, keeps its
/// text.
pub(crate) fn current_markup(html: String) -> String {
    if !html.contains("vireo-") {
        return html;
    }
    let rename = |part: &str| {
        let mut part = part.to_string();
        for (old, new) in OLD_MARKUP_NAMES {
            part = part.replace(old, new);
        }
        part
    };
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut at = 0;
    while let Some(open) = html[at..].find('<').map(|i| at + i) {
        out.push_str(&html[at..open]);
        let Some(close) = html[open..].find('>').map(|i| open + i + 1) else {
            at = open;
            break;
        };
        // A style element is renamed whole, its rules with its tag.
        let end = if lower[open..].starts_with("<style") {
            lower[close..].find("</style").map_or(close, |i| close + i)
        } else {
            close
        };
        out.push_str(&rename(&html[open..end]));
        at = end;
    }
    out.push_str(&html[at..]);
    out
}

#[cfg(test)]
mod tests {
    /// Old mail's markup comes out under today's names; its text does not.
    #[test]
    fn old_markup_names_are_renamed_in_tags_only() {
        use super::current_markup;
        let old = "<style>.vireo-plain{white-space:pre-wrap}</style>\
                   <div class=\"vireo-plain\">diff: .vireo-plain{}</div>\
                   <div class=\"x vireo-sig\">Ann</div><img data-vireo-fit=\"1\">";
        assert_eq!(
            current_markup(old.to_string()),
            "<style>.hylki-plain{white-space:pre-wrap}</style>\
             <div class=\"hylki-plain\">diff: .vireo-plain{}</div>\
             <div class=\"x hylki-sig\">Ann</div><img data-hylki-fit=\"1\">"
        );
        assert_eq!(current_markup("plain".to_string()), "plain");
        assert_eq!(current_markup("a < vireo-sig".to_string()), "a < vireo-sig");
    }

    use super::*;

    #[test]
    fn same_tree_sees_through_a_symlink() {
        let root = std::env::temp_dir().join(format!("hylki-legacy-test-{}", std::process::id()));
        let new_base = root.join("io.github.mtharpe.Hylki/config");
        std::fs::create_dir_all(&new_base).unwrap();
        std::os::unix::fs::symlink(
            root.join("io.github.mtharpe.Hylki"),
            root.join("co.hyprlab.Vireo"),
        )
        .unwrap();
        let old = root.join("co.hyprlab.Vireo/config/vireo");
        std::fs::create_dir_all(&old).unwrap();
        assert!(same_tree(&old, &new_base.join("hylki")));
        let elsewhere = root.join("other/config/vireo");
        std::fs::create_dir_all(&elsewhere).unwrap();
        assert!(!same_tree(&elsewhere, &new_base.join("hylki")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn predecessors_are_newest_first() {
        assert_eq!(PREDECESSORS[0].app_id, "co.hyprlab.Hylki");
        assert_eq!(PREDECESSORS[1].app_id, "co.hyprlab.Vireo");
        assert_eq!(PREDECESSORS[2].app_id, "com.getveem.Veem");
        // No predecessor is this app: its own data must never count as one.
        assert!(PREDECESSORS.iter().all(|p| p.app_id != crate::APP_ID));
    }

    /// A scratch home with a sandbox base for this app, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let root =
                std::env::temp_dir().join(format!("hylki-legacy-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join(".var/app").join(crate::APP_ID).join("config"))
                .unwrap();
            Scratch(root)
        }

        fn base(&self) -> PathBuf {
            self.0.join(".var/app").join(crate::APP_ID).join("config")
        }

        /// Writes `rel` (with its directories) under the home.
        fn write(&self, rel: &str, text: &str) {
            let path = self.0.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// #111: a fresh install, with no earlier app's data anywhere, starts
    /// empty and reports nothing carried over.
    #[test]
    fn a_fresh_install_carries_nothing() {
        let home = Scratch::new("fresh");
        let found = migrate_base("config", &home.base(), Some(&home.0), true, PREDECESSORS);
        assert!(found.is_none());
        assert!(!home.base().join("hylki").exists());
    }

    /// #111: the Flatpak under its old ID left accounts and settings in its
    /// own sandbox; they are copied into this one, and the old sandbox keeps
    /// its copy for the old app.
    #[test]
    fn the_old_app_ids_sandbox_is_copied_not_moved() {
        let home = Scratch::new("copy");
        home.write(
            ".var/app/co.hyprlab.Hylki/config/hylki/accounts.toml",
            "[[account]]\n",
        );
        home.write(
            ".var/app/co.hyprlab.Hylki/config/hylki/sub/settings.toml",
            "x = 1\n",
        );
        let found = migrate_base("config", &home.base(), Some(&home.0), true, PREDECESSORS);
        assert_eq!(found.map(|p| p.app_id), Some("co.hyprlab.Hylki"));
        let new = home.base().join("hylki");
        assert_eq!(
            std::fs::read_to_string(new.join("accounts.toml")).unwrap(),
            "[[account]]\n"
        );
        assert_eq!(
            std::fs::read_to_string(new.join("sub/settings.toml")).unwrap(),
            "x = 1\n"
        );
        let old = home
            .0
            .join(".var/app/co.hyprlab.Hylki/config/hylki/accounts.toml");
        assert!(old.exists(), "the old app's data stays where it was");
    }

    /// #111: the newest earlier name wins: an old-ID Hylki sandbox beside an
    /// even older Vireo one is the one carried over.
    #[test]
    fn the_old_app_id_wins_over_vireo() {
        let home = Scratch::new("order");
        home.write(
            ".var/app/co.hyprlab.Hylki/config/hylki/accounts.toml",
            "hylki",
        );
        home.write(
            ".var/app/co.hyprlab.Vireo/config/vireo/accounts.toml",
            "vireo",
        );
        let found = migrate_base("config", &home.base(), Some(&home.0), true, PREDECESSORS);
        assert_eq!(found.map(|p| p.name), Some("Hylki"));
        let copied = home.base().join("hylki/accounts.toml");
        assert_eq!(std::fs::read_to_string(copied).unwrap(), "hylki");
    }

    /// Data this app already has is never replaced, whatever an earlier
    /// install left.
    #[test]
    fn existing_data_is_left_alone() {
        let home = Scratch::new("existing");
        home.write(
            ".var/app/co.hyprlab.Hylki/config/hylki/accounts.toml",
            "old",
        );
        let mine = home.base().join("hylki/accounts.toml");
        std::fs::create_dir_all(mine.parent().unwrap()).unwrap();
        std::fs::write(&mine, "mine").unwrap();
        let found = migrate_base("config", &home.base(), Some(&home.0), true, PREDECESSORS);
        assert!(found.is_none());
        assert_eq!(std::fs::read_to_string(&mine).unwrap(), "mine");
    }

    /// #111: an empty `hylki` directory made before the carry-over ran (the
    /// crash log's, once) does not count as data of this app's own.
    #[test]
    fn an_empty_directory_does_not_block_the_copy() {
        let home = Scratch::new("empty");
        home.write(
            ".var/app/co.hyprlab.Hylki/config/hylki/accounts.toml",
            "old",
        );
        std::fs::create_dir_all(home.base().join("hylki")).unwrap();
        let found = migrate_base("config", &home.base(), Some(&home.0), true, PREDECESSORS);
        assert_eq!(found.map(|p| p.app_id), Some("co.hyprlab.Hylki"));
        let copied = home.base().join("hylki/accounts.toml");
        assert_eq!(std::fs::read_to_string(copied).unwrap(), "old");
    }

    /// Review of PR #89: a copy cut short (the app killed, a logout) is
    /// done again on the next start, and never left under the real name.
    #[test]
    fn an_interrupted_copy_is_done_again() {
        let home = Scratch::new("interrupted");
        home.write(".var/app/co.hyprlab.Hylki/data/hylki/cache.db", "mail");
        home.write(".var/app/co.hyprlab.Hylki/data/hylki/local/inbox", "kept");
        // What a killed copy leaves: part of the tree, beside the real name.
        let partial = home.base().join(PARTIAL);
        std::fs::create_dir_all(&partial).unwrap();
        std::fs::write(partial.join("cache.db"), "ma").unwrap();
        let found = migrate_base("data", &home.base(), Some(&home.0), true, PREDECESSORS);
        assert_eq!(found.map(|p| p.app_id), Some("co.hyprlab.Hylki"));
        let new = home.base().join("hylki");
        assert_eq!(
            std::fs::read_to_string(new.join("cache.db")).unwrap(),
            "mail"
        );
        assert_eq!(
            std::fs::read_to_string(new.join("local/inbox")).unwrap(),
            "kept"
        );
        assert!(!partial.exists());
    }

    /// A copy that fails leaves nothing under the real name, so the next
    /// start tries again.
    #[test]
    fn a_failed_copy_leaves_nothing_behind() {
        let home = Scratch::new("failed");
        home.write(
            ".var/app/co.hyprlab.Hylki/config/hylki/accounts.toml",
            "old",
        );
        // A file the copy cannot read.
        let unreadable = home.0.join(".var/app/co.hyprlab.Hylki/config/hylki/secret");
        std::fs::write(&unreadable, "x").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&unreadable).is_ok() {
            return; // root reads anything: nothing to test here
        }
        let found = migrate_base("config", &home.base(), Some(&home.0), true, PREDECESSORS);
        assert!(found.is_none());
        assert!(!home.base().join("hylki").exists());
        assert!(!home.base().join(PARTIAL).exists());
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// Review of PR #89: a link in the old tree, to a directory or to
    /// nothing, is copied as a link and the rest still comes across.
    #[test]
    fn links_in_the_old_tree_are_kept_as_links() {
        let home = Scratch::new("links");
        let old = home.0.join(".var/app/co.hyprlab.Hylki/data/hylki");
        home.write(".var/app/co.hyprlab.Hylki/data/hylki/cache.db", "mail");
        home.write(
            ".var/app/co.hyprlab.Hylki/data/hylki/attachments/a.pdf",
            "pdf",
        );
        std::os::unix::fs::symlink("attachments", old.join("to-dir")).unwrap();
        std::os::unix::fs::symlink("/nowhere/at/all", old.join("dangling")).unwrap();
        let found = migrate_base("data", &home.base(), Some(&home.0), true, PREDECESSORS);
        assert_eq!(found.map(|p| p.app_id), Some("co.hyprlab.Hylki"));
        let new = home.base().join("hylki");
        assert_eq!(
            std::fs::read_to_string(new.join("cache.db")).unwrap(),
            "mail"
        );
        assert_eq!(
            std::fs::read_link(new.join("to-dir")).unwrap(),
            Path::new("attachments")
        );
        assert_eq!(
            std::fs::read_link(new.join("dangling")).unwrap(),
            Path::new("/nowhere/at/all")
        );
        assert_eq!(
            std::fs::read_to_string(new.join("to-dir/a.pdf")).unwrap(),
            "pdf"
        );
    }

    /// Takes a lock the way another process would: an open file
    /// description lock conflicts with record locks even within this
    /// process, which F_GETLK then reports. Held while the file is open.
    fn hold_lock(path: &Path, kind: libc::c_int, start: i64, len: i64) -> std::fs::File {
        use std::os::fd::AsRawFd;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = kind as _;
        lock.l_whence = libc::SEEK_SET as _;
        lock.l_start = start as _;
        lock.l_len = len as _;
        let r = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &mut lock) };
        assert_eq!(r, 0, "{}", std::io::Error::last_os_error());
        file
    }

    /// Review of PR #89: a running old app (its SQLite connection's locks
    /// on the index and the database) is seen; with no lock, it is not.
    #[test]
    fn an_open_cache_is_seen_by_its_locks() {
        let home = Scratch::new("probe");
        home.write("cache.db", "db");
        home.write("cache.db-wal", "");
        home.write("cache.db-shm", &"\0".repeat(256));
        let db = home.0.join("cache.db");
        assert_eq!(cache_in_use(&db), CacheUse::Free);
        {
            let _held = hold_lock(&home.0.join("cache.db-shm"), libc::F_RDLCK, SHM_DMS_BYTE, 1);
            assert_eq!(cache_in_use(&db), CacheUse::Locked);
        }
        {
            let _held = hold_lock(&db, libc::F_RDLCK, DB_SHARED_FIRST, 1);
            assert_eq!(cache_in_use(&db), CacheUse::Locked);
        }
        assert_eq!(cache_in_use(&db), CacheUse::Free);
    }

    /// When the locks cannot be asked, a journal beside the database means
    /// it may be in use; without one the database is whole and free.
    #[test]
    fn an_unprobed_cache_counts_as_open_only_with_a_journal() {
        let home = Scratch::new("unprobed");
        home.write("cache.db", "db");
        let db = home.0.join("cache.db");
        // No index to probe, no journal: free.
        assert_eq!(cache_in_use(&db), CacheUse::Free);
        // A write-ahead log without its index: the index probe fails.
        home.write("cache.db-wal", "frames");
        assert!(matches!(cache_in_use(&db), CacheUse::Unknown(_)));
        // And the reason names no path.
        if let CacheUse::Unknown(why) = cache_in_use(&db) {
            assert!(!why.contains('/'), "{why}");
        }
    }

    /// No cache at all (Vireo's, an old app that never synced): free.
    #[test]
    fn no_cache_is_free() {
        let home = Scratch::new("nocache");
        assert_eq!(cache_in_use(&home.0.join("cache.db")), CacheUse::Free);
    }

    /// A running old app stops the carry-over before anything is copied or
    /// made; once it has quit, the copy goes through.
    #[test]
    fn a_running_old_app_blocks_the_carry_over() {
        let home = Scratch::new("running");
        home.write(".var/app/co.hyprlab.Hylki/data/hylki/cache.db", "db");
        home.write(
            ".var/app/co.hyprlab.Hylki/data/hylki/cache.db-shm",
            &"\0".repeat(256),
        );
        let shm = home
            .0
            .join(".var/app/co.hyprlab.Hylki/data/hylki/cache.db-shm");
        let ours = home.0.join(".var/app").join(crate::APP_ID);
        let bases = vec![
            ("config", ours.join("config")),
            ("cache", ours.join("cache")),
            ("data", ours.join("data")),
        ];
        {
            let _held = hold_lock(&shm, libc::F_RDLCK, SHM_DMS_BYTE, 1);
            let found = running_predecessor(&home.0, &bases, PREDECESSORS);
            assert_eq!(found.map(|p| p.app_id), Some("co.hyprlab.Hylki"));
        }
        assert!(running_predecessor(&home.0, &bases, PREDECESSORS).is_none());
    }

    /// Re-review of PR #89: once the data base has carried over, an old
    /// app running beside this one (upstream's keeps the old ID) never
    /// stops a start, even with the cache base still empty or missing.
    #[test]
    fn after_the_carry_over_a_running_old_app_does_not_block() {
        let home = Scratch::new("after");
        home.write(".var/app/co.hyprlab.Hylki/data/hylki/cache.db", "db");
        home.write(
            ".var/app/co.hyprlab.Hylki/data/hylki/cache.db-shm",
            &"\0".repeat(256),
        );
        let shm = home
            .0
            .join(".var/app/co.hyprlab.Hylki/data/hylki/cache.db-shm");
        let ours = home.0.join(".var/app").join(crate::APP_ID);
        home.write(
            &format!(".var/app/{}/config/hylki/accounts.toml", crate::APP_ID),
            "ours",
        );
        home.write(
            &format!(".var/app/{}/data/hylki/cache.db", crate::APP_ID),
            "ours",
        );
        let bases = vec![
            ("config", ours.join("config")),
            ("cache", ours.join("cache")),
            ("data", ours.join("data")),
        ];
        let _held = hold_lock(&shm, libc::F_RDLCK, SHM_DMS_BYTE, 1);
        // The cache base missing, then there but empty.
        assert!(running_predecessor(&home.0, &bases, PREDECESSORS).is_none());
        std::fs::create_dir_all(ours.join("cache/hylki")).unwrap();
        assert!(running_predecessor(&home.0, &bases, PREDECESSORS).is_none());
    }

    /// Outside a sandbox (native, AppImage) the old app ID used the same
    /// `hylki` directory as this one, so there is nothing to carry and
    /// nothing is renamed onto itself.
    #[test]
    fn a_native_install_has_nothing_to_carry() {
        let home = Scratch::new("native");
        let base = home.0.join(".config");
        std::fs::create_dir_all(&base).unwrap();
        home.write(
            ".var/app/co.hyprlab.Hylki/config/hylki/accounts.toml",
            "old",
        );
        let found = migrate_base("config", &base, Some(&home.0), false, PREDECESSORS);
        assert!(found.is_none());
        assert!(!base.join("hylki").exists());
    }

    /// #111: the tidying of an earlier name's files skips the files the old
    /// app ID shares with this one (the Files extension, data directory and
    /// launcher mark), and still covers Vireo's and Veem's.
    #[test]
    fn cleanup_spares_the_files_this_app_shares_with_its_old_id() {
        assert!(shares_our_files(&PREDECESSORS[0]));
        assert!(!shares_our_files(&PREDECESSORS[1]));
        assert!(!shares_our_files(&PREDECESSORS[2]));
        assert_eq!(
            PREDECESSORS[0].nautilus_file,
            crate::desktop::nautilus_ext::FILE_NAME
        );
    }

    /// The Files extension under today's name survives the tidying that
    /// replaces an older name's, which itself still goes.
    #[test]
    fn the_files_extension_tidy_keeps_ours() {
        let dir =
            std::env::temp_dir().join(format!("hylki-legacy-nautilus-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ours = dir.join(crate::desktop::nautilus_ext::FILE_NAME);
        std::fs::write(&ours, "older copy").unwrap();
        std::fs::write(dir.join("vireo-nautilus.py"), "vireo").unwrap();
        tidy_nautilus_extension_in(&dir);
        assert_eq!(std::fs::read_to_string(&ours).unwrap(), "older copy");
        assert!(!dir.join("vireo-nautilus.py").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The carry-over notice tells the same app under its old ID apart from
    /// its earlier names.
    #[test]
    fn the_old_app_id_is_the_same_name() {
        assert!(same_name(&PREDECESSORS[0]));
        assert!(!same_name(&PREDECESSORS[1]));
    }
}
