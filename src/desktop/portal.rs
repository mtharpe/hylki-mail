//! Calls to xdg-desktop-portal that the window waits on.
//!
//! They go through GIO with a timeout, not zbus: a zbus call waits for its
//! answer for as long as it takes, and a portal that has stopped answering
//! then holds the main thread with it. The window never appears, and the
//! app's D-Bus name goes unanswered, so every later launch times out
//! handing off to it (#691).

use gtk::gio;
use gtk::glib;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";

/// A portal answers in milliseconds; this only bounds one that does not.
const TIMEOUT_MS: i32 = 2000;

/// How long a portal that timed out is left alone. Settings are read every
/// time a date is drawn, and each of those reads would otherwise wait out
/// the timeout again.
const REST: Duration = Duration::from_secs(300);

static TIMED_OUT_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// Call `method` on the portal's `iface` and return its reply, or `None`
/// when there is no portal, the call fails, or the portal has stopped
/// answering.
pub(crate) fn call(iface: &str, method: &str, args: &glib::Variant) -> Option<glib::Variant> {
    if resting() {
        return None;
    }
    let conn = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()?;
    match conn.call_sync(
        Some(DEST),
        PATH,
        iface,
        method,
        Some(args),
        None,
        gio::DBusCallFlags::NONE,
        TIMEOUT_MS,
        gio::Cancellable::NONE,
    ) {
        Ok(reply) => Some(reply),
        Err(e) if e.matches(gio::IOErrorEnum::TimedOut) => {
            tracing::warn!(
                "the desktop portal did not answer {iface}.{method} within {TIMEOUT_MS} ms; \
                 not asking it again for {} minutes",
                REST.as_secs() / 60
            );
            *TIMED_OUT_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
            None
        }
        Err(e) => {
            tracing::debug!("portal call {iface}.{method} failed: {e}");
            None
        }
    }
}

fn resting() -> bool {
    let mut at = TIMED_OUT_AT.lock().unwrap_or_else(|e| e.into_inner());
    match *at {
        Some(t) if t.elapsed() < REST => true,
        Some(_) => {
            *at = None;
            false
        }
        None => false,
    }
}

/// The value inside any number of variant boxes: the Settings portal's
/// `Read` wraps its answer twice, `ReadOne` once.
///
/// The type is checked before each unboxing: glib's `as_variant` calls
/// `g_variant_get_variant` unguarded, which on anything but a `v` logs a
/// GLib-CRITICAL before answering `None` (#70).
pub(crate) fn unboxed(mut v: glib::Variant) -> glib::Variant {
    while v.is_type(glib::VariantTy::VARIANT) {
        match v.as_variant() {
            Some(inner) => v = inner,
            None => break,
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::glib::prelude::ToVariant;
    use std::sync::{Arc, MutexGuard};

    #[test]
    fn boxes_are_taken_off_the_value() {
        let twice = "24h".to_variant().to_variant().to_variant();
        assert_eq!(unboxed(twice).str(), Some("24h"));
        assert_eq!(unboxed(true.to_variant()).get::<bool>(), Some(true));
    }

    #[test]
    fn unboxing_logs_no_glib_critical() {
        let _one_at_a_time = capture_lock();
        let criticals = CriticalCapture::new();
        let twice = "24h".to_variant().to_variant().to_variant();
        assert_eq!(unboxed(twice).str(), Some("24h"));
        assert_eq!(unboxed(true.to_variant()).get::<bool>(), Some(true));
        assert_eq!(criticals.seen(), Vec::<String>::new());
    }

    #[test]
    fn capture_forwards_other_threads_criticals() {
        let _one_at_a_time = capture_lock();
        let forwarded = Arc::new(Mutex::new(Vec::new()));
        let sink = forwarded.clone();
        let criticals = CriticalCapture::forwarding_to(move |_, _, msg| {
            lock(&sink).push(msg.to_owned());
        });
        std::thread::spawn(|| glib::g_critical!("GLib", "from another thread"))
            .join()
            .unwrap();
        glib::g_critical!("GLib", "from this thread");
        assert_eq!(criticals.seen(), ["from this thread"]);
        assert!(lock(&forwarded).iter().any(|m| m == "from another thread"));
    }

    #[test]
    fn capture_is_removed_when_a_test_unwinds() {
        let _one_at_a_time = capture_lock();
        let outer = CriticalCapture::new();
        let mut inner_seen = None;
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let inner = CriticalCapture::new();
            inner_seen = Some(inner.seen.clone());
            // resume_unwind skips the panic hook: no noise in the output.
            std::panic::resume_unwind(Box::new("a failed assertion"));
        }));
        assert!(unwound.is_err());
        glib::g_critical!("GLib", "after the unwind");
        assert_eq!(outer.seen(), ["after the unwind"]);
        assert!(lock(&inner_seen.unwrap()).is_empty());
    }

    /// Collects the GLib-domain criticals logged on the thread that made
    /// it, for as long as it lives. GLib hands a message to the newest
    /// matching handler only, so criticals from other threads are passed
    /// on (to GLib's default handler unless a test says otherwise) rather
    /// than swallowed. Dropping it, on unwind too, removes the handler.
    struct CriticalCapture {
        id: Option<glib::LogHandlerId>,
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl CriticalCapture {
        fn new() -> Self {
            Self::forwarding_to(|domain, level, msg| {
                glib::log_default_handler(domain, level, Some(msg))
            })
        }

        fn forwarding_to(
            forward: impl Fn(Option<&str>, glib::LogLevel, &str) + Send + Sync + 'static,
        ) -> Self {
            let me = std::thread::current().id();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let sink = seen.clone();
            let id = glib::log_set_handler(
                Some("GLib"),
                glib::LogLevels::LEVEL_CRITICAL,
                false,
                false,
                move |domain, level, msg| {
                    if std::thread::current().id() == me {
                        lock(&sink).push(msg.to_owned());
                    } else {
                        forward(domain, level, msg);
                    }
                },
            );
            Self { id: Some(id), seen }
        }

        fn seen(&self) -> Vec<String> {
            lock(&self.seen).clone()
        }
    }

    impl Drop for CriticalCapture {
        fn drop(&mut self) {
            if let Some(id) = self.id.take() {
                glib::log_remove_handler(Some("GLib"), id);
            }
        }
    }

    /// Two live captures would take each other's messages: tests that
    /// install one run one at a time.
    fn capture_lock() -> MutexGuard<'static, ()> {
        static CAPTURE: Mutex<()> = Mutex::new(());
        lock(&CAPTURE)
    }

    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }
}
