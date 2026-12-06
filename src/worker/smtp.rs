//! Sending over SMTP with lettre: the transport for an account or an alias
//! with its own server, TLS mode, and which refusals are permanent.

use std::time::Duration;

use lettre::transport::smtp::authentication::{Credentials, Mechanism, DEFAULT_MECHANISMS};
use lettre::transport::smtp::client::{AsyncSmtpConnection, Tls};
use lettre::transport::smtp::commands::{Data, Mail, Rcpt};
use lettre::transport::smtp::extension::{ClientId, Extension, MailBodyParameter, MailParameter};
use lettre::{Executor, Tokio1Executor};

use crate::config::AccountConfig;
use crate::worker::auth::{fetch_oauth_token, oauth_user, sign_in_password};
use crate::worker::compose::build::build_email;
use crate::worker::compose::editable::with_bcc;
use crate::worker::tls::is_loopback_host;
use crate::worker::{offline_text, OutgoingMessage, WorkerEvent};

pub(super) type SmtpError = Box<dyn std::error::Error + Send + Sync>;

/// How one SMTP endpoint is secured: TLS from the first byte or a STARTTLS
/// upgrade, and how far its certificate is checked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SmtpTls {
    pub(super) implicit: bool,
    pub(super) accept_hostname_mismatch: bool,
    pub(super) accept_invalid_certs: bool,
}

impl SmtpTls {
    /// By the port alone: 465 is implicit TLS, everything else (587, etc.)
    /// STARTTLS.
    pub(super) fn by_port(port: u16, accept_hostname_mismatch: bool) -> Self {
        SmtpTls {
            implicit: port == 465,
            accept_hostname_mismatch,
            accept_invalid_certs: false,
        }
    }

    /// The account's own server: as GNOME Online Accounts records it where
    /// it does (#254), else by the port.
    pub(super) fn for_account(account: &AccountConfig) -> Self {
        let by_port = SmtpTls::by_port(account.smtp_port, account.tls_accept_hostname_mismatch);
        match &account.security {
            Some(sec) => SmtpTls {
                implicit: !sec.smtp_starttls,
                accept_invalid_certs: sec.smtp_accept_invalid_certs,
                ..by_port
            },
            None => by_port,
        }
    }
}

/// TLS settings for an SMTP connection, matching [`tls_connector`]: a local
/// bridge's self-signed certificate is accepted, and one the user accepted
/// in GNOME Settings (#254), a certificate in another name where the
/// account asks for it (#246), every other host is verified.
pub(super) fn smtp_tls_parameters(
    host: &str,
    tls: SmtpTls,
) -> Result<lettre::transport::smtp::client::TlsParameters, lettre::transport::smtp::Error> {
    use lettre::transport::smtp::client::TlsParameters;
    let accept_hostname_mismatch = tls.accept_hostname_mismatch;
    if is_loopback_host(host) || tls.accept_invalid_certs {
        TlsParameters::builder(host.to_string())
            .dangerous_accept_invalid_certs(true)
            .dangerous_accept_invalid_hostnames(true)
            .build()
    } else if accept_hostname_mismatch {
        TlsParameters::builder(host.to_string())
            .dangerous_accept_invalid_hostnames(true)
            .build()
    } else {
        TlsParameters::new(host.to_string())
    }
}

/// Connect with the same TLS policy and authentication mechanisms used
/// by the transport builder, retaining access to the SMTP transaction phases.
async fn smtp_connection(
    account: &AccountConfig,
    alias: Option<&crate::config::AliasConfig>,
    host: &str,
) -> Result<AsyncSmtpConnection, SmtpError> {
    let (port, tls, credentials) = if let Some(alias) = alias {
        // An alias's own transport is always password-authenticated, never the
        // account's OAuth: it is a different provider's server, which knows
        // nothing of the account's tokens. The password lives in the keyring
        // and is fetched here (the in-memory config never carries it).
        let password = if alias.smtp_password.is_empty() {
            crate::config::load_alias_smtp_password(account, &alias.address()).ok_or_else(
                || -> SmtpError {
                    format!(
                        "no SMTP password stored for the alias {} — re-enter it in \
                         Accounts",
                        alias.address()
                    )
                    .into()
                },
            )?
        } else {
            alias.smtp_password.clone()
        };
        (
            alias.smtp_port,
            SmtpTls::by_port(alias.smtp_port, account.tls_accept_hostname_mismatch),
            Some(Credentials::new(alias.smtp_username.clone(), password)),
        )
    } else {
        let credentials = if account.oauth {
            let token = fetch_oauth_token(account)
                .await
                .ok_or("could not get an OAuth token from GNOME Online Accounts")?;
            Some(Credentials::new(oauth_user(account), token))
        } else if account.security.as_ref().is_some_and(|s| s.smtp_no_auth) {
            None
        } else {
            let password = sign_in_password(account, true).await?;
            let user = if account.smtp_separate {
                &account.smtp_username
            } else {
                &account.username
            };
            Some(Credentials::new(user.clone(), password))
        };
        (
            account.smtp_port,
            SmtpTls::for_account(account),
            credentials,
        )
    };
    connect_smtp(
        host,
        port,
        tls,
        credentials,
        alias.is_none() && account.oauth,
    )
    .await
}

async fn connect_smtp(
    host: &str,
    port: u16,
    tls: SmtpTls,
    credentials: Option<Credentials>,
    oauth: bool,
) -> Result<AsyncSmtpConnection, SmtpError> {
    let params = smtp_tls_parameters(host, tls)?;
    let tls = if tls.implicit {
        Tls::Wrapper(params)
    } else {
        Tls::Required(params)
    };
    let mut connection = Tokio1Executor::connect(
        host,
        port,
        Some(Duration::from_secs(60)),
        &ClientId::default(),
        &tls,
    )
    .await?;
    if let Some(credentials) = credentials {
        let mechanisms = if oauth {
            &[Mechanism::Xoauth2]
        } else {
            DEFAULT_MECHANISMS
        };
        connection.auth(mechanisms, &credentials).await?;
    }
    Ok(connection)
}

#[derive(Debug)]
struct PossiblySent(lettre::transport::smtp::Error);

impl std::fmt::Display for PossiblySent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SMTP delivery is uncertain: {}", self.0)
    }
}

impl std::error::Error for PossiblySent {}

pub(super) fn smtp_possibly_sent(error: &SmtpError) -> bool {
    error.is::<PossiblySent>() || error.is::<PossiblySentReply>()
}

/// Submit the envelope, then store the journal hold before writing DATA.
/// The iterator is advanced again only once the body has been written.
/// After that the terminator might reach the server even if writing it or
/// reading its reply fails. An explicit 4xx/5xx always settles the attempt.
async fn send_transaction(
    connection: &mut AsyncSmtpConnection,
    envelope: &lettre::address::Envelope,
    raw: &[u8],
    before_body: impl FnOnce(&lettre::address::Envelope, &[u8]) -> Result<(), SmtpError>,
) -> Result<(), SmtpError> {
    let mut options = Vec::new();
    if envelope
        .from()
        .into_iter()
        .chain(envelope.to())
        .any(|address| !AsRef::<str>::as_ref(address).is_ascii())
    {
        if !connection
            .server_info()
            .supports_feature(Extension::SmtpUtfEight)
        {
            return Err(
                "Envelope contains non-ascii chars but server does not support SMTPUTF8".into(),
            );
        }
        options.push(MailParameter::SmtpUtfEight);
    }
    if !raw.is_ascii() {
        if !connection
            .server_info()
            .supports_feature(Extension::EightBitMime)
        {
            return Err(
                "Message contains non-ascii chars but server does not support 8BITMIME".into(),
            );
        }
        options.push(MailParameter::Body(MailBodyParameter::EightBitMime));
    }
    connection
        .command(Mail::new(envelope.from().cloned(), options))
        .await?;
    for recipient in envelope.to() {
        connection
            .command(Rcpt::new(recipient.clone(), vec![]))
            .await?;
    }
    let reply = connection.command(Data).await?;
    if u16::from(reply.code()) != 354 {
        return Err("SMTP server did not accept the DATA command".into());
    }
    before_body(envelope, raw)?;

    let mut body_written = false;
    let chunks = std::iter::once(raw).chain(std::iter::from_fn(|| {
        body_written = true;
        None
    }));
    match connection.message_iter(chunks).await {
        Ok(reply) if (200..300).contains(&u16::from(reply.code())) => Ok(()),
        Ok(reply) => Err(PossiblySentReply(u16::from(reply.code())).into()),
        Err(error) if body_written && !(error.is_transient() || error.is_permanent()) => {
            Err(PossiblySent(error).into())
        }
        Err(error) => Err(error.into()),
    }
}

#[derive(Debug)]
struct PossiblySentReply(u16);

impl std::fmt::Display for PossiblySentReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Unexpected final SMTP reply: {}", self.0)
    }
}

impl std::error::Error for PossiblySentReply {}

/// Keep the outbox row from being retried after a crash in DATA. Restore
/// ordinary retry only for a definite failure of a previously unheld row.
pub(super) struct SmtpJournal<'a> {
    cache: Option<&'a crate::cache::Cache>,
    owner: &'a str,
    id: Option<u32>,
    held: bool,
    began: bool,
}

impl<'a> SmtpJournal<'a> {
    pub(super) fn new(
        cache: Option<&'a crate::cache::Cache>,
        owner: &'a str,
        id: Option<u32>,
        held: bool,
    ) -> Self {
        Self {
            cache,
            owner,
            id,
            held,
            began: false,
        }
    }

    pub(super) fn begin(
        &mut self,
        envelope: &lettre::address::Envelope,
        raw: &[u8],
    ) -> Result<(), SmtpError> {
        if let Some(id) = self.id {
            let cache = self.cache.ok_or("could not open the SMTP send journal")?;
            if !cache.begin_smtp_send(id, self.owner, envelope, raw)? {
                return Err("could not hold the SMTP send journal row".into());
            }
            self.began = true;
        }
        Ok(())
    }

    pub(super) fn definite_failure(&self) {
        if self.began && !self.held {
            if let (Some(cache), Some(id)) = (self.cache, self.id) {
                if !matches!(cache.set_smtp_hold(id, self.owner, false), Ok(true)) {
                    tracing::warn!("could not restore automatic retry for SMTP Outbox row {id}");
                }
            }
        }
    }
}

/// Send an already-built message: the bytes that go on the wire, plus the
/// envelope they are addressed with. Retrying an Outbox message goes through
/// here, so what is retried is byte-for-byte what was composed.
pub(super) async fn send_raw_smtp(
    account: &AccountConfig,
    envelope: &lettre::address::Envelope,
    raw: &[u8],
    before_body: impl FnOnce(&lettre::address::Envelope, &[u8]) -> Result<(), SmtpError>,
) -> Result<(), SmtpError> {
    // The envelope sender names the identity this leaves as. When it is an
    // alias with its own SMTP, the mail goes out through that transport (#34);
    // Outbox retries come through here too, so a queued alias send retries on
    // the alias's server.
    let alias = envelope
        .from()
        .and_then(|f| account.alias_with_own_smtp(f.as_ref()));
    let host = alias
        .map(|a| a.smtp_host.trim().to_string())
        .unwrap_or_else(|| smtp_host(account));
    if !crate::desktop::power::reaches(&host) {
        return Err(offline_text().into());
    }
    let mut connection = smtp_connection(account, alias, &host).await?;
    // The SMTP leg for the console: size and recipient count, then the verdict.
    tracing::debug!(
        target: "hylki::smtp",
        "> send {} bytes to {} recipient(s) via {}",
        raw.len(),
        envelope.to().len(),
        host,
    );
    let r = send_transaction(&mut connection, envelope, raw, before_body).await;
    // Drop the connection on failure, especially in DATA mode where QUIT
    // would be interpreted as message content.
    if r.is_ok() {
        connection.abort().await;
    }
    match &r {
        Ok(_) => tracing::debug!(target: "hylki::smtp", "< OK (send)"),
        Err(e) => tracing::warn!(target: "hylki::smtp", "< {e} (send)"),
    }
    r?;
    Ok(())
}

/// A permanent (5xx) SMTP answer other than a failed sign-in. A wrong
/// password is fixed in Settings and the queued message then goes; a refused
/// recipient never will.
pub(super) fn smtp_refused(e: &SmtpError) -> bool {
    e.downcast_ref::<lettre::transport::smtp::Error>()
        .filter(|e| e.is_permanent())
        .and_then(|e| e.status())
        .is_some_and(|code| !(530..540).contains(&u16::from(code)))
}

/// Send `msg`, and hand back the bytes to file as its Sent copy: what went
/// out, with the Bcc put back (#476).
pub(super) async fn send_smtp(
    account: &AccountConfig,
    msg: &OutgoingMessage,
    before_body: impl FnOnce(&lettre::address::Envelope, &[u8]) -> Result<(), SmtpError>,
) -> Result<Vec<u8>, SmtpError> {
    let email = build_email(account, msg)?;
    let raw = email.formatted();
    send_raw_smtp(account, email.envelope(), &raw, before_body).await?;
    Ok(with_bcc(&raw, &msg.bcc))
}

/// Send a composed message with its crash journal, and report failures.
pub(super) async fn send_journaled_smtp(
    cache: Option<&crate::cache::Cache>,
    account_id: u32,
    account: &AccountConfig,
    msg: &OutgoingMessage,
    sent_path: Option<&str>,
    emit: &impl Fn(WorkerEvent),
) -> Option<Vec<u8>> {
    use super::outbox::{hold_uncertain_send, send_failed};
    let id = msg
        .outbox_origin
        .filter(|id| super::send_journal::in_hand(*id));
    let mut journal = SmtpJournal::new(cache, &account.id, id, false);
    let mut wire = None;
    let result = send_smtp(account, msg, |envelope, raw| {
        journal.begin(envelope, raw)?;
        if id.is_none() {
            wire = Some((envelope.clone(), raw.to_vec()));
        }
        Ok(())
    })
    .await;
    match result {
        Ok(raw) => Some(raw),
        Err(error) => {
            if smtp_possibly_sent(&error) {
                hold_uncertain_send(
                    cache,
                    account_id,
                    account,
                    msg,
                    sent_path,
                    &error.to_string(),
                    wire,
                    emit,
                );
            } else {
                journal.definite_failure();
                send_failed(
                    cache,
                    account_id,
                    account,
                    msg,
                    sent_path,
                    &error.to_string(),
                    smtp_refused(&error),
                    emit,
                );
            }
            None
        }
    }
}

/// SMTP host: the configured value, or derived from the IMAP host.
pub(super) fn smtp_host(account: &AccountConfig) -> String {
    let configured = account.smtp_host.trim();
    if !configured.is_empty() {
        configured.to_string()
    } else if let Some(rest) = account.imap_host.strip_prefix("imap") {
        format!("smtp{rest}")
    } else {
        account.imap_host.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::worker::test_support::sample_account;

    #[tokio::test]
    async fn sends_over_starttls_and_implicit_tls_with_xoauth2() {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};

        for (mode, implicit) in [("starttls", false), ("implicit", true)] {
            let mut server = Command::new("python3")
                .args(["-c", include_str!("smtp/test_peer.py"), mode])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut port = String::new();
            BufReader::new(server.stdout.take().unwrap())
                .read_line(&mut port)
                .unwrap();
            let result = tokio::time::timeout(Duration::from_secs(5), async {
                let port = port.trim().parse()?;
                let mut connection = connect_smtp(
                    "127.0.0.1",
                    port,
                    SmtpTls {
                        implicit,
                        ..SmtpTls::by_port(port, false)
                    },
                    Some(Credentials::new(
                        "sender@example.org".into(),
                        "fixture-token".into(),
                    )),
                    true,
                )
                .await?;
                assert!(connection.is_encrypted());
                let envelope = lettre::address::Envelope::new(
                    Some("sender@example.org".parse()?),
                    vec!["recipient@example.org".parse()?],
                )?;
                send_transaction(
                    &mut connection,
                    &envelope,
                    b"Subject: TLS fixture\r\n\r\nSynthetic body",
                    |_, _| Ok(()),
                )
                .await
            })
            .await;
            let output = server.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "{mode}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            result.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn only_loss_after_the_body_is_possibly_sent() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        // The tiny peer acknowledges the envelope, then either drops
        // before 354 or reads the entire message and chooses its final reply.
        for (read_body, final_reply, ambiguous) in [
            (false, None, false),
            (true, None, true),
            (true, Some("451 Try later\r\n"), false),
            (true, Some("250 Accepted\r\n"), false),
        ] {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let endpoint = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                stream
                    .get_mut()
                    .write_all(b"220 test SMTP\r\n")
                    .await
                    .unwrap();
                for (prefix, reply) in [
                    ("EHLO", "250 test\r\n"),
                    ("MAIL FROM:", "250 OK\r\n"),
                    ("RCPT TO:", "250 OK\r\n"),
                ] {
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    assert!(line.starts_with(prefix), "unexpected command: {line:?}");
                    stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
                }
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert_eq!(line, "DATA\r\n");
                if !read_body {
                    return;
                }
                stream
                    .get_mut()
                    .write_all(b"354 Proceed\r\n")
                    .await
                    .unwrap();
                loop {
                    line.clear();
                    assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                    if line == ".\r\n" {
                        break;
                    }
                }
                if let Some(reply) = final_reply {
                    stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
                }
            });

            let mut connection = AsyncSmtpConnection::connect_tokio1(
                endpoint,
                Some(Duration::from_secs(5)),
                &ClientId::default(),
                None,
                None,
            )
            .await
            .unwrap();
            let envelope = lettre::address::Envelope::new(
                Some("from@example.org".parse().unwrap()),
                vec!["to@example.org".parse().unwrap()],
            )
            .unwrap();
            let mut began = false;
            let result = send_transaction(
                &mut connection,
                &envelope,
                b"Subject: test\r\n\r\nHello",
                |_, _| {
                    began = true;
                    Ok(())
                },
            )
            .await;
            server.await.unwrap();

            assert_eq!(began, read_body);
            assert_eq!(
                result.as_ref().err().is_some_and(smtp_possibly_sent),
                ambiguous
            );
            assert_eq!(
                result.is_ok(),
                final_reply.is_some_and(|reply| reply.starts_with("250"))
            );
            if final_reply.is_some_and(|reply| reply.starts_with("451")) {
                assert!(result
                    .unwrap_err()
                    .downcast_ref::<lettre::transport::smtp::Error>()
                    .unwrap()
                    .is_transient());
            }
        }
    }

    #[test]
    fn only_an_alias_with_its_own_smtp_switches_transport() {
        use crate::config::AliasConfig;
        let account = AccountConfig {
            email: "me@example.com".into(),
            aliases: vec![
                AliasConfig {
                    identity: "Plain <plain@fwd.example>".into(),
                    ..Default::default()
                },
                AliasConfig {
                    identity: "Ann Work <ann@work.example>".into(),
                    smtp_host: "smtp.work.example".into(),
                    smtp_port: 465,
                    smtp_username: "ann@work.example".into(),
                    ..Default::default()
                },
            ],
            ..sample_account()
        };
        // A plain alias, and the account's own address, keep the account transport.
        assert!(account.alias_with_own_smtp("plain@fwd.example").is_none());
        assert!(account.alias_with_own_smtp("me@example.com").is_none());
        // The per-SMTP alias resolves — case-insensitively, as addresses are.
        let hit = account
            .alias_with_own_smtp("Ann@Work.example")
            .expect("matches");
        assert_eq!(hit.smtp_host, "smtp.work.example");
        // An address that is nobody's alias resolves to the account transport.
        assert!(account
            .alias_with_own_smtp("stranger@else.example")
            .is_none());
        // A full "Name <address>" identity resolves the same way.
        assert!(account
            .alias_with_own_smtp("Ann <ann@work.example>")
            .is_some());
    }

    #[test]
    fn an_alias_with_its_own_smtp_always_gets_a_sent_copy() {
        use crate::config::AliasConfig;
        let account = AccountConfig {
            email: "me@example.com".into(),
            server_saves_sent: true,
            aliases: vec![
                AliasConfig {
                    identity: "plain@fwd.example".into(),
                    ..Default::default()
                },
                AliasConfig {
                    identity: "Ann <ann@work.example>".into(),
                    smtp_host: "smtp.work.example".into(),
                    ..Default::default()
                },
            ],
            ..sample_account()
        };
        // Through the account's SMTP the server keeps the copy.
        assert!(account.server_files_sent(None));
        assert!(account.server_files_sent(Some("Plain <plain@fwd.example>")));
        // Through the alias's own server it never sees the message (#640).
        assert!(!account.server_files_sent(Some("Ann <ann@work.example>")));
        assert!(account.files_some_sent());
        let off = AccountConfig {
            server_saves_sent: false,
            ..account
        };
        assert!(!off.server_files_sent(None));
    }

    #[test]
    fn an_alias_server_that_files_sent_mail_gets_no_second_copy() {
        use crate::config::AliasConfig;
        let alias = |server_saves_sent| AliasConfig {
            identity: "Ann <ann@work.example>".into(),
            smtp_host: "smtp.work.example".into(),
            server_saves_sent,
            ..Default::default()
        };
        // The alias's switch decides for its own server, either way round
        // from the account's (#647).
        let account = AccountConfig {
            email: "me@example.com".into(),
            server_saves_sent: false,
            aliases: vec![alias(true)],
            ..sample_account()
        };
        assert!(!account.server_files_sent(None));
        assert!(account.server_files_sent(Some("ann@work.example")));
        assert!(account.files_some_sent());
        // Both servers file their own: nothing is left to this client.
        let both = AccountConfig {
            server_saves_sent: true,
            ..account
        };
        assert!(both.server_files_sent(None));
        assert!(!both.files_some_sent());
        // A plain alias leaves through the account's SMTP, so a switch it
        // cannot show changes nothing.
        let plain = AccountConfig {
            server_saves_sent: false,
            aliases: vec![AliasConfig {
                identity: "plain@fwd.example".into(),
                server_saves_sent: true,
                ..Default::default()
            }],
            ..both
        };
        assert!(!plain.server_files_sent(Some("plain@fwd.example")));
    }
}
