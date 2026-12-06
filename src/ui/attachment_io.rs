//! Opening an attachment in another application: staging its bytes in a
//! private directory and handing the file over, through GIO natively or
//! through the OpenURI portal inside Flatpak. And saving one where the user
//! picks.

use std::sync::Arc;

use gtk::prelude::*;

use crate::i18n::{i18n, i18n_f};

/// Ask where to save one attachment ("Save Attachment", the file's own name
/// offered) and write it there (see [`save_bytes_as`]).
pub(crate) fn save_attachment_as(name: &str, data: Arc<[u8]>, parent: Option<&gtk::Window>) {
    save_bytes_as(name, &i18n("Save Attachment"), data, parent);
}

/// Ask where to save `data` and write it there, off the GTK thread: a
/// large file on a slow or network mount used to freeze the window (#57).
/// A failed write is shown in the app's error notice ("Could not save X:
/// reason") instead of the dialog closing on nothing. A cancelled dialog is
/// an answer, not a failure; a place without a local path is passed over.
pub(crate) fn save_bytes_as(
    initial_name: &str,
    title: &str,
    data: Arc<[u8]>,
    parent: Option<&gtk::Window>,
) {
    let dialog = gtk::FileDialog::builder()
        .initial_name(initial_name)
        .title(title)
        .build();
    let fallback = initial_name.to_string();
    dialog.save(parent, gtk::gio::Cancellable::NONE, move |res| {
        let Some(path) = res.ok().and_then(|f| f.path()) else {
            return;
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(fallback);
        write_off_thread(move || {
            std::fs::write(&path, &data)
                .err()
                .map(|e| (name, e.to_string()))
                .into_iter()
                .collect()
        });
    });
}

/// Write every file into `dir` ("Save All"), off the GTK thread, each under
/// a name not taken yet (see [`create_unique`]). The files that could not be
/// written are named in one error notice.
pub(crate) fn save_all_into(dir: std::path::PathBuf, files: Vec<(String, Arc<[u8]>)>) {
    write_off_thread(move || write_all_into(&dir, &files));
}

/// Run a write job on GIO's blocking pool and report what it could not
/// write, back on the GTK thread.
fn write_off_thread(job: impl FnOnce() -> Vec<SaveFailure> + Send + 'static) {
    gtk::glib::spawn_future_local(async move {
        let failures = gtk::gio::spawn_blocking(job).await.unwrap_or_else(|_| {
            vec![(i18n("the file"), i18n("the save stopped unexpectedly"))]
        });
        if let Some(text) = save_failed_text(&failures) {
            tracing::warn!("{text}");
            crate::app::notice_error(text);
        }
    });
}

/// A file that could not be saved: its name and why.
pub(crate) type SaveFailure = (String, String);

/// Write each file into `dir` under its own name made safe (no path
/// separators), never over a file already there. Returns the failures.
pub(crate) fn write_all_into(
    dir: &std::path::Path,
    files: &[(String, Arc<[u8]>)],
) -> Vec<SaveFailure> {
    files
        .iter()
        .filter_map(|(name, data)| {
            let safe = name.replace(['/', '\\'], "_");
            let written = create_unique(dir, &safe)
                .and_then(|mut file| std::io::Write::write_all(&mut file, data));
            written.err().map(|e| (name.clone(), e.to_string()))
        })
        .collect()
}

/// Create `dir/name`, or `dir/stem-N.ext` when that is taken: Save All must
/// not replace a file already in the folder without asking (f068). The file
/// is created new, so a name taken between looking and writing is skipped
/// rather than written over.
fn create_unique(dir: &std::path::Path, name: &str) -> std::io::Result<std::fs::File> {
    let path = std::path::Path::new(name);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(name);
    let ext = path.extension().and_then(|e| e.to_str());
    for n in 0u32.. {
        let candidate = match (n, ext) {
            (0, _) => name.to_string(),
            (_, Some(ext)) => format!("{stem}-{n}.{ext}"),
            (_, None) => format!("{stem}-{n}"),
        };
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join(candidate))
        {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            other => return other,
        }
    }
    unreachable!("an unbounded counter always reaches a free name")
}

/// What the error notice says about failed saves: the file and the reason
/// for one, the files' names for several. `None` when all were saved.
pub(crate) fn save_failed_text(failures: &[SaveFailure]) -> Option<String> {
    match failures {
        [] => None,
        [(name, error)] => Some(i18n_f(
            "Could not save “{name}”: {error}",
            &[("name", name), ("error", error)],
        )),
        many => {
            let names: Vec<String> = many.iter().map(|(n, _)| format!("“{n}”")).collect();
            let n = many.len().to_string();
            Some(crate::i18n::ni18n_f(
                "Could not save {n} file: {names}",
                "Could not save {n} files: {names}",
                many.len() as u32,
                &[("n", &n), ("names", &names.join(", "))],
            ))
        }
    }
}

/// File name endings that run as a program, or carry one, when opened with
/// the desktop's default handler: the ones a file manager would at least
/// ask about, and the Windows ones a Wine install hands to Wine.
const RISKY_EXTENSIONS: &[&str] = &[
    "desktop",
    "sh",
    "bash",
    "zsh",
    "ksh",
    "csh",
    "fish",
    "command",
    "run",
    "bin",
    "elf",
    "so",
    "appimage",
    "flatpakref",
    "flatpakrepo",
    "deb",
    "rpm",
    "apk",
    "snap",
    "flatpak",
    "jar",
    "jnlp",
    "py",
    "pyc",
    "pl",
    "rb",
    "php",
    "exe",
    "msi",
    "com",
    "scr",
    "pif",
    "bat",
    "cmd",
    "ps1",
    "psm1",
    "vbs",
    "vbe",
    "js",
    "jse",
    "wsf",
    "wsh",
    "hta",
    "lnk",
    "reg",
    "cpl",
    "msc",
    "dll",
    "docm",
    "xlsm",
    "pptm",
    "dotm",
    "xltm",
    "xlsb",
    "xlam",
    "ppsm",
    "potm",
    "ppam",
    "sldm",
];

/// Whether an attachment is a program or a script by its name, or by its
/// first bytes (an ELF or Windows binary, or a `#!` script) whatever it is
/// called. Its name and type come from whoever sent it, so the bytes are
/// looked at too.
fn is_risky_attachment(name: &str, data: &[u8]) -> bool {
    let name = name.trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    let risky_name = name.rsplit_once('.').is_some_and(|(_, ext)| {
        RISKY_EXTENSIONS
            .iter()
            .any(|r| r.eq_ignore_ascii_case(ext.trim()))
    });
    risky_name || data.starts_with(b"\x7fELF") || data.starts_with(b"MZ") || data.starts_with(b"#!")
}

/// Open an attachment, asking first when it is a program or a script (see
/// [`is_risky_attachment`]).
pub(crate) fn open_bytes(name: &str, data: &[u8], parent: Option<&gtk::Window>) {
    open_bytes_then(name, data, parent, |_| {});
}

/// How an open went: handed to an application, or not, with why when the
/// user has not been told already (a cancelled chooser, or a failure the
/// "could not be opened" dialog showed, is `Err(None)`).
pub(crate) type Opened = Result<(), Option<String>>;

/// [`open_bytes`], then `done` with how it went. A program or script the
/// user declines to open never calls `done`.
pub(crate) fn open_bytes_then(
    name: &str,
    data: &[u8],
    parent: Option<&gtk::Window>,
    done: impl FnOnce(Opened) + 'static,
) {
    let done: Box<dyn FnOnce(Opened)> = Box::new(done);
    // An attached message is read here, in a window of its own (#622).
    // Handed to the desktop, it came back to Hylki as a file to attach.
    if crate::mail::message_file::is_message(name, data) {
        match stage(name, data) {
            Some(path) => {
                crate::app::queue_message_file(path);
                done(Ok(()));
            }
            None => done(Err(Some(i18n("The file could not be created.")))),
        }
        return;
    }
    if !is_risky_attachment(name, data) {
        open_now(name, data, parent, done);
        return;
    }
    let (owned_name, owned_data, owned_parent) = (name.to_string(), data.to_vec(), parent.cloned());
    crate::ui::dialog::confirm_destructive(
        parent,
        &crate::i18n::i18n_f("Open “{name}”?", &[("name", name)]),
        &i18n(
            "This attachment is a program or a script. Opening it can run it with your permissions. Open it only if you expected it and trust where it came from.",
        ),
        "open",
        &i18n("Open Anyway"),
        move || open_now(&owned_name, &owned_data, owned_parent.as_ref(), done),
    );
}

/// Write bytes to a temp file and open it in the default application.
///
/// The filename comes from an email, so it comes from whoever sent it. The
/// sanitizer in `stage` removes every path separator, which is what stops traversal;
/// the rest of the care here is about `/tmp` being shared on a native install
/// (under Flatpak it is per-app): the directory is created private and its
/// ownership checked, and each file is created fresh rather than written
/// through whatever already sits at a guessable path.
///
/// Launched through the portal's `UriLauncher` rather than
/// `AppInfo::launch_default_for_uri`: for a type with no registered default
/// (common for attachments — nothing may ever have been "set as default" for
/// a `.pdf`) the portal falls back to GNOME's own app-chooser dialog instead
/// of silently doing nothing.
fn open_now(name: &str, data: &[u8], parent: Option<&gtk::Window>, done: Box<dyn FnOnce(Opened)>) {
    let Some(path) = stage(name, data) else {
        done(Err(Some(i18n("The file could not be created."))));
        return;
    };
    let uri = format!("file://{}", path.to_string_lossy());
    // Outside Flatpak, GIO launches the default handler directly; the portal
    // route has been seen accepting an OpenURI request and then launching
    // nothing — reported success, no app, click looked dead. Inside the
    // sandbox the portal is the only road out and GIO's launcher is the one
    // that can't work. So each side leads with the road that works for it
    // and keeps the other as the fallback.
    if crate::desktop::platform::is_flatpak() {
        // Inside the sandbox the file was staged into the app's PRIVATE /tmp —
        // a path the host cannot read. Handing the portal a file:// URI string
        // therefore launches a handler pointed at a file that, host-side, does
        // not exist. FileLauncher instead passes the file as a descriptor
        // through the document portal, which exports it where the handler can
        // read it. When even that fails (a broken portal), say so instead of
        // doing nothing — a host-side AppInfo fallback can't work here.
        // Not GTK's FileLauncher: in this runtime it mis-finishes its own
        // async task in the sandboxed path (task-tag assertion), so its
        // callback never fires and every failure vanishes. Speaking the
        // portal protocol directly restores the contract.
        portal_open_file(path, false, parent.cloned(), done);
    } else if let Err(e) =
        gtk::gio::AppInfo::launch_default_for_uri(&uri, gtk::gio::AppLaunchContext::NONE)
    {
        tracing::warn!("gio launch failed ({e}), trying the portal");
        let owned = parent.cloned();
        gtk::UriLauncher::new(&uri).launch(
            parent,
            gtk::gio::Cancellable::NONE,
            move |res| match res {
                Ok(()) => done(Ok(())),
                Err(e) => {
                    tracing::warn!("portal launch also failed: {e}");
                    launch_failed_dialog(owned.as_ref(), &e.to_string());
                    done(Err(None));
                }
            },
        );
    } else {
        done(Ok(()));
    }
}

/// Write an attachment's bytes to a fresh private file, under its name made
/// safe (see `open_now`), and return where.
pub(crate) fn stage(name: &str, data: &[u8]) -> Option<std::path::PathBuf> {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let dir = attachment_dir()?;
    let base = if safe.is_empty() {
        "attachment".to_string()
    } else {
        safe
    };
    let Some((mut file, path)) = create_private(&dir, &base) else {
        tracing::warn!("could not open a temporary file for the attachment");
        return None;
    };
    // Write through the handle rather than reopening by path: the checks below
    // are about what is at that name, and going back through it would hand the
    // result to whatever is there by the time we look again.
    if let Err(e) = std::io::Write::write_all(&mut file, data) {
        tracing::warn!("could not write the attachment: {e}");
        return None;
    }
    drop(file);
    Some(path)
}

/// Both launch roads failed — tell the user what happened and what still
/// works, rather than leaving a click that does nothing.
fn launch_failed_dialog(parent: Option<&gtk::Window>, error: &str) {
    let dialog = gtk::AlertDialog::builder()
        .message(i18n("The file could not be opened"))
        // No Flatseal toggle can help here: portal access is not a
        // permission, and the failure is inside the portal's own launcher.
        // Offer the steps that actually work.
        .detail(i18n_f(
            "The desktop portal reported: {error}\n\n• Download the file, then open it from Files\n• Updating “xdg-desktop-portal” and logging back in may fix direct opening",
            &[("error", error)],
        ))
        .modal(true)
        .build();
    dialog.show(parent);
}

/// Open a staged file through the OpenURI portal (`portal_request` in the
/// launch module speaks the protocol). Response 0 is success. On the quiet
/// attempt (`ask == false`) any failure retries once with the app chooser —
/// the backend's own dialog, whose launch machinery works even where the
/// direct default-handler launch is broken (seen on Fedora 44), and whose
/// "always open with" sticks in the permission store. A cancelled chooser
/// (1) is not an error; any other chooser failure gets the dialog.
fn portal_open_file(
    path: std::path::PathBuf,
    ask: bool,
    parent: Option<gtk::Window>,
    done: Box<dyn FnOnce(Opened)>,
) {
    use gtk::gio;
    use gtk::glib;
    use gtk::glib::prelude::*;
    use std::os::fd::AsFd;

    let file = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!("staged attachment vanished: {e}");
            done(Err(Some(e.to_string())));
            return;
        }
    };
    let fd_list = gio::UnixFDList::new();
    let handle = match fd_list.append(file.as_fd()) {
        Ok(h) => h,
        Err(e) => {
            launch_failed_dialog(parent.as_ref(), &e.to_string());
            done(Err(None));
            return;
        }
    };
    let retry_path = path.clone();
    let retry_parent = parent.clone();
    // The portal's answer comes once; its callback is only `Fn`.
    let done = std::cell::RefCell::new(Some(done));
    crate::ui::launch::portal_request(
        "OpenFile",
        Some(fd_list),
        move |token| {
            let options = glib::VariantDict::new(None);
            options.insert_value("handle_token", &token.to_variant());
            if ask {
                options.insert_value("ask", &true.to_variant());
            }
            // Not the tuple's ToVariant: that boxes the dict as a nested "v"
            // and the portal rejects "(shv)". tuple_from_iter splices each
            // child at its own type, producing the "(sha{sv})" the interface
            // declares.
            glib::Variant::tuple_from_iter([
                "".to_variant(),
                glib::variant::Handle(handle).to_variant(),
                options.end(),
            ])
        },
        move |res| {
            let Some(done) = done.borrow_mut().take() else {
                return;
            };
            match res {
                Err(e) => {
                    tracing::warn!("portal OpenFile call failed: {e}");
                    launch_failed_dialog(retry_parent.as_ref(), &e);
                    done(Err(None));
                }
                // The user cancelled — on EITHER attempt. When no default
                // handler is registered, the backend shows its chooser even on
                // the quiet attempt, so a cancel can arrive with ask == false
                // too; treating that as a failure re-asked and the dialog popped
                // right back up (issue #65). A cancel is an answer, never a
                // reason to ask again.
                Ok(0) => done(Ok(())),
                Ok(1) => done(Err(None)),
                Ok(code) if !ask => {
                    tracing::warn!("portal open answered {code}; retrying with the chooser");
                    portal_open_file(retry_path.clone(), true, retry_parent.clone(), done);
                }
                Ok(code) => {
                    launch_failed_dialog(
                        retry_parent.as_ref(),
                        &format!("the portal answered response code {code}"),
                    );
                    done(Err(None));
                }
            }
        },
    );
}

/// The private directory opened attachments are staged in, created if needed.
///
/// Returns `None` if the path exists but is not a directory we own with nobody
/// else's access — an attacker who pre-creates it on a shared host would
/// otherwise get every attachment the user opens.
fn attachment_dir() -> Option<std::path::PathBuf> {
    let dir = staging_dir()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        if !dir.exists() {
            let _ = std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir);
        }
        // `symlink_metadata`, so a symlink pointing at somewhere friendlier is
        // seen for what it is rather than followed.
        let md = std::fs::symlink_metadata(&dir).ok()?;
        if !md.is_dir() || md.uid() != our_uid() {
            tracing::warn!("{} is not ours; not staging attachments", dir.display());
            return None;
        }
        if md.permissions().mode() & 0o077 != 0 {
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = std::fs::create_dir_all(&dir);
    }
    Some(dir)
}

/// Create a new 0600 file for `base` in `dir`, returning it open with its path.
///
/// `create_new` means an existing file — or a symlink planted at a guessable
/// name — makes the call fail rather than being written through, so the next
/// candidate name is tried instead. Overwriting the user's previous copy of the
/// same attachment silently would also be wrong.
fn create_private(
    dir: &std::path::Path,
    base: &str,
) -> Option<(std::fs::File, std::path::PathBuf)> {
    for n in 0..64 {
        let name = if n == 0 {
            base.to_string()
        } else {
            match base.rsplit_once('.') {
                Some((stem, ext)) if !stem.is_empty() => format!("{stem}-{n}.{ext}"),
                _ => format!("{base}-{n}"),
            }
        };
        let path = dir.join(&name);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
            // Refuse to follow a symlink instead of racing to check for one.
            // 0o400000 is O_NOFOLLOW on every Linux arch Hylki ships for; the
            // wrong constant here once passed O_DIRECTORY (0o200000) instead,
            // which made this open() fail and every attachment click a no-op.
            opts.custom_flags(0o400000 /* O_NOFOLLOW */);
        }
        if let Ok(file) = opts.open(&path) {
            return Some((file, path));
        }
    }
    None
}

/// This process's real user ID.
///
/// Hylki has no libc dependency; `getuid` is always available and cannot fail,
/// so declaring it directly is cheaper than taking one on.
#[cfg(unix)]
fn our_uid() -> u32 {
    extern "C" {
        fn getuid() -> u32;
    }
    unsafe { getuid() }
}

/// Where opened attachments are staged.
///
/// Inside Flatpak /tmp is PRIVATE to the sandbox: the document portal
/// validates an exported fd by re-opening its path in the HOST namespace,
/// so a /tmp-staged file fails validation and every portal open dies
/// silently before any UI. $XDG_RUNTIME_DIR/app/$FLATPAK_ID is
/// bind-mounted from the host at the SAME path — the one temp location
/// both sides of the sandbox agree on (and it's session-scoped tmpfs,
/// like /tmp). Native builds keep /tmp.
fn staging_dir() -> Option<std::path::PathBuf> {
    staging_dir_for(
        std::env::var("FLATPAK_ID").ok().as_deref(),
        std::env::var("XDG_RUNTIME_DIR").ok().as_deref(),
        &std::env::temp_dir(),
    )
}

fn staging_dir_for(
    flatpak_id: Option<&str>,
    runtime_dir: Option<&str>,
    temp_dir: &std::path::Path,
) -> Option<std::path::PathBuf> {
    match flatpak_id {
        Some(app_id) => Some(
            std::path::Path::new(runtime_dir?)
                .join("app")
                .join(app_id)
                .join("vireo-attachments"),
        ),
        None => Some(temp_dir.join("vireo-attachments")),
    }
}

/// Delete anything left in the attachment staging directory.
///
/// Opened attachments used to accumulate in `/tmp` for the life of the machine —
/// decrypted, readable, and long past the point the user considers them gone.
/// Called once at startup, because the helper application the user opened a file
/// with may still have it open while Hylki is running. It clears the directory
/// [`attachment_dir`] stages in, which under Flatpak is not /tmp.
pub(crate) fn purge_attachment_dir() {
    let Some(dir) = staging_dir() else { return };
    if !dir.exists() {
        return;
    }
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => tracing::debug!("cleared staged attachments in {}", dir.display()),
        Err(e) => tracing::warn!("could not clear {}: {e}", dir.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_and_scripts_are_asked_about_by_name_or_by_bytes() {
        for (name, data, risky) in [
            ("report.pdf", &b"%PDF-1.7"[..], false),
            ("photo.JPG", b"\xff\xd8\xff", false),
            ("notes.txt", b"plain words", false),
            ("invite.ics", b"BEGIN:VCALENDAR", false),
            ("setup.desktop", b"[Desktop Entry]", true),
            ("install.sh", b"echo", true),
            ("Tool.AppImage", b"", true),
            ("app.jar", b"PK", true),
            ("invoice.pdf.exe", b"", true),
            ("invoice.exe. ", b"", true),
            ("macro.DOCM", b"PK", true),
            ("show.ppsm", b"PK", true),
            ("App.flatpak", b"", true),
            // What the name hides, the first bytes give away.
            ("invoice.pdf", b"\x7fELF\x02\x01", true),
            ("readme.txt", b"#!/bin/sh\nrm -rf ~", true),
            ("cv.doc", b"MZ\x90\x00", true),
            // The desktop types these by the ending, so they count as one.
            (".sh", b"", true),
            (".desktop", b"", true),
            ("noextension", b"", false),
        ] {
            assert_eq!(is_risky_attachment(name, data), risky, "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn staged_files_are_new_private_and_never_written_through() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hylki-stage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let name = |base: &str| {
            let (_, path) = create_private(&dir, base).expect("a file");
            path.file_name().unwrap().to_string_lossy().into_owned()
        };
        assert_eq!(name("a.txt"), "a.txt");
        assert_eq!(name("a.txt"), "a-1.txt");
        assert_eq!(name("a.txt"), "a-2.txt");
        assert_eq!(name(".bashrc"), ".bashrc");
        assert_eq!(name(".bashrc"), ".bashrc-1");
        assert_eq!(name("noext"), "noext");
        assert_eq!(name("noext"), "noext-1");
        let mode = std::fs::metadata(dir.join("a.txt"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        // A symlink planted at the name is skipped, not followed.
        let target = dir.join("target");
        std::fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, dir.join("b.txt")).unwrap();
        assert_eq!(name("b.txt"), "b-1.txt");
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hylki-{tag}-{}",
            crate::rng::token(12).unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn files(names: &[(&str, &str)]) -> Vec<(String, Arc<[u8]>)> {
        names
            .iter()
            .map(|(n, d)| (n.to_string(), Arc::from(d.as_bytes())))
            .collect()
    }

    #[test]
    fn save_all_picks_a_free_name_instead_of_overwriting() {
        let dir = temp_dir("saveall");
        std::fs::write(dir.join("report.pdf"), b"keep me").unwrap();
        std::fs::write(dir.join("report-1.pdf"), b"and me").unwrap();
        std::fs::write(dir.join("notes"), b"me too").unwrap();
        let failures = write_all_into(
            &dir,
            &files(&[("report.pdf", "new"), ("notes", "new notes"), ("a/b.txt", "ab")]),
        );
        assert!(failures.is_empty(), "{failures:?}");
        let read = |n: &str| std::fs::read(dir.join(n)).unwrap();
        assert_eq!(read("report.pdf"), b"keep me", "the existing file was left alone");
        assert_eq!(read("report-1.pdf"), b"and me");
        assert_eq!(read("report-2.pdf"), b"new");
        assert_eq!(read("notes"), b"me too");
        assert_eq!(read("notes-1"), b"new notes");
        // A path separator in a sender's name never leaves the folder.
        assert_eq!(read("a_b.txt"), b"ab");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A failed write is reported, not dropped (#57), and the files that
    /// could be written still are.
    #[test]
    fn save_all_reports_each_file_it_could_not_write() {
        // Failures that hold as root too: CI runs as root, where a
        // read-only folder would take the file anyway.
        let dir = temp_dir("saveall-fail");
        let gone = dir.join("missing");
        let failures = write_all_into(&gone, &files(&[("a.txt", "a"), ("b.txt", "b")]));
        assert_eq!(
            failures.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            ["a.txt", "b.txt"]
        );
        assert!(failures.iter().all(|(_, why)| !why.is_empty()));
        assert!(!gone.exists());

        // One failure among successes: only that one is named.
        let long = format!("{}.pdf", "x".repeat(300));
        let failures = write_all_into(&dir, &files(&[("ok.txt", "ok"), (&long, "no")]));
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert_eq!(failures[0].0, long);
        assert_eq!(std::fs::read(dir.join("ok.txt")).unwrap(), b"ok");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_error_notice_names_the_file_and_the_reason() {
        assert_eq!(save_failed_text(&[]), None);
        assert_eq!(
            save_failed_text(&[("report.pdf".into(), "Permission denied (os error 13)".into())])
                .as_deref(),
            Some("Could not save “report.pdf”: Permission denied (os error 13)")
        );
        assert_eq!(
            save_failed_text(&[
                ("a.pdf".into(), "No space left on device".into()),
                ("b.png".into(), "No space left on device".into()),
            ])
            .as_deref(),
            Some("Could not save 2 files: “a.pdf”, “b.png”")
        );
    }

    /// No attachment save writes on the GTK thread any more, nor drops its
    /// error (#57): every place that saves goes through the helpers above.
    #[test]
    fn attachment_saves_go_through_the_off_thread_helpers() {
        for (file, source) in [
            ("lightbox.rs", include_str!("lightbox.rs")),
            ("attachment_drawer/actions.rs", include_str!("attachment_drawer/actions.rs")),
            ("message_view/menu.rs", include_str!("message_view/menu.rs")),
            ("message_window/on_inputs.rs", include_str!("message_window/on_inputs.rs")),
            ("attachments_gallery/items.rs", include_str!("attachments_gallery/items.rs")),
            ("app/attachments.rs", include_str!("../app/attachments.rs")),
        ] {
            assert!(!source.contains("fs::write("), "{file} writes on the GTK thread");
        }
    }

    /// The startup purge and the staging must agree on the directory:
    /// under Flatpak the purge once cleared /tmp while the files sat in the
    /// runtime directory.
    #[test]
    fn the_purge_clears_where_attachments_are_staged() {
        let tmp = std::path::Path::new("/tmp");
        assert_eq!(
            staging_dir_for(Some("io.github.mtharpe.Hylki"), Some("/run/user/1000"), tmp),
            Some(std::path::PathBuf::from(
                "/run/user/1000/app/io.github.mtharpe.Hylki/vireo-attachments"
            ))
        );
        assert_eq!(
            staging_dir_for(None, Some("/run/user/1000"), tmp),
            Some(std::path::PathBuf::from("/tmp/vireo-attachments"))
        );
        // Without a runtime directory a Flatpak has nowhere to stage, and
        // nothing to purge.
        assert_eq!(staging_dir_for(Some("io.github.mtharpe.Hylki"), None, tmp), None);
    }
}
