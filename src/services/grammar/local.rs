//! LanguageTool on this computer (#452): the server and a Java runtime to
//! run it, downloaded when the user asks, and started by the app when there
//! is something to check. It takes a few seconds to start and the better
//! part of a gigabyte of memory while it runs, so it is stopped again once
//! nothing has been checked for a while.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::install::{self, Archive, Kind, Progress};
use crate::i18n::{i18n, i18n_f};

pub(crate) const VERSION: &str = "6.6";

const LANGUAGETOOL: Archive = Archive {
    url: "https://languagetool.org/download/LanguageTool-6.6.zip",
    size: 251_998_221,
    sha256: "53600506b399bb5ffe1e4c8dec794fd378212f14aaf38ccef9b6f89314d11631",
    kind: Kind::Zip,
    folder: "languagetool",
};

/// Eclipse Temurin's Java 21 runtime, the build for this computer.
fn java() -> Option<&'static Archive> {
    const X86_64: Archive = Archive {
        url: "https://github.com/adoptium/temurin21-binaries/releases/download/jdk-21.0.13%2B9/OpenJDK21U-jre_x64_linux_hotspot_21.0.13_9.tar.gz",
        size: 52_181_297,
        sha256: "a535a1df9c6284d9618872984e026ae0352d1f7e9e0605425c0e6114f47351dd",
        kind: Kind::TarGz,
        folder: "java",
    };
    const AARCH64: Archive = Archive {
        url: "https://github.com/adoptium/temurin21-binaries/releases/download/jdk-21.0.13%2B9/OpenJDK21U-jre_aarch64_linux_hotspot_21.0.13_9.tar.gz",
        size: 51_266_660,
        sha256: "b1734db7ade49c3f6acc6ae06233b8c2dd90e3e2f00f67000ae1c972aaa64d8c",
        kind: Kind::TarGz,
        folder: "java",
    };
    match std::env::consts::ARCH {
        "x86_64" => Some(&X86_64),
        "aarch64" => Some(&AARCH64),
        _ => None,
    }
}

/// Unpacked, LanguageTool is about 400 MB and Java 160 MB; the archives
/// are on disk too until each is unpacked.
const SPACE: u64 = 900_000_000;

/// How long the server is kept after the last check.
const IDLE: Duration = Duration::from_secs(15 * 60);

/// How long a start may take: the first one after a download reads every
/// language's rules from a cold disk.
const START: Duration = Duration::from_secs(90);
const START_ATTEMPTS: usize = 3;

fn dir() -> Option<PathBuf> {
    install::folder("languagetool")
}

/// Whether it can be downloaded for this computer at all.
pub(crate) fn available() -> bool {
    java().is_some()
}

/// The version downloaded, if it is.
pub(crate) fn installed() -> Option<String> {
    let dir = dir()?;
    let v = install::installed(&dir)?;
    (dir.join("java/bin/java").is_file() && server_jar(&dir).is_file()).then_some(v)
}

fn server_jar(dir: &std::path::Path) -> PathBuf {
    dir.join("languagetool").join("languagetool-server.jar")
}

pub(crate) fn download_size() -> u64 {
    LANGUAGETOOL.size + java().map_or(0, |a| a.size)
}

/// Download and unpack LanguageTool and Java (blocking).
pub(crate) fn download(progress: &Progress) -> Result<(), String> {
    let java = java().ok_or_else(not_available)?;
    let dir = dir().ok_or_else(not_available)?;
    stop();
    install::install(&dir, VERSION, &[java, &LANGUAGETOOL], SPACE, progress)
}

pub(crate) fn remove() -> Result<(), String> {
    stop();
    install::remove(&dir().ok_or_else(not_available)?)
}

fn not_available() -> String {
    i18n("LanguageTool is not available for this computer.")
}

// ─── The running server ──────────────────────────────────────────────────

enum Ask {
    /// Start it if it is not running, and say where it answers.
    Address(mpsc::Sender<Result<String, String>>),
    Stop,
}

/// The one thread that starts and stops the server. The server is its
/// child, and is told to end when this thread does, which is when the app
/// does: a crash leaves no Java process behind.
fn keeper() -> &'static Mutex<mpsc::Sender<Ask>> {
    static KEEPER: OnceLock<Mutex<mpsc::Sender<Ask>>> = OnceLock::new();
    KEEPER.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("languagetool".into())
            .spawn(move || keep(rx))
            .expect("thread");
        Mutex::new(tx)
    })
}

fn send(ask: Ask) {
    if let Ok(tx) = keeper().lock() {
        let _ = tx.send(ask);
    }
}

/// Where the server answers, `http://127.0.0.1:<port>/v2`, once it does
/// (blocking: it may have to start first).
pub(super) fn address() -> Result<String, String> {
    let (tx, rx) = mpsc::channel();
    send(Ask::Address(tx));
    rx.recv()
        .unwrap_or_else(|_| Err(i18n("LanguageTool stopped unexpectedly.")))
}

/// Start the server now, so the first check does not wait for it.
pub(crate) fn warm() {
    if installed().is_none() {
        return;
    }
    std::thread::spawn(|| {
        if let Err(e) = address() {
            tracing::warn!("LanguageTool did not start: {e}");
        }
    });
}

/// Stop the server, if it is running.
pub(crate) fn stop() {
    if KEEPER_STARTED.load(std::sync::atomic::Ordering::Relaxed) {
        send(Ask::Stop);
    }
}

static KEEPER_STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn keep(rx: mpsc::Receiver<Ask>) {
    KEEPER_STARTED.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut server: Option<(Child, String)> = None;
    let mut last = Instant::now();
    loop {
        let ask = if server.is_some() {
            match rx.recv_timeout(IDLE.saturating_sub(last.elapsed())) {
                Ok(ask) => Some(ask),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(ask) => Some(ask),
                Err(_) => break,
            }
        };
        match ask {
            None => {
                if last.elapsed() >= IDLE {
                    tracing::info!("LanguageTool idle, stopping it");
                    end(&mut server);
                }
            }
            Some(Ask::Stop) => end(&mut server),
            Some(Ask::Address(reply)) => {
                last = Instant::now();
                let running = server
                    .as_mut()
                    .is_some_and(|(child, _)| matches!(child.try_wait(), Ok(None)));
                if !running {
                    end(&mut server);
                    match start() {
                        Ok(s) => server = Some(s),
                        Err(e) => {
                            let _ = reply.send(Err(e));
                            continue;
                        }
                    }
                }
                let address = server.as_ref().map(|(_, a)| a.clone()).unwrap_or_default();
                let _ = reply.send(Ok(address));
            }
        }
    }
    end(&mut server);
}

fn end(server: &mut Option<(Child, String)>) {
    if let Some((mut child, _)) = server.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn start() -> Result<(Child, String), String> {
    let dir = dir().filter(|_| installed().is_some()).ok_or_else(|| {
        i18n("LanguageTool is not downloaded. Download it in Settings → Composing.")
    })?;
    let deadline = Instant::now() + START;
    retry_start(|| start_attempt(&dir, deadline))
}

enum StartFailure {
    Bind,
    Other(String),
}

fn retry_start<T>(mut attempt: impl FnMut() -> Result<T, StartFailure>) -> Result<T, String> {
    for _ in 0..START_ATTEMPTS {
        match attempt() {
            Ok(server) => return Ok(server),
            Err(StartFailure::Other(error)) => return Err(error),
            Err(StartFailure::Bind) => continue,
        }
    }
    Err(i18n("LanguageTool could not find a free port."))
}

fn start_error(error: io::Error) -> StartFailure {
    StartFailure::Other(i18n_f(
        "LanguageTool could not be started: {e}",
        &[("e", &error.to_string())],
    ))
}

fn start_attempt(dir: &Path, deadline: Instant) -> Result<(Child, String), StartFailure> {
    if Instant::now() >= deadline {
        return Err(start_timeout());
    }
    // Keep a separate read handle to this child's log. Another instance
    // can replace server.log without affecting either handle.
    let log = tempfile::NamedTempFile::new_in(dir)
        .or_else(|_| tempfile::NamedTempFile::new())
        .map_err(start_error)?;
    let mut reader = log.reopen().map_err(start_error)?;
    let stdout = log.persist(dir.join("server.log")).unwrap_or_else(|error| {
        tracing::debug!(
            "could not retain LanguageTool's startup log: {}",
            error.error
        );
        error.file.into_file()
    });
    let stderr = stdout.try_clone().map_err(start_error)?;

    let reservation = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(start_error)?;
    let port = reservation.local_addr().map_err(start_error)?.port();
    let mut cmd = Command::new(dir.join("java/bin/java"));
    cmd.current_dir(dir)
        .args([
            "-Xms64m",
            "-Xmx2g",
            "-XX:+UseSerialGC",
            "-XX:+ExitOnOutOfMemoryError",
            "-Djava.awt.headless=true",
            "-cp",
        ])
        .arg(server_jar(dir))
        .args(["org.languagetool.server.HTTPServer", "--port"])
        .arg(port.to_string())
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    // SAFETY: prctl is async-signal-safe and touches nothing of the
    // parent's; it asks the kernel to end the server with this thread.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    // The Java launcher takes a port number, so release the reservation
    // immediately before spawning and retry if Java loses the bind race.
    drop(reservation);
    let mut child = cmd.spawn().map_err(start_error)?;
    match wait_for_start(&mut child, &mut reader, deadline) {
        Ok(()) => {
            tracing::info!("LanguageTool {VERSION} answering on port {port}");
            Ok((child, format!("http://127.0.0.1:{port}/v2")))
        }
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(error)
        }
    }
}

fn start_timeout() -> StartFailure {
    StartFailure::Other(i18n("LanguageTool took too long to start."))
}

fn wait_for_start(
    child: &mut Child,
    reader: &mut impl Read,
    deadline: Instant,
) -> Result<(), StartFailure> {
    let mut log = StartupLog::default();
    while Instant::now() < deadline {
        let exited = child.try_wait().map_err(start_error)?;
        // Read after try_wait so a just-exited child has flushed its log.
        log.read(reader).map_err(start_error)?;
        if let Some(status) = exited {
            tracing::warn!("LanguageTool exited at start ({status})");
            return if log.bind_failed {
                Err(StartFailure::Bind)
            } else {
                Err(StartFailure::Other(i18n(
                    "LanguageTool could not be started.",
                )))
            };
        }
        if log.ready {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(start_timeout())
}

#[derive(Default)]
struct StartupLog {
    pending: Vec<u8>,
    bind_failed: bool,
    ready: bool,
}

impl StartupLog {
    fn read(&mut self, reader: &mut impl Read) -> io::Result<()> {
        reader.read_to_end(&mut self.pending)?;
        let Some(end) = self.pending.iter().rposition(|byte| *byte == b'\n') else {
            return Ok(());
        };
        for line in self.pending[..end].split(|byte| *byte == b'\n') {
            let line = String::from_utf8_lossy(line);
            self.bind_failed |= line.contains("java.net.BindException:");
            // LanguageTool 6.6 prints this on stdout only after starting
            // its HTTP server. Probing a port alone might find a different
            // service that won the bind race.
            self.ready |= line.trim_end().ends_with(" Server started");
        }
        self.pending.drain(..=end);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_that_loses_its_port_is_replaced() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let java = dir.path().join("java/bin/java");
        std::fs::create_dir_all(java.parent().unwrap()).unwrap();
        std::fs::write(
            &java,
            r#"#!/bin/sh
if [ ! -f first-launch ]; then
    touch first-launch
    echo "java.net.BindException: Address already in use" >&2
    exit 1
fi
echo "2026-12-01 00:00:00 +0000 Server started"
exec sleep 30
"#,
        )
        .unwrap();
        std::fs::set_permissions(java, std::fs::Permissions::from_mode(0o700)).unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut launches = 0;
        let server = retry_start(|| {
            launches += 1;
            start_attempt(dir.path(), deadline)
        });
        let (mut child, address) = server.unwrap();
        child.kill().unwrap();
        child.wait().unwrap();

        assert_eq!(launches, 2);
        assert!(address.starts_with("http://127.0.0.1:"));
        let log = std::fs::read_to_string(dir.path().join("server.log")).unwrap();
        assert!(log.contains("Server started"));
        assert!(!log.contains("BindException"));
    }

    #[test]
    fn only_bind_failures_are_retried_and_attempts_are_bounded() {
        let mut launches = 0;
        let result = retry_start(|| {
            launches += 1;
            Err::<(), _>(StartFailure::Other("cannot launch".into()))
        });
        assert_eq!(result, Err("cannot launch".into()));
        assert_eq!(launches, 1);

        let mut launches = 0;
        let result = retry_start(|| {
            launches += 1;
            Err::<(), _>(StartFailure::Bind)
        });
        assert!(result.is_err());
        assert_eq!(launches, START_ATTEMPTS);
    }

    #[test]
    fn startup_log_distinguishes_a_bind_error_from_own_child_readiness() {
        let mut log = StartupLog::default();
        log.read(&mut &b"java.net.BindException: Address already in use\n"[..])
            .unwrap();
        assert!(log.bind_failed);
        assert!(!log.ready);

        let mut log = StartupLog::default();
        log.read(&mut &b"2026-12-01 00:00:00 +0000 Server star"[..])
            .unwrap();
        assert!(!log.ready);
        log.read(&mut &b"ted\n"[..]).unwrap();
        assert!(log.ready);
        assert!(!log.bind_failed);
    }

    #[test]
    fn this_computer_has_a_java_build() {
        if matches!(std::env::consts::ARCH, "x86_64" | "aarch64") {
            assert!(available());
            assert!(download_size() > 300_000_000);
        }
    }
}
