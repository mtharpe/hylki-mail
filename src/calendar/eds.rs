//! Calendars and task lists in Evolution Data Server: which ones can take a
//! new item, and writing one there.

use std::collections::HashMap;

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use super::{ical, AccountNames, Item, ItemKind, Source};
use crate::desktop::platform::{keyfile, keyfile_value};

pub(super) const FACTORY_PATH: &str = "/org/gnome/evolution/dataserver/CalendarFactory";
pub(super) const FACTORY_IFACE: &str = "org.gnome.evolution.dataserver.CalendarFactory";
pub(super) const CALENDAR_IFACE: &str = "org.gnome.evolution.dataserver.Calendar";

/// Backends that only ever read: birthdays from Contacts, the weather, and
/// subscribed (webcal) calendars.
const READ_ONLY_BACKENDS: [&str; 3] = ["contacts", "weather", "webcal"];

/// The calendars, or the task lists, a new item can go to, the local ones
/// first, each under its account's name here. `None` when EDS is not there
/// to ask. Blocking: call it off the UI thread.
pub(crate) fn sources(kind: ItemKind, mut names: AccountNames) -> Option<Vec<Source>> {
    crate::contacts::calendar_factory_dest()?;
    let registry = crate::contacts::registry_sources()?;
    let data: HashMap<String, String> = registry
        .into_iter()
        .map(|(_, uid, data)| (uid, data))
        .collect();
    names.given = crate::contacts::contact_sources::names();
    Some(sources_from(kind, &data, &names))
}

/// [`sources`], from the registry's sources by UID.
fn sources_from(
    kind: ItemKind,
    registry: &HashMap<String, String>,
    names: &AccountNames,
) -> Vec<Source> {
    let section = section(kind);
    // An address two accounts sign in with (iCloud's and Microsoft's, say)
    // can't say which mail account's nickname is meant.
    let mut identities: HashMap<String, usize> = HashMap::new();
    for data in registry.values() {
        if let Some(i) = keyfile_value(data, "Collection", "Identity") {
            *identities.entry(i.to_lowercase()).or_default() += 1;
        }
    }
    let mut found: Vec<(Option<String>, Source)> = Vec::new();
    for (uid, data) in registry {
        let Some(kf) = keyfile(data) else {
            continue;
        };
        if !kf.has_group(section) || kf.boolean("Data Source", "Enabled").ok() == Some(false) {
            continue;
        }
        let backend = kf.string(section, "BackendName").unwrap_or_default();
        if READ_ONLY_BACKENDS.contains(&backend.as_str()) || upgraded_reminders(data) {
            continue;
        }
        let coll = collection(data, registry);
        let account = match &coll {
            Some(Collection { enabled: false, .. }) => continue,
            Some(c) => Some(c.name(names, |i| identities.get(i).copied().unwrap_or(0) > 1)),
            None => None,
        };
        let identity = coll
            .and_then(|c| c.identity)
            .map(|i| i.trim().to_lowercase())
            .filter(|i| !i.is_empty());
        let own = keyfile_value(data, "Data Source", "DisplayName").unwrap_or_else(|| uid.clone());
        let name = match &account {
            Some(a) if *a != own => format!("{a} · {own}"),
            _ => own,
        };
        found.push((
            account,
            Source {
                uid: uid.clone(),
                name,
                account: identity,
            },
        ));
    }
    found.sort_by_key(|(account, s)| {
        (
            account.is_some(),
            account.as_ref().map(|a| a.to_lowercase()),
            s.name.to_lowercase(),
        )
    });
    found.into_iter().map(|(_, s)| s).collect()
}

/// A calendar source and the account it belongs to, for matching an
/// invitation to the calendar its own account keeps it in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CalendarInfo {
    pub(crate) uid: String,
    /// The account collection's backend ("google", "webdav", ...).
    pub(crate) collection_backend: Option<String>,
    /// The address the collection signs in with.
    pub(crate) collection_identity: Option<String>,
    /// A CalDAV calendar's id, URL-decoded and lowercase: the segment of its
    /// `ResourcePath` after `/caldav/v2/` and before `/events`.
    pub(crate) calendar_id: Option<String>,
    pub(crate) writable: bool,
}

/// Every calendar in the registry, by source UID order.
pub(crate) fn calendar_infos_from(registry: &HashMap<String, String>) -> Vec<CalendarInfo> {
    let mut infos = Vec::new();
    for (uid, data) in registry {
        let Some(kf) = keyfile(data) else {
            continue;
        };
        if !kf.has_group("Calendar") {
            continue;
        }
        let backend = kf.string("Calendar", "BackendName").unwrap_or_default();
        let collection = collection(data, registry);
        let collection_backend = collection.as_ref().and_then(|c| c.backend.clone());
        let collection_identity = collection.as_ref().and_then(|c| c.identity.clone());
        let calendar_id =
            keyfile_value(data, "WebDAV Backend", "ResourcePath").and_then(|p| calendar_id_of(&p));
        let google = collection_backend.as_deref() == Some("google");
        // A calendar switched off, or under an account whose calendars are,
        // takes nothing (as in `sources_from`).
        let enabled = kf.boolean("Data Source", "Enabled").ok() != Some(false)
            && collection.as_ref().is_none_or(|c| c.enabled);
        let writable = enabled
            && !READ_ONLY_BACKENDS.contains(&backend.as_str())
            && !(google && backend != "caldav");
        infos.push(CalendarInfo {
            uid: uid.clone(),
            collection_backend,
            collection_identity,
            calendar_id,
            writable,
        });
    }
    infos.sort_by(|a, b| a.uid.cmp(&b.uid));
    infos
}

/// The calendar id in a Google CalDAV `ResourcePath`.
fn calendar_id_of(path: &str) -> Option<String> {
    let rest = path.split_once("/caldav/v2/")?.1;
    let id = rest.split('/').next().filter(|s| !s.is_empty())?;
    let decoded = glib::Uri::unescape_string(id, None)?;
    Some(decoded.to_lowercase())
}

/// The calendar a Google account keeps for itself: its primary calendar's id
/// is the account's address, and it sits under that account's own
/// collection: another account's calendar shared in is not it. A calendar
/// that is switched off or can't take an item is never it.
pub(crate) fn own_google_calendar<'a>(
    infos: &'a [CalendarInfo],
    account_address: &str,
) -> Option<&'a CalendarInfo> {
    infos.iter().find(|i| {
        i.writable
            && i.collection_backend.as_deref() == Some("google")
            && i.collection_identity
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(account_address))
            && i.calendar_id
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(account_address))
    })
}

/// [`calendar_infos_from`] the live registry. `None` when EDS is not there
/// to ask. Blocking: call it off the UI thread.
pub(crate) fn calendar_infos() -> Option<Vec<CalendarInfo>> {
    let registry = crate::contacts::registry_sources()?;
    let data: HashMap<String, String> = registry
        .into_iter()
        .map(|(_, uid, data)| (uid, data))
        .collect();
    Some(calendar_infos_from(&data))
}

/// [`calendar_infos`] for a caller that must tell "no Evolution Data Server
/// here" (Ok, empty) from "it is here but its registry didn't answer"
/// (Err): an invitation answer may only fall back to email in the first
/// case. Blocking: call it off the UI thread.
///
/// A corner left open: the registry's bus name is remembered only once it
/// has been found. If the bus fails to list names before that, in this
/// process's first look, and the service files can't be read (inside
/// Flatpak), EDS reads as absent and the answer goes by email. The bus
/// lists activatable names even when EDS isn't running, so this takes a
/// failing bus daemon at that very moment.
pub(crate) fn calendar_infos_checked() -> Result<Vec<CalendarInfo>, String> {
    if crate::contacts::sources_dest().is_none() {
        return Ok(Vec::new());
    }
    calendar_infos().ok_or_else(|| crate::i18n::i18n("the calendar list didn't answer"))
}

/// iCloud's Reminders as CalDAV still sees it: once reminders are upgraded
/// (iOS 13 and on) Apple serves them over no CalDAV at all, and leaves the
/// old list behind with a warning sign on its name and a note that says so.
/// EDS takes a task written there, but it never reaches Reminders.
fn upgraded_reminders(data: &str) -> bool {
    let host = keyfile_value(data, "Authentication", "Host").unwrap_or_default();
    let name = keyfile_value(data, "Data Source", "DisplayName").unwrap_or_default();
    host.ends_with("icloud.com") && name.contains('\u{26A0}')
}

/// The keyfile group that marks a source as a calendar or a task list.
fn section(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Event => "Calendar",
        ItemKind::Task => "Task List",
    }
}

/// The account a source belongs to.
struct Collection {
    uid: String,
    /// Its backend ("google", "webdav", ...).
    backend: Option<String>,
    /// The address it signs in with.
    identity: Option<String>,
    /// Its name in EDS.
    display: Option<String>,
    /// Who serves it ("iCloud", "Google"), where that is known.
    provider: Option<String>,
    /// Whether calendars are switched on for it (GOA's Calendar switch).
    enabled: bool,
}

impl Collection {
    /// What the account is called here: the name given to it in Settings →
    /// Contacts, else the nickname of the mail account with its address,
    /// else the address. An address more than one account signs in with
    /// (`shared`, given lowercase) can't say which mail account is meant,
    /// so the provider's name stands in for it.
    fn name(&self, names: &AccountNames, shared: impl Fn(&str) -> bool) -> String {
        let identity = self.identity.as_ref().map(|i| i.to_lowercase());
        let shared = identity.as_deref().is_some_and(shared);
        names
            .given
            .get(&self.uid)
            .or_else(|| {
                if shared {
                    self.provider.as_ref()
                } else {
                    identity.as_ref().and_then(|i| names.nicknames.get(i))
                }
            })
            .or(self.identity.as_ref())
            .or(self.display.as_ref())
            .cloned()
            .unwrap_or_else(|| self.uid.clone())
    }
}

/// The account collection above a source, walked up its parents.
fn collection(data: &str, registry: &HashMap<String, String>) -> Option<Collection> {
    let mut current = data;
    for _ in 0..4 {
        let parent = keyfile_value(current, "Data Source", "Parent")?;
        let parent_data = registry.get(&parent)?;
        if let Some(kf) = keyfile(parent_data).filter(|kf| kf.has_group("Collection")) {
            let on = |group: &str, key: &str| kf.boolean(group, key).ok() != Some(false);
            return Some(Collection {
                uid: parent,
                backend: keyfile_value(parent_data, "Collection", "BackendName"),
                identity: keyfile_value(parent_data, "Collection", "Identity"),
                display: keyfile_value(parent_data, "Data Source", "DisplayName"),
                provider: provider(parent_data),
                enabled: on("Data Source", "Enabled") && on("Collection", "CalendarEnabled"),
            });
        }
        current = parent_data;
    }
    None
}

/// The provider of an account collection, by its backend, or for a
/// WebDAV one by its server: GNOME connects to iCloud over WebDAV.
fn provider(data: &str) -> Option<String> {
    let url = |group: &str| keyfile_value(data, group, "CalendarUrl").unwrap_or_default();
    match keyfile_value(data, "Collection", "BackendName").as_deref() {
        Some("google") => Some("Google".into()),
        Some("microsoft365") => Some("Microsoft 365".into()),
        _ if [url("Collection"), url("GNOME Online Accounts")]
            .iter()
            .any(|u| u.contains("icloud.com")) =>
        {
            Some("iCloud".into())
        }
        _ => None,
    }
}

/// Write `item` to the calendar or task list `source_uid`. Blocking: call it
/// off the UI thread. The error is EDS's own, for the status bar.
pub(crate) fn create(source_uid: &str, item: &Item) -> Result<(), String> {
    let dest = crate::contacts::calendar_factory_dest()
        .ok_or_else(|| "Evolution Data Server is not available".to_string())?;
    let conn = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .map_err(|e| e.to_string())?;
    let open = match item.kind {
        ItemKind::Event => "OpenCalendar",
        ItemKind::Task => "OpenTaskList",
    };
    let reply = call(
        &conn,
        (&dest, FACTORY_PATH, FACTORY_IFACE),
        open,
        Some((source_uid,).to_variant()),
        30_000,
    )?;
    let (path, bus): (String, String) = reply
        .get()
        .ok_or_else(|| format!("unexpected reply to {open}: {}", reply.type_()))?;
    let calendar = (bus.as_str(), path.as_str(), CALENDAR_IFACE);
    // A remote calendar may go to its server for either of these.
    call(&conn, calendar, "Open", None, 60_000)?;
    let ics = ical::component(item, &ical::new_uid(), crate::datefmt::now());
    let created = call(
        &conn,
        calendar,
        "CreateObjects",
        Some((vec![ics], 0u32).to_variant()),
        60_000,
    );
    let _ = call(&conn, calendar, "Close", None, 5_000);
    created.map(|_| ())
}

/// One method call, bounded by `timeout_ms`: GIO's, as the source registry
/// is asked, so a stuck backend can't hold the thread forever.
pub(super) fn call(
    conn: &gio::DBusConnection,
    (dest, path, iface): (&str, &str, &str),
    method: &str,
    args: Option<glib::Variant>,
    timeout_ms: i32,
) -> Result<glib::Variant, String> {
    conn.call_sync(
        Some(dest),
        path,
        iface,
        method,
        args.as_ref(),
        None,
        gio::DBusCallFlags::NONE,
        timeout_ms,
        gio::Cancellable::NONE,
    )
    .map_err(|e| remote_message(&e.to_string()))
}

/// EDS's message without the D-Bus error name GIO puts in front of it.
pub(super) fn remote_message(text: &str) -> String {
    match text.strip_prefix("GDBus.Error:") {
        Some(rest) => rest.split_once(": ").map_or(rest, |(_, m)| m).to_string(),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> HashMap<String, String> {
        [
            (
                "system-calendar",
                "[Data Source]\nDisplayName=Personal\nEnabled=true\nParent=local-stub\n\
                 [Calendar]\nBackendName=local\n",
            ),
            (
                "local-stub",
                "[Data Source]\nDisplayName=On This Computer\nEnabled=true\n",
            ),
            (
                "birthdays",
                "[Data Source]\nDisplayName=Birthdays & Anniversaries\nParent=contacts-stub\n\
                 [Calendar]\nBackendName=contacts\n",
            ),
            (
                "icloud",
                "[Data Source]\nDisplayName=iCloud\nEnabled=true\n\
                 [Collection]\nBackendName=webdav\nIdentity=ada@icloud.com\nCalendarUrl=https://caldav.icloud.com/\n",
            ),
            (
                "work",
                "[Data Source]\nDisplayName=Work\nEnabled=true\nParent=icloud\n\
                 [Calendar]\nBackendName=caldav\n",
            ),
            (
                "home",
                "[Data Source]\nDisplayName=Home\nEnabled=true\nParent=icloud\n\
                 [Calendar]\nBackendName=caldav\n",
            ),
            (
                "reminders",
                "[Data Source]\nDisplayName=Reminders\nEnabled=true\nParent=icloud\n\
                 [Task List]\nBackendName=caldav\n",
            ),
            (
                "upgraded",
                "[Data Source]\nDisplayName=Reminders \u{26A0}\u{FE0F}\nEnabled=true\nParent=icloud\n\
                 [Authentication]\nHost=p23-caldav.icloud.com\n\
                 [Task List]\nBackendName=caldav\n",
            ),
            (
                "off",
                "[Data Source]\nDisplayName=Old\nEnabled=false\nParent=icloud\n\
                 [Calendar]\nBackendName=caldav\n",
            ),
            (
                "google",
                "[Data Source]\nDisplayName=Google\nEnabled=true\n\
                 [Collection]\nBackendName=google\nIdentity=ada@gmail.com\nCalendarEnabled=false\n",
            ),
            (
                "gcal",
                "[Data Source]\nDisplayName=ada@gmail.com\nEnabled=true\nParent=google\n\
                 [Calendar]\nBackendName=caldav\n",
            ),
            (
                "holidays",
                "[Data Source]\nDisplayName=Holidays\nEnabled=true\n\
                 [Calendar]\nBackendName=webcal\n",
            ),
        ]
        .into_iter()
        .map(|(uid, data)| (uid.to_string(), data.to_string()))
        .collect()
    }

    fn google_registry() -> HashMap<String, String> {
        let child = |name: &str, parent: &str, id: &str| {
            format!(
                "[Data Source]\nDisplayName={name}\nEnabled=true\nParent={parent}\n\
                 [Calendar]\nBackendName=caldav\n\
                 [WebDAV Backend]\nResourcePath=/caldav/v2/{id}/events/\n"
            )
        };
        [
            (
                "g-ada",
                "[Data Source]\nDisplayName=Ada\n[Collection]\nBackendName=google\nIdentity=Ada@Example.com\n".to_string(),
            ),
            (
                "g-bob",
                "[Data Source]\nDisplayName=Bob\n[Collection]\nBackendName=google\nIdentity=bob@example.org\n".to_string(),
            ),
            ("ada-main", child("Ada", "g-ada", "ada%40example.com")),
            ("ada-team", child("Team", "g-ada", "team%40group.calendar.example")),
            ("ada-bob", child("Bob", "g-ada", "bob%40example.org")),
            ("bob-main", child("Bob", "g-bob", "bob%40example.org")),
        ]
        .into_iter()
        .map(|(u, d)| (u.to_string(), d))
        .collect()
    }

    fn info<'a>(infos: &'a [CalendarInfo], uid: &str) -> &'a CalendarInfo {
        infos.iter().find(|i| i.uid == uid).unwrap()
    }

    #[test]
    fn google_child_maps_to_collection_identity() {
        let infos = calendar_infos_from(&google_registry());
        let main = info(&infos, "ada-main");
        assert_eq!(main.collection_backend.as_deref(), Some("google"));
        assert_eq!(main.collection_identity.as_deref(), Some("Ada@Example.com"));
        assert!(main.writable);
    }

    #[test]
    fn calendar_id_decoded_from_resource_path() {
        let infos = calendar_infos_from(&google_registry());
        assert_eq!(
            info(&infos, "ada-main").calendar_id.as_deref(),
            Some("ada@example.com")
        );
        assert_eq!(
            info(&infos, "ada-team").calendar_id.as_deref(),
            Some("team@group.calendar.example")
        );
    }

    #[test]
    fn shared_calendar_is_not_own() {
        let infos = calendar_infos_from(&google_registry());
        assert!(own_google_calendar(&infos, "carol@example.com").is_none());
        assert_ne!(
            own_google_calendar(&infos, "ada@example.com").unwrap().uid,
            "ada-team"
        );
    }

    #[test]
    fn two_accounts_same_uid_pick_own_calendar() {
        // Bob's calendar is also shared into Ada's account.
        let infos = calendar_infos_from(&google_registry());
        assert_eq!(
            own_google_calendar(&infos, "BOB@example.org").unwrap().uid,
            "bob-main"
        );
        assert_eq!(
            own_google_calendar(&infos, "Ada@example.com").unwrap().uid,
            "ada-main"
        );
    }

    #[test]
    fn non_google_collection_is_none() {
        let mut registry = registry();
        registry.insert(
            "ics-work".into(),
            "[Data Source]\nParent=icloud\n[Calendar]\nBackendName=caldav\n\
             [WebDAV Backend]\nResourcePath=/caldav/v2/ada%40icloud.com/events/\n"
                .into(),
        );
        let infos = calendar_infos_from(&registry);
        assert_eq!(
            info(&infos, "ics-work").calendar_id.as_deref(),
            Some("ada@icloud.com")
        );
        assert!(own_google_calendar(&infos, "ada@icloud.com").is_none());
        assert!(!info(&infos, "holidays").writable);
    }

    fn with(uid: &str, replace: &[(&str, &str)]) -> Vec<CalendarInfo> {
        let mut registry = google_registry();
        for (from, to) in replace {
            let data = registry[uid].replace(from, to);
            registry.insert(uid.to_string(), data);
        }
        calendar_infos_from(&registry)
    }

    #[test]
    fn a_disabled_calendar_is_never_own() {
        let infos = with("ada-main", &[("Enabled=true", "Enabled=false")]);
        assert!(own_google_calendar(&infos, "ada@example.com").is_none());
    }

    #[test]
    fn a_disabled_collection_is_never_own() {
        let infos = with(
            "g-ada",
            &[("[Collection]", "[Data Source]\nEnabled=false\n[Collection]")],
        );
        assert!(own_google_calendar(&infos, "ada@example.com").is_none());
    }

    #[test]
    fn a_collection_with_calendars_off_is_never_own() {
        let infos = with(
            "g-ada",
            &[("Identity=", "CalendarEnabled=false\nIdentity=")],
        );
        assert!(own_google_calendar(&infos, "ada@example.com").is_none());
    }

    fn names_with(kind: ItemKind, names: &AccountNames) -> Vec<String> {
        sources_from(kind, &registry(), names)
            .into_iter()
            .map(|s| s.name)
            .collect()
    }

    fn names(kind: ItemKind) -> Vec<String> {
        names_with(kind, &AccountNames::default())
    }

    #[test]
    fn writable_calendars_come_local_first_with_their_account() {
        // Not the birthdays, a subscription, a disabled calendar, nor an
        // account with its calendars switched off.
        assert_eq!(
            names(ItemKind::Event),
            ["Personal", "ada@icloud.com · Home", "ada@icloud.com · Work"]
        );
    }

    #[test]
    fn task_lists_are_their_own_sources() {
        // Not the list iCloud left behind when its reminders were upgraded.
        assert_eq!(names(ItemKind::Task), ["ada@icloud.com · Reminders"]);
    }

    #[test]
    fn accounts_go_by_the_names_given_here() {
        let mut names = AccountNames::default();
        names
            .nicknames
            .insert("ada@icloud.com".into(), "Personal mail".into());
        assert_eq!(
            names_with(ItemKind::Task, &names),
            ["Personal mail · Reminders"]
        );
        // The name given in Settings → Contacts comes first.
        names.given.insert("icloud".into(), "iCloud".into());
        assert_eq!(names_with(ItemKind::Task, &names), ["iCloud · Reminders"]);
    }

    #[test]
    fn a_shared_address_keeps_its_nickname_to_itself() {
        let mut registry = registry();
        registry.insert(
            "m365".into(),
            "[Data Source]\nDisplayName=Microsoft 365\nEnabled=true\n\
             [Collection]\nBackendName=microsoft365\nIdentity=Ada@iCloud.com\n"
                .into(),
        );
        registry.insert(
            "m365-tasks".into(),
            "[Data Source]\nDisplayName=Tasks\nEnabled=true\nParent=m365\n\
             [Task List]\nBackendName=microsoft365\n"
                .into(),
        );
        let mut names = AccountNames::default();
        names
            .nicknames
            .insert("ada@icloud.com".into(), "Mail".into());
        let listed: Vec<String> = sources_from(ItemKind::Task, &registry, &names)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(listed, ["iCloud · Reminders", "Microsoft 365 · Tasks"]);
    }

    #[test]
    fn the_dbus_error_name_is_dropped() {
        assert_eq!(
            remote_message(
                "GDBus.Error:org.gnome.evolution.dataserver.Calendar.PermissionDenied: \
                 Cannot create calendar object: Permission denied"
            ),
            "Cannot create calendar object: Permission denied"
        );
        assert_eq!(remote_message("Timeout was reached"), "Timeout was reached");
    }

    /// Writes an event and a task to a real EDS and reads them back. Only
    /// in a sealed rig whose bus can start nothing but EDS, with its own
    /// HOME and XDG dirs (`HYLKI_CAL_RIG=1`): never on a real session.
    #[test]
    #[ignore]
    fn live_rig_write() {
        if std::env::var("HYLKI_CAL_RIG").is_err() {
            return;
        }
        let read_back = |kind: ItemKind, uid: &str| -> Vec<String> {
            let dest = crate::contacts::calendar_factory_dest().unwrap();
            let conn = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).unwrap();
            let open = match kind {
                ItemKind::Event => "OpenCalendar",
                ItemKind::Task => "OpenTaskList",
            };
            let r = call(
                &conn,
                (&dest, FACTORY_PATH, FACTORY_IFACE),
                open,
                Some((uid,).to_variant()),
                30_000,
            )
            .unwrap();
            let (path, bus): (String, String) = r.get().unwrap();
            let cal = (bus.as_str(), path.as_str(), CALENDAR_IFACE);
            call(&conn, cal, "Open", None, 30_000).unwrap();
            let r = call(
                &conn,
                cal,
                "GetObjectList",
                Some(("#t",).to_variant()),
                30_000,
            )
            .unwrap();
            let (objects,): (Vec<String>,) = r.get().unwrap();
            objects
        };
        let calendars = sources(ItemKind::Event, AccountNames::default()).expect("EDS answers");
        eprintln!("calendars: {calendars:?}");
        let personal = calendars.first().expect("a calendar");
        let event = Item {
            kind: ItemKind::Event,
            summary: "Rig lunch, with notes".into(),
            notes: "From: Ada\nDate: today\n\nBring the slides".into(),
            when: super::super::When::Timed {
                start: 1_793_606_400,
                end: 1_793_610_000,
            },
            alarms: vec![15, 24 * 60],
            location: None,
        };
        create(&personal.uid, &event).expect("event written");
        let events = read_back(ItemKind::Event, &personal.uid);
        eprintln!("{events:#?}");
        assert!(events
            .iter()
            .any(|e| e.contains("SUMMARY:Rig lunch\\, with notes")
                && e.contains("20261102T080000Z")
                && e.contains("Bring the slides")
                && e.contains("BEGIN:VALARM")
                && e.contains("-PT15M")
                && e.contains("-P1D")));

        let lists = sources(ItemKind::Task, AccountNames::default()).expect("EDS answers");
        eprintln!("task lists: {lists:?}");
        let list = lists.first().expect("a task list");
        let task = Item {
            kind: ItemKind::Task,
            summary: "Pay the invoice".into(),
            notes: String::new(),
            when: super::super::When::Due(chrono::NaiveDate::from_ymd_opt(2026, 11, 5)),
            alarms: Vec::new(),
            location: None,
        };
        create(&list.uid, &task).expect("task written");
        let tasks = read_back(ItemKind::Task, &list.uid);
        eprintln!("{tasks:#?}");
        assert!(tasks.iter().any(
            |t| t.contains("SUMMARY:Pay the invoice") && t.contains("DUE;VALUE=DATE:20261105")
        ));
    }
}
