//! Every secret Hylki keeps, in the system keyring (Secret Service), and
//! the one thread all keyring calls run on.

use super::accounts::AccountConfig;

/// Service name used for keyring entries; an account's are keyed by its id
/// (see [`SecretOwner`]).
pub(super) const KEYRING_SERVICE: &str = "io.github.mtharpe.Hylki";

// Every keyring call runs on one thread, in the order it was made. A Secret
// Service provider may wait on its user before it answers (a security key
// that wants a tap, #466), and nothing bounds that wait, so the main thread
// must never make the call itself: it queues it here with [`keyring_later`]
// or [`keyring_then`]. Other threads still call the functions below and wait
// for their turn. One thread keeps the order: a password saved and then read
// back, or read and then replaced, is never overtaken.

type KeyringJob = Box<dyn FnOnce() + Send>;

/// Jobs queued with [`keyring_later`] and not yet done.
static KEYRING_QUEUED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

thread_local! {
    static ON_KEYRING_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn keyring_thread() -> Option<&'static std::sync::mpsc::Sender<KeyringJob>> {
    static THREAD: std::sync::OnceLock<Option<std::sync::mpsc::Sender<KeyringJob>>> =
        std::sync::OnceLock::new();
    THREAD
        .get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<KeyringJob>();
            std::thread::Builder::new()
                .name("hylki-keyring".into())
                .spawn(move || {
                    ON_KEYRING_THREAD.with(|on| on.set(true));
                    for job in rx {
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
                            tracing::error!("a keyring call panicked");
                        }
                    }
                })
                .map_err(|e| tracing::error!("could not start the keyring thread: {e}"))
                .ok()
                .map(|_| tx)
        })
        .as_ref()
}

/// Queue `job` for the keyring thread and return at once.
pub(crate) fn keyring_later(job: impl FnOnce() + Send + 'static) {
    use std::sync::atomic::Ordering;
    // Counted down even when the job panics.
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            KEYRING_QUEUED.fetch_sub(1, Ordering::SeqCst);
        }
    }
    KEYRING_QUEUED.fetch_add(1, Ordering::SeqCst);
    let job: KeyringJob = Box::new(move || {
        let _done = Done;
        job();
    });
    match keyring_thread() {
        Some(thread) => {
            if let Err(std::sync::mpsc::SendError(job)) = thread.send(job) {
                std::thread::spawn(job);
            }
        }
        None => {
            std::thread::spawn(job);
        }
    }
}

/// Wait, up to `limit`, for the jobs queued with [`keyring_later`] to be
/// done; whether they were. Called on the way out: a password saved just
/// before quitting would otherwise go with the process.
pub(crate) fn keyring_drain(limit: std::time::Duration) -> bool {
    let started = std::time::Instant::now();
    while KEYRING_QUEUED.load(std::sync::atomic::Ordering::SeqCst) > 0 {
        if started.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    true
}

/// Run `job` on the keyring thread and hand its answer to `done` on the main
/// loop. Called from the main thread.
pub(crate) fn keyring_then<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + 'static,
) {
    let (tx, rx) = futures::channel::oneshot::channel();
    keyring_later(move || {
        let _ = tx.send(job());
    });
    gtk::glib::spawn_future_local(async move {
        if let Ok(answer) = rx.await {
            done(answer);
        }
    });
}

/// Run `f` on the keyring thread and wait for it.
pub(super) fn on_keyring_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    if ON_KEYRING_THREAD.with(|on| on.get()) {
        return f();
    }
    if gtk::glib::MainContext::default().is_owner() {
        tracing::warn!(
            "keyring call on the main thread: the window waits until the keyring answers\n{}",
            std::backtrace::Backtrace::force_capture()
        );
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let job: KeyringJob = Box::new(move || {
        let _ = tx.send(std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)));
    });
    match keyring_thread() {
        Some(thread) => {
            if let Err(std::sync::mpsc::SendError(job)) = thread.send(job) {
                job();
            }
        }
        None => job(),
    }
    match rx.recv() {
        Ok(Ok(answer)) => answer,
        Ok(Err(panic)) => std::panic::resume_unwind(panic),
        Err(_) => unreachable!("the keyring job always answers"),
    }
}

fn keyring_entry(key: &str) -> keyring::Result<keyring::Entry> {
    keyring::Entry::new(KEYRING_SERVICE, key)
}

fn set_secret(key: &str, secret: &str) -> keyring::Result<()> {
    let (key, secret) = (key.to_owned(), secret.to_owned());
    on_keyring_thread(move || keyring_entry(&key)?.set_password(&secret))
}

fn delete_secret(key: &str) -> keyring::Result<()> {
    let key = key.to_owned();
    on_keyring_thread(move || keyring_entry(&key)?.delete_credential())
}

/// Which keyring entries belong to one account: by its stable id (#69),
/// with the address-keyed names of before as where they are carried over
/// from. An account with no id yet (a config read outside the app, before
/// the app first gave it one) has only the old names.
#[derive(Debug, Clone)]
pub(crate) struct SecretOwner {
    id: String,
    email: String,
}

impl SecretOwner {
    pub(crate) fn of(account: &AccountConfig) -> SecretOwner {
        SecretOwner {
            id: account.id.trim().to_string(),
            email: account.email.clone(),
        }
    }

    /// The key an entry is kept under now, and the one it was kept under
    /// before ids, the same when the account has no id.
    fn keys(&self, kind: SecretKind) -> (String, String) {
        let legacy = kind.key(&self.email);
        if self.id.is_empty() {
            return (legacy.clone(), legacy);
        }
        let current = match kind {
            // An address is never `account:…`, so the password's new name
            // meets no entry of before.
            SecretKind::Password => format!("account:{}", self.id),
            _ => kind.key(&self.id),
        };
        (current, legacy)
    }
}

/// One of an account's keyring entries.
#[derive(Debug, Clone, Copy, PartialEq)]
enum SecretKind {
    Password,
    Smtp,
    OAuth,
}

impl SecretKind {
    const ALL: [SecretKind; 3] = [SecretKind::Password, SecretKind::Smtp, SecretKind::OAuth];

    /// The entry's name for an account known by `owner` (an address before
    /// #69, the id since).
    fn key(self, owner: &str) -> String {
        match self {
            SecretKind::Password => owner.to_string(),
            SecretKind::Smtp => smtp_key(owner),
            SecretKind::OAuth => oauth_key(owner),
        }
    }
}

/// Keyring key for an account's separate SMTP password.
pub(super) fn smtp_key(owner: &str) -> String {
    format!("smtp:{owner}")
}

/// Keyring key for an alias's own SMTP password (#34). The alias address is
/// lowercased so lookups can't miss on letter case.
pub(super) fn alias_smtp_key(owner: &str, alias_addr: &str) -> String {
    format!("smtp-alias:{owner}:{}", alias_addr.to_lowercase())
}

/// Keyring key for a natively-added OAuth account's refresh token.
pub(super) fn oauth_key(owner: &str) -> String {
    format!("oauth:{owner}")
}

/// The current and the before-#69 names of an alias's SMTP password.
fn alias_keys(owner: &SecretOwner, alias_addr: &str) -> (String, String) {
    let legacy = alias_smtp_key(&owner.email, alias_addr);
    if owner.id.is_empty() {
        return (legacy.clone(), legacy);
    }
    (alias_smtp_key(&owner.id, alias_addr), legacy)
}

/// Keyring key for the mail cache's encryption key (`cache::at_rest`). No
/// address can be this, so it never meets an account's password.
const CACHE_KEY: &str = "cache-key";

/// Run `f` on the keyring thread and wait up to `limit` for it. The cache
/// key is read before the window exists, so a keyring that never answers
/// must not leave the app invisible: past `limit` the read counts as
/// failed, and the user is asked what to do.
fn on_keyring_thread_within<T: Send + 'static>(
    limit: std::time::Duration,
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    keyring_later(move || {
        let _ = tx.send(f());
    });
    match rx.recv_timeout(limit) {
        Ok(answer) => answer,
        Err(_) => Err(format!(
            "the keyring did not answer within {} seconds",
            limit.as_secs()
        )),
    }
}

/// The mail cache's key, `Ok(None)` when there is none, `Err` when the
/// keyring is locked or did not answer within `limit`. When this service
/// has none, an earlier app ID's is carried over (#111): the cache it
/// encrypted was copied across with the rest of its data. Vireo and Veem
/// never encrypted theirs, so they have none to find.
pub(crate) fn read_cache_key(limit: std::time::Duration) -> Result<Option<String>, String> {
    on_keyring_thread_within(limit, || {
        match keyring_entry(CACHE_KEY).and_then(|e| e.get_password()) {
            Ok(key) => Ok(Some(key)),
            Err(keyring::Error::NoEntry) => Ok(load_legacy_key(CACHE_KEY)),
            Err(e) => Err(e.to_string()),
        }
    })
}

pub(crate) fn store_cache_key(key: &str, limit: std::time::Duration) -> Result<(), String> {
    let key = key.to_owned();
    on_keyring_thread_within(limit, move || {
        set_secret(CACHE_KEY, &key).map_err(|e| e.to_string())
    })
}

pub(crate) fn store_oauth_refresh(account: &AccountConfig, token: &str) -> keyring::Result<()> {
    set_secret(&SecretOwner::of(account).keys(SecretKind::OAuth).0, token)
}

pub(crate) fn load_oauth_refresh(account: &AccountConfig) -> Option<String> {
    load_owned(SecretOwner::of(account).keys(SecretKind::OAuth))
}

pub(crate) fn store_password(account: &AccountConfig, password: &str) -> keyring::Result<()> {
    set_secret(&SecretOwner::of(account).keys(SecretKind::Password).0, password)
}

/// Cloud attachments (#144): an account's app password, by `CloudAccount::key`.
/// The LDAP directories keep theirs through the same three functions, under
/// `ldap:<source uid>` (see `crate::contacts::directory`).
pub(crate) fn store_cloud_password(key: &str, password: &str) -> keyring::Result<()> {
    set_secret(key, password)
}

pub(crate) fn load_cloud_password(key: &str) -> Option<String> {
    load_key(key)
}

pub(crate) fn delete_cloud_password(key: &str) {
    let _ = delete_secret(key);
}

/// A keyring item in the shape Evolution Data Server keeps its own
/// passwords in, found by the source's UID, so EDS signs in to a source
/// Hylki set up without asking anyone, also while Hylki is not running
/// (#408).
fn eds_entry(uid: &str, label: &str) -> keyring::Result<keyring::Entry> {
    // Hylki's own attributes stay, as the keyring crate finds its items by
    // them; EDS finds the item by the source UID alone.
    let mut cred = keyring::secret_service::SsCredential::new_with_target(
        None,
        KEYRING_SERVICE,
        &format!("eds:{uid}"),
    )?;
    cred.attributes.extend([
        (
            "xdg:schema".to_string(),
            "org.gnome.Evolution.Data.Source".to_string(),
        ),
        ("e-source-uid".to_string(), uid.to_string()),
        (
            "eds-origin".to_string(),
            "evolution-data-server".to_string(),
        ),
    ]);
    cred.label = format!("Evolution Data Source \"{label}\"");
    Ok(keyring::Entry::new_with_credential(Box::new(cred)))
}

/// Store the password EDS signs in to the source `uid` with; `label` names
/// the source in the keyring's own app.
pub(crate) fn store_eds_password(uid: &str, label: &str, password: &str) -> keyring::Result<()> {
    let (uid, label, password) = (uid.to_owned(), label.to_owned(), password.to_owned());
    on_keyring_thread(move || eds_entry(&uid, &label)?.set_password(&password))
}

/// Whether the keyring holds EDS's password for the source `uid`.
pub(crate) fn has_eds_password(uid: &str) -> bool {
    let uid = uid.to_owned();
    on_keyring_thread(move || eds_entry(&uid, "").and_then(|e| e.get_password()).is_ok())
}

pub(crate) fn delete_eds_password(uid: &str) {
    let uid = uid.to_owned();
    let _ = on_keyring_thread(move || eds_entry(&uid, "")?.delete_credential());
}

pub(crate) fn load_password(account: &AccountConfig) -> Option<String> {
    load_owned(SecretOwner::of(account).keys(SecretKind::Password))
}

pub(crate) fn store_smtp_password(account: &AccountConfig, password: &str) -> keyring::Result<()> {
    set_secret(&SecretOwner::of(account).keys(SecretKind::Smtp).0, password)
}

pub(crate) fn load_smtp_password(account: &AccountConfig) -> Option<String> {
    load_owned(SecretOwner::of(account).keys(SecretKind::Smtp))
}

pub(super) fn store_alias_smtp_password(
    account: &AccountConfig,
    alias_addr: &str,
    password: &str,
) -> keyring::Result<()> {
    set_secret(&alias_keys(&SecretOwner::of(account), alias_addr).0, password)
}

pub(crate) fn load_alias_smtp_password(account: &AccountConfig, alias_addr: &str) -> Option<String> {
    load_owned(alias_keys(&SecretOwner::of(account), alias_addr))
}

/// Drop an alias's own SMTP password: the account's entry for it, and the
/// one of before #69 when no account in `config` other than this one is on
/// its address any more (see [`legacy_shared`]).
pub(crate) fn delete_alias_smtp_password(
    account: &AccountConfig,
    alias_addr: &str,
    config: &[AccountConfig],
) {
    let owner = SecretOwner::of(account);
    let (current, legacy) = alias_keys(&owner, alias_addr);
    delete_key(&current);
    if !legacy_shared(account, config) {
        delete_key(&legacy);
    }
}

/// Drop every keyring entry an account owns: its password(s), OAuth token, and
/// each alias's own SMTP password. `config` is every account that stays: the
/// address-keyed entries of before #69 are kept while another account is on
/// the same address, as they were that account's too (#55).
pub(crate) fn delete_account_secrets(account: &AccountConfig, config: &[AccountConfig]) {
    let owner = SecretOwner::of(account);
    let shared = legacy_shared(account, config);
    for kind in SecretKind::ALL {
        let (current, legacy) = owner.keys(kind);
        delete_key(&current);
        if !shared {
            delete_key(&legacy);
        }
    }
    for alias in &account.aliases {
        let (current, legacy) = alias_keys(&owner, &alias.address());
        delete_key(&current);
        if !shared {
            delete_key(&legacy);
        }
    }
}

/// An account's address changed: the entries of before #69, keyed by the old
/// address, are carried over to its id first, then go unless another account
/// in `config` is still on that address. An entry goes only once its copy is
/// read back from the keyring (see [`retire_legacy`]). Nothing of an account
/// with no id.
pub(crate) fn forget_old_address(old: &AccountConfig, config: &[AccountConfig]) {
    let owner = SecretOwner::of(old);
    if owner.id.is_empty() || legacy_shared(old, config) {
        return;
    }
    let mut pairs: Vec<(String, String)> =
        SecretKind::ALL.iter().map(|k| owner.keys(*k)).collect();
    pairs.extend(old.aliases.iter().map(|a| alias_keys(&owner, &a.address())));
    on_keyring_thread(move || retire_legacy(&KeyringStore, &pairs));
}

/// Where secrets are kept: the keyring, or in tests a stand-in that can be
/// made to fail. Called on the keyring thread.
trait SecretStore {
    fn get(&self, key: &str) -> Result<Option<String>, String>;
    /// [`Self::get`] for a name of before #69, which may still be only under
    /// an earlier app's service.
    fn get_legacy(&self, key: &str) -> Result<Option<String>, String> {
        self.get(key)
    }
    /// The secret under `key` in an earlier app's service only (this app
    /// under its old ID, #111), read and left where it is.
    fn get_earlier_app(&self, _key: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn set(&self, key: &str, secret: &str) -> Result<(), String>;
    fn delete(&self, key: &str) -> Result<(), String>;
}

/// The system keyring, under Hylki's service.
struct KeyringStore;

impl SecretStore for KeyringStore {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        match keyring_entry(key).and_then(|e| e.get_password()) {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn get_legacy(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self.get(key)?.or_else(|| load_legacy_key(key)))
    }

    fn get_earlier_app(&self, key: &str) -> Result<Option<String>, String> {
        Ok(find_in_predecessors(key).map(|(secret, _)| secret))
    }

    fn set(&self, key: &str, secret: &str) -> Result<(), String> {
        keyring_entry(key)
            .and_then(|e| e.set_password(secret))
            .map_err(|e| e.to_string())
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        match keyring_entry(key).and_then(|e| e.delete_credential()) {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// What [`carry_over`] found.
#[derive(Debug, PartialEq)]
enum Carried {
    /// The secret is under its current name, whether it was already or has
    /// just been copied there and read back.
    Current(String),
    /// Read from the name of before #69 only: copying it under the current
    /// name failed, so that one is still the only copy.
    LegacyOnly(String),
    /// Under neither name.
    Nowhere,
}

/// The secret under `current`, else the one an earlier app ID keeps under
/// `current` (#111), else the one under `legacy`, copied to `current`. The
/// copy counts only once it reads back: a write that failed, or that the
/// keyring said it made and did not keep, leaves the old entry the only
/// copy. A keyring that cannot be read is an error.
fn carry_over(
    store: &impl SecretStore,
    current: &str,
    legacy: &str,
) -> Result<Carried, String> {
    if let Some(secret) = store.get(current)? {
        return Ok(Carried::Current(secret));
    }
    // This app under its old ID kept the entry by the same, current name
    // (it was named by account id already), in its own service.
    let (secret, legacy) = match store.get_earlier_app(current)? {
        Some(secret) => (secret, "the earlier app ID's service"),
        None => match store.get_legacy(legacy)? {
            Some(secret) => (secret, legacy),
            None => return Ok(Carried::Nowhere),
        },
    };
    if let Err(e) = store.set(current, &secret) {
        tracing::warn!("could not carry keyring entry from {legacy} over to {current}: {e}");
        return Ok(Carried::LegacyOnly(secret));
    }
    match store.get(current) {
        Ok(Some(back)) if back == secret => {
            tracing::info!("keyring entry from {legacy} carried over to {current}");
            Ok(Carried::Current(secret))
        }
        other => {
            tracing::warn!(
                "keyring entry from {legacy} did not stay under {current}: {}",
                read_back_problem(&other)
            );
            Ok(Carried::LegacyOnly(secret))
        }
    }
}

/// What went wrong reading a copied secret back, for the log: never the
/// secret itself, whatever came back (review B5 on PR #53).
fn read_back_problem(read: &Result<Option<String>, String>) -> String {
    match read {
        Ok(Some(_)) => "a different value came back".into(),
        Ok(None) => "nothing came back".into(),
        Err(e) => format!("could not read it back: {e}"),
    }
}

/// Carry each `(current, legacy)` pair over, and drop the legacy entry
/// where its secret is now under the current name. One left as the only
/// copy, or a keyring that could not be read, keeps it.
fn retire_legacy(store: &impl SecretStore, pairs: &[(String, String)]) {
    for (current, legacy) in pairs {
        match carry_over(store, current, legacy) {
            Ok(Carried::Current(_)) => {
                if let Err(e) = store.delete(legacy) {
                    tracing::warn!("could not delete keyring entry {legacy}: {e}");
                }
            }
            Ok(Carried::Nowhere) => {}
            Ok(Carried::LegacyOnly(_)) => {
                tracing::warn!("keeping keyring entry {legacy}: it is the only copy")
            }
            Err(e) => tracing::warn!("keeping keyring entry {legacy}: could not read the keyring: {e}"),
        }
    }
}

/// Whether an account in `config`, other than `account` itself, is on
/// `account`'s address, and so shares its entries of before #69.
fn legacy_shared(account: &AccountConfig, config: &[AccountConfig]) -> bool {
    config.iter().any(|c| {
        (account.id.is_empty() || c.id != account.id)
            && c.email.eq_ignore_ascii_case(&account.email)
            && !std::ptr::eq(c, account)
    })
}

/// [`load_key`] for an entry with a current and an earlier name.
fn load_owned((current, legacy): (String, String)) -> Option<String> {
    read_owned(&current, &legacy).unwrap_or_else(|e| {
        tracing::warn!("could not read keyring entry for {current}: {e}");
        None
    })
}

/// Read the entry under `current`, carrying it over from `legacy` (the name
/// of before #69, and from there an earlier app's) when it is only there.
/// The legacy entry stays: an older Hylki still reads it (#69).
fn read_owned(current: &str, legacy: &str) -> Result<Option<String>, String> {
    if current == legacy {
        return read_key(current);
    }
    let (current, legacy) = (current.to_owned(), legacy.to_owned());
    on_keyring_thread(move || {
        Ok(match carry_over(&KeyringStore, &current, &legacy)? {
            Carried::Current(secret) | Carried::LegacyOnly(secret) => Some(secret),
            Carried::Nowhere => None,
        })
    })
}

fn load_key(key: &str) -> Option<String> {
    read_key(key).unwrap_or_else(|e| {
        tracing::warn!("could not read keyring entry for {key}: {e}");
        None
    })
}

/// Read a keyring entry, telling one that is not there (`Ok(None)`) apart
/// from a keyring that did not answer (`Err`). At login the keyring can be
/// locked or still starting, and taking that for "no password" signed the
/// account in with an empty one until Hylki restarted (#375).
fn read_key(key: &str) -> Result<Option<String>, String> {
    let key = key.to_owned();
    on_keyring_thread(
        move || match keyring_entry(&key).and_then(|e| e.get_password()) {
            Ok(password) => Ok(Some(password)),
            Err(keyring::Error::NoEntry) => Ok(load_legacy_key(&key)),
            Err(e) => Err(e.to_string()),
        },
    )
}

/// [`load_password`], with a keyring that could not be read as an error.
pub(crate) fn read_password(account: &AccountConfig) -> Result<Option<String>, String> {
    let (current, legacy) = SecretOwner::of(account).keys(SecretKind::Password);
    read_owned(&current, &legacy)
}

/// [`load_smtp_password`], with a keyring that could not be read as an error.
pub(crate) fn read_smtp_password(account: &AccountConfig) -> Result<Option<String>, String> {
    let (current, legacy) = SecretOwner::of(account).keys(SecretKind::Smtp);
    read_owned(&current, &legacy)
}

/// The entry an earlier name's install keeps under `key` in its own
/// service (this app as co.hyprlab.Hylki, then Vireo, then Veem: see
/// `legacy::PREDECESSORS`), and whose it is. Only read: the old app may
/// still be installed and using it.
fn find_in_predecessors(
    key: &str,
) -> Option<(String, &'static crate::desktop::legacy::Predecessor)> {
    for pred in crate::desktop::legacy::PREDECESSORS {
        let Ok(old) = keyring::Entry::new(pred.keyring_service, key) else {
            continue;
        };
        let Ok(password) = old.get_password() else {
            continue;
        };
        if password.is_empty() {
            continue;
        }
        return Some((password, pred));
    }
    None
}

/// Fall back to an entry stored under an earlier name's service, copying
/// it to the current service so accounts added there keep working. The old
/// entry is left as it is.
fn load_legacy_key(key: &str) -> Option<String> {
    let (password, pred) = find_in_predecessors(key)?;
    match keyring_entry(key).and_then(|new| new.set_password(&password)) {
        Ok(()) => tracing::info!("keyring entry for {key} carried over from {}", pred.name),
        Err(e) => tracing::warn!("could not carry the keyring entry for {key} over: {e}"),
    }
    Some(password)
}

/// Drop the entries of before #69 an address has, for an account no longer
/// in the config to say more.
pub(crate) fn delete_password(email: &str) {
    for kind in SecretKind::ALL {
        delete_key(&kind.key(email));
    }
}

fn delete_key(key: &str) {
    match delete_secret(key) {
        Ok(()) | Err(keyring::Error::NoEntry) => {}
        Err(e) => tracing::warn!("could not delete keyring entry for {key}: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(id: &str, email: &str) -> AccountConfig {
        AccountConfig {
            id: id.into(),
            email: email.into(),
            ..super::super::accounts::blank_account()
        }
    }

    /// #69: an account's entries are named by its id, and carried over from
    /// the names by address they had before; an account with no id yet has
    /// only those.
    #[test]
    fn entries_are_named_by_the_account_id() {
        let a = SecretOwner::of(&account("u1", "a@x"));
        assert_eq!(
            a.keys(SecretKind::Password),
            ("account:u1".into(), "a@x".into())
        );
        assert_eq!(
            a.keys(SecretKind::Smtp),
            ("smtp:u1".into(), "smtp:a@x".into())
        );
        assert_eq!(
            a.keys(SecretKind::OAuth),
            ("oauth:u1".into(), "oauth:a@x".into())
        );
        assert_eq!(
            alias_keys(&a, "Al@X"),
            ("smtp-alias:u1:al@x".into(), "smtp-alias:a@x:al@x".into())
        );
        let old = SecretOwner::of(&account("", "a@x"));
        assert_eq!(old.keys(SecretKind::Password), ("a@x".into(), "a@x".into()));
        assert_eq!(
            alias_keys(&old, "al@x"),
            ("smtp-alias:a@x:al@x".into(), "smtp-alias:a@x:al@x".into())
        );
    }

    /// #55: two accounts on one address have entries of their own, apart
    /// from each other's and from the shared one of before.
    #[test]
    fn two_accounts_on_one_address_have_their_own_entries() {
        let (imap, jmap) = (account("u1", "s@x"), account("u2", "s@x"));
        for kind in SecretKind::ALL {
            let (a, legacy_a) = SecretOwner::of(&imap).keys(kind);
            let (b, legacy_b) = SecretOwner::of(&jmap).keys(kind);
            assert_ne!(a, b);
            assert_eq!(legacy_a, legacy_b);
            assert_ne!(a, legacy_a);
        }
    }

    /// A keyring stand-in: a map, with names whose writes fail, and a
    /// switch that makes writes look made but keeps nothing.
    #[derive(Default)]
    struct FakeStore {
        entries: std::cell::RefCell<std::collections::HashMap<String, String>>,
        /// Entries under an earlier app ID's service (#111).
        earlier: std::collections::HashMap<String, String>,
        failing_writes: std::collections::HashSet<String>,
        forgetful: bool,
        locked: bool,
    }

    impl FakeStore {
        fn with(entries: &[(&str, &str)]) -> FakeStore {
            let store = FakeStore::default();
            for (k, v) in entries {
                store.entries.borrow_mut().insert(k.to_string(), v.to_string());
            }
            store
        }

        fn has(&self, key: &str) -> Option<String> {
            self.entries.borrow().get(key).cloned()
        }
    }

    impl SecretStore for FakeStore {
        fn get(&self, key: &str) -> Result<Option<String>, String> {
            if self.locked {
                return Err("locked".into());
            }
            Ok(self.has(key))
        }

        fn get_earlier_app(&self, key: &str) -> Result<Option<String>, String> {
            if self.locked {
                return Err("locked".into());
            }
            Ok(self.earlier.get(key).cloned())
        }

        fn set(&self, key: &str, secret: &str) -> Result<(), String> {
            if self.failing_writes.contains(key) {
                return Err("write refused".into());
            }
            if !self.forgetful {
                self.entries.borrow_mut().insert(key.into(), secret.into());
            }
            Ok(())
        }

        fn delete(&self, key: &str) -> Result<(), String> {
            self.entries.borrow_mut().remove(key);
            Ok(())
        }
    }

    fn pair() -> Vec<(String, String)> {
        vec![("oauth:u1".to_string(), "oauth:a@x".to_string())]
    }

    /// #111: the old app ID kept the secret under the same current name in
    /// its own service; it is copied to this one and read from there, and
    /// the earlier app's entry is not touched.
    #[test]
    fn a_secret_under_the_old_app_id_is_carried_over() {
        let mut store = FakeStore::default();
        store.earlier.insert("account:u1".into(), "pw".into());
        assert_eq!(
            carry_over(&store, "account:u1", "a@x"),
            Ok(Carried::Current("pw".into()))
        );
        assert_eq!(store.has("account:u1").as_deref(), Some("pw"));
        assert_eq!(store.earlier.get("account:u1").map(String::as_str), Some("pw"));
        // Retiring the pair deletes in this app's service only.
        retire_legacy(&store, &[("account:u1".into(), "a@x".into())]);
        assert_eq!(store.has("account:u1").as_deref(), Some("pw"));
    }

    /// #111: an entry already under this app's own service wins over the
    /// old app ID's, which may have changed since the copy.
    #[test]
    fn this_services_secret_wins_over_the_old_app_ids() {
        let mut store = FakeStore::with(&[("account:u1", "new")]);
        store.earlier.insert("account:u1".into(), "old".into());
        assert_eq!(
            carry_over(&store, "account:u1", "a@x"),
            Ok(Carried::Current("new".into()))
        );
    }

    /// #111: the old app ID's current-name entry is preferred over a name
    /// of before #69 under this service.
    #[test]
    fn the_old_app_ids_current_entry_wins_over_a_legacy_name() {
        let mut store = FakeStore::with(&[("a@x", "stale")]);
        store.earlier.insert("account:u1".into(), "pw".into());
        assert_eq!(
            carry_over(&store, "account:u1", "a@x"),
            Ok(Carried::Current("pw".into()))
        );
    }

    /// #111: no earlier name shares this app's keyring service, so a carry
    /// over never reads back its own entry as a predecessor's.
    #[test]
    fn no_predecessor_shares_this_service() {
        for pred in crate::desktop::legacy::PREDECESSORS {
            assert_ne!(pred.keyring_service, KEYRING_SERVICE, "{}", pred.name);
        }
    }

    /// #69: a secret only under its old name is copied to its new one and
    /// read from there; the old one stays for an older Hylki.
    #[test]
    fn a_legacy_secret_is_carried_over_and_kept() {
        let store = FakeStore::with(&[("oauth:a@x", "tok")]);
        assert_eq!(
            carry_over(&store, "oauth:u1", "oauth:a@x"),
            Ok(Carried::Current("tok".into()))
        );
        assert_eq!(store.has("oauth:u1").as_deref(), Some("tok"));
        assert_eq!(store.has("oauth:a@x").as_deref(), Some("tok"));
    }

    /// Review B2 on PR #53: a copy that cannot be written leaves the old
    /// entry the only one, and an address change must not delete it.
    #[test]
    fn a_failed_copy_keeps_the_only_secret() {
        let mut store = FakeStore::with(&[("oauth:a@x", "tok")]);
        store.failing_writes.insert("oauth:u1".into());
        assert_eq!(
            carry_over(&store, "oauth:u1", "oauth:a@x"),
            Ok(Carried::LegacyOnly("tok".into()))
        );
        retire_legacy(&store, &pair());
        assert_eq!(store.has("oauth:a@x").as_deref(), Some("tok"));
        assert_eq!(store.has("oauth:u1"), None);
    }

    /// A keyring that says it wrote the copy and kept nothing is caught by
    /// reading it back: the old entry stays.
    #[test]
    fn a_copy_that_does_not_read_back_keeps_the_secret() {
        let mut store = FakeStore::with(&[("oauth:a@x", "tok")]);
        store.forgetful = true;
        retire_legacy(&store, &pair());
        assert_eq!(store.has("oauth:a@x").as_deref(), Some("tok"));
    }

    /// A locked keyring is an error, not an empty one: nothing is deleted.
    #[test]
    fn a_locked_keyring_deletes_nothing() {
        let mut store = FakeStore::with(&[("oauth:a@x", "tok")]);
        store.locked = true;
        assert!(carry_over(&store, "oauth:u1", "oauth:a@x").is_err());
        retire_legacy(&store, &pair());
        assert_eq!(store.has("oauth:a@x").as_deref(), Some("tok"));
    }

    /// The old entry goes once its copy is under the new name; one already
    /// copied before is not overwritten from it.
    #[test]
    fn a_confirmed_copy_retires_the_old_entry() {
        let store = FakeStore::with(&[("oauth:a@x", "old"), ("smtp:a@x", "pw")]);
        store
            .entries
            .borrow_mut()
            .insert("oauth:u1".into(), "rotated".into());
        retire_legacy(
            &store,
            &[
                ("oauth:u1".into(), "oauth:a@x".into()),
                ("smtp:u1".into(), "smtp:a@x".into()),
                ("account:u1".into(), "a@x".into()),
            ],
        );
        assert_eq!(store.has("oauth:u1").as_deref(), Some("rotated"));
        assert_eq!(store.has("smtp:u1").as_deref(), Some("pw"));
        assert_eq!(store.has("oauth:a@x"), None);
        assert_eq!(store.has("smtp:a@x"), None);
        assert_eq!(store.has("account:u1"), None);
    }

    /// Review B5 on PR #53: a copy that reads back as another value is
    /// reported without either value.
    #[test]
    fn a_read_back_mismatch_logs_no_secret() {
        for read in [
            Ok(Some("sensitive-token-that-differs".to_string())),
            Ok(None),
            Err("locked".to_string()),
        ] {
            let said = read_back_problem(&read);
            assert!(!said.contains("sensitive"), "{said}");
            assert!(!said.is_empty());
        }
    }

    /// #55: the shared entries of before stay while another account is on
    /// the address, and go with the last one.
    #[test]
    fn a_shared_legacy_entry_stays_while_its_address_is_in_use() {
        let (imap, jmap) = (account("u1", "S@x"), account("u2", "s@x"));
        let other = account("u3", "o@x");
        assert!(legacy_shared(&imap, &[jmap.clone(), other.clone()]));
        assert!(!legacy_shared(&imap, std::slice::from_ref(&other)));
        // The account itself in the list does not count.
        assert!(!legacy_shared(&imap, &[imap.clone(), other]));
        assert!(legacy_shared(&imap, &[imap.clone(), jmap]));
    }
}
