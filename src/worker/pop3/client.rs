//! A minimal POP3 client: TLS (implicit on 995, STLS otherwise), USER/PASS,
//! UIDL, RETR, DELE, QUIT, with each command logged for the console.

use tokio::net::TcpStream;

use crate::config::AccountConfig;
use crate::worker::tls::tls_connector;

/// The POP3 conversation for the console, like the IMAP one: the command
/// (a PASS line with its secret dropped) and the server's first reply line.
fn pop3_wire(cmd: &str) {
    let shown = if cmd.starts_with("PASS ") {
        "PASS ****"
    } else {
        cmd
    };
    tracing::debug!(target: "hylki::pop3", "> {shown}");
}

fn pop3_wired(cmd: &str, reply: &[u8]) {
    let line = String::from_utf8_lossy(reply);
    let line = line.trim();
    let shown = if cmd.starts_with("PASS ") {
        "PASS"
    } else {
        cmd
    };
    if reply.starts_with(b"+OK") {
        tracing::debug!(target: "hylki::pop3", "< {} ({shown})", line.chars().take(80).collect::<String>());
    } else {
        tracing::warn!(target: "hylki::pop3", "< {line} ({shown})");
    }
}

/// A minimal async POP3 client over TLS (implicit on 995, STLS otherwise).
pub(in crate::worker) struct Pop3 {
    stream: tokio::io::BufReader<async_native_tls::TlsStream<TcpStream>>,
    /// A read failed part-way through a multi-line body: the rest of it is
    /// still on the wire, so no further command may be sent on this
    /// connection (its reply would be read from those leftover bytes).
    desynced: bool,
}

impl Pop3 {
    pub(in crate::worker) async fn connect(account: &AccountConfig) -> Result<Self, String> {
        use tokio::io::{AsyncWriteExt, BufReader};
        let host = account.imap_host.as_str();
        let port = account.imap_port;
        let tcp = TcpStream::connect((host, port))
            .await
            .map_err(|e| e.to_string())?;
        let tls = tls_connector(host, account.tls_accept_hostname_mismatch, false);

        let stream = if port == 995 {
            tls.connect(host, tcp).await.map_err(|e| e.to_string())?
        } else {
            // STARTTLS: greet + STLS on the plaintext socket, then upgrade.
            let mut plain = BufReader::new(tcp);
            read_bounded_line(&mut plain, MAX_LINE_BYTES).await?;
            plain
                .write_all(b"STLS\r\n")
                .await
                .map_err(|e| e.to_string())?;
            plain.flush().await.map_err(|e| e.to_string())?;
            let line = read_bounded_line(&mut plain, MAX_LINE_BYTES).await?;
            if !line.starts_with(b"+OK") {
                return Err("server refused STLS".to_string());
            }
            tls.connect(host, plain.into_inner())
                .await
                .map_err(|e| e.to_string())?
        };

        let mut pop = Pop3 {
            stream: BufReader::new(stream),
            desynced: false,
        };
        if port == 995 {
            pop.read_reply().await?; // greeting
        }
        Ok(pop)
    }

    /// Whether this connection may still be used: false once a multi-line
    /// read failed part-way and left unread bytes behind. A caller that gets
    /// a failure must check this before sending another command.
    pub(in crate::worker) fn usable(&self) -> bool {
        !self.desynced
    }

    async fn read_reply(&mut self) -> Result<Vec<u8>, String> {
        read_bounded_line(&mut self.stream, MAX_LINE_BYTES).await
    }

    async fn send(&mut self, cmd: &str) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;
        self.stream
            .write_all(cmd.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        self.stream
            .write_all(b"\r\n")
            .await
            .map_err(|e| e.to_string())?;
        self.stream.flush().await.map_err(|e| e.to_string())
    }

    /// Single-line command: returns Err with the server text on `-ERR`.
    pub(in crate::worker) async fn command(&mut self, cmd: &str) -> Result<(), String> {
        pop3_wire(cmd);
        self.send(cmd).await?;
        let reply = self.read_reply().await?;
        pop3_wired(cmd, &reply);
        if reply.starts_with(b"+OK") {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&reply).trim().to_string())
        }
    }

    /// Multi-line command: returns the dot-unstuffed body bytes after `+OK`.
    async fn multiline(&mut self, cmd: &str) -> Result<Vec<u8>, String> {
        pop3_wire(cmd);
        self.send(cmd).await?;
        let first = self.read_reply().await?;
        pop3_wired(cmd, &first);
        if !first.starts_with(b"+OK") {
            return Err(String::from_utf8_lossy(&first).trim().to_string());
        }
        // A body read that stops short (a size limit, a lost socket) leaves
        // the unread remainder on the wire: the connection is marked unusable
        // so no later command reads that remainder as its own reply.
        let body = read_bounded_body(&mut self.stream, MAX_MESSAGE_BYTES).await;
        if body.is_err() {
            self.desynced = true;
        }
        body
    }

    pub(in crate::worker) async fn login(&mut self, user: &str, pass: &str) -> Result<(), String> {
        self.command(&format!("USER {user}")).await?;
        self.command(&format!("PASS {pass}")).await
    }

    /// Returns (message number, server UID) pairs.
    pub(in crate::worker) async fn uidl(&mut self) -> Result<Vec<(u32, String)>, String> {
        let body = self.multiline("UIDL").await?;
        Ok(parse_uidl(&body))
    }

    pub(in crate::worker) async fn retr(&mut self, num: u32) -> Result<Vec<u8>, String> {
        self.multiline(&format!("RETR {num}")).await
    }

    pub(in crate::worker) async fn quit(&mut self) {
        let _ = self.command("QUIT").await;
    }
}

// Bound allocations while reading, including a server that never sends LF.
const MAX_LINE_BYTES: usize = 1024 * 1024;
const MAX_MESSAGE_BYTES: usize = 50 * 1024 * 1024;

async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> Result<Vec<u8>, String> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt};
    let mut line = Vec::new();
    reader
        .take(limit as u64 + 1)
        .read_until(b'\n', &mut line)
        .await
        .map_err(|e| e.to_string())?;
    if line.len() > limit {
        return Err("POP3 reply line exceeds size limit".into());
    }
    if !line.ends_with(b"\n") {
        return Err("connection closed before complete POP3 reply".into());
    }
    Ok(line)
}

async fn read_bounded_body<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let line = read_bounded_line(reader, MAX_LINE_BYTES).await?;
        let Some(content) = unstuffed(&line) else {
            return Ok(out);
        };
        if content.len().saturating_add(2) > limit - out.len() {
            return Err("POP3 message exceeds size limit".into());
        }
        out.extend_from_slice(content);
        out.extend_from_slice(b"\r\n");
    }
}

fn strip_crlf(line: &[u8]) -> &[u8] {
    let mut end = line.len();
    while end > 0 && (line[end - 1] == b'\n' || line[end - 1] == b'\r') {
        end -= 1;
    }
    &line[..end]
}

/// The (message number, server UID) pairs of a UIDL listing; a line that
/// does not start with a number and a UID is skipped.
fn parse_uidl(body: &[u8]) -> Vec<(u32, String)> {
    let text = String::from_utf8_lossy(body);
    let mut out = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(n), Some(uid)) = (parts.next(), parts.next()) {
            if let Ok(num) = n.parse::<u32>() {
                out.push((num, uid.to_string()));
            }
        }
    }
    out
}

/// One line of a multi-line reply without its line end and with the
/// dot-stuffing undone (a leading `.` is doubled on the wire); `None` for
/// the lone `.` that ends the reply.
fn unstuffed(line: &[u8]) -> Option<&[u8]> {
    let trimmed = strip_crlf(line);
    if trimmed == b"." {
        return None;
    }
    Some(if trimmed.starts_with(b"..") {
        &trimmed[1..]
    } else {
        trimmed
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bounded_reply_rejects_overlong_and_unterminated_lines() {
        assert_eq!(
            read_bounded_line(&mut &b"+OK\r\n"[..], 5).await.unwrap(),
            b"+OK\r\n"
        );
        assert!(read_bounded_line(&mut &b"123456\n"[..], 5).await.is_err());
        assert!(read_bounded_line(&mut &b"+OK"[..], 5).await.is_err());
    }

    #[tokio::test]
    async fn bounded_body_unstuffs_and_rejects_excess_bytes() {
        assert_eq!(
            read_bounded_body(&mut &b"..a\r\n.\r\n"[..], 4)
                .await
                .unwrap(),
            b".a\r\n"
        );
        assert!(read_bounded_body(&mut &b"abc\r\n.\r\n"[..], 4)
            .await
            .is_err());
        assert!(read_bounded_body(&mut &b"abc\r\n"[..], 10).await.is_err());
    }

    #[test]
    fn uidl_lines_pair_a_number_with_a_uid() {
        assert_eq!(
            parse_uidl(b"1 abc\r\n2 def\r\nx y\r\n3\r\n 4 ghi extra\r\n"),
            [
                (1, "abc".to_string()),
                (2, "def".to_string()),
                (4, "ghi".to_string())
            ]
        );
        assert!(parse_uidl(b"").is_empty());
    }

    #[test]
    fn a_multiline_reply_loses_its_dot_stuffing_and_ends_at_a_lone_dot() {
        assert_eq!(unstuffed(b".\r\n"), None);
        assert_eq!(unstuffed(b".\n"), None);
        assert_eq!(unstuffed(b"..x\r\n"), Some(&b".x"[..]));
        assert_eq!(unstuffed(b"...\r\n"), Some(&b".."[..]));
        assert_eq!(unstuffed(b".x\r\n"), Some(&b".x"[..]));
        assert_eq!(unstuffed(b"\r\n"), Some(&b""[..]));
        assert_eq!(unstuffed(b"text"), Some(&b"text"[..]));
    }

    #[test]
    fn strip_crlf_drops_every_trailing_line_end() {
        assert_eq!(strip_crlf(b"+OK\r\n"), b"+OK");
        assert_eq!(strip_crlf(b"a\n\r\n"), b"a");
        assert_eq!(strip_crlf(b"\r\n"), b"");
        assert_eq!(strip_crlf(b"a\rb"), b"a\rb");
    }
}
