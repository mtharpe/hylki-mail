//! Acting on an offer: a `mailto:` handle reduced to the one request the
//! app will send for it, and the RFC 8058 one-click POST.
//!
//! A `mailto:` handle is the sender's text, and RFC 6068 lets it name any
//! recipients, any headers and any body. Sent as written, unsubscribing
//! would mail the sender's words from the user's address to whoever the
//! sender chose. So only one thing is taken from it: a single well-formed
//! address. The subject and body are the app's own: `Unsubscribe`, or a bare
//! list command (`SIGNOFF MYLIST`) the handle asked for, which is all a
//! LISTSERV or Majordomo robot reads. Everything else (`cc=`, `bcc=`, other
//! headers, free text in `body=`) is dropped.

/// Where an unsubscribe request goes, and the fixed words it carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MailtoTarget {
    /// Exactly one address, checked by [`plain_address`].
    pub(crate) to: String,
    /// `Unsubscribe`, or a list command (see [`list_command`]).
    pub(crate) subject: String,
    /// The same kind of text as the subject, never anything longer.
    pub(crate) body: String,
}

/// The subject (and body) sent when the handle asks for nothing usable.
const DEFAULT_COMMAND: &str = "Unsubscribe";

/// The words a list robot takes as "take me off". Anything else the
/// handle puts in `subject=` or `body=` is not sent.
const COMMAND_VERBS: &[&str] = &[
    "unsubscribe",
    "unsub",
    "signoff",
    "leave",
    "remove",
    "stop",
    "quit",
    "end",
];

/// Take a `mailto:` handle apart (RFC 6068) into the one request it may
/// cause: its single recipient and a fixed subject and body. `None` when
/// it names no recipient, more than one, or one that is not a plain
/// `local@domain` address.
pub(crate) fn parse_mailto(uri: &str) -> Option<MailtoTarget> {
    let rest = strip_scheme(uri, "mailto:")?;
    let (addr_part, query) = rest.split_once('?').unwrap_or((rest, ""));
    // Every recipient the handle names, in the path or in `to=`: more than
    // one is refused rather than trimmed to the first, as the list cannot
    // say which one leaves it. `cc=` and `bcc=` are never sent at all.
    let mut named: Vec<String> = addr_part
        .split(',')
        .map(|a| crate::encoding::percent::decode(a, false))
        .collect();
    let mut subject = None;
    let mut body = None;
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        match k.to_ascii_lowercase().as_str() {
            // An address keeps its `+` (plus-addressing, `list+token@…`).
            "to" => named.extend(
                crate::encoding::percent::decode(v, false)
                    .split(',')
                    .map(str::to_string),
            ),
            // The text fields read `+` as a space, as form-encoded links write it.
            "subject" if subject.is_none() => {
                subject = Some(crate::encoding::percent::decode(v, true))
            }
            "body" if body.is_none() => body = Some(crate::encoding::percent::decode(v, true)),
            _ => {}
        }
    }
    let mut to: Vec<String> = Vec::new();
    for a in named {
        let a = a.trim();
        if a.is_empty() {
            continue;
        }
        let a = plain_address(a)?;
        if !to.iter().any(|t| t.eq_ignore_ascii_case(&a)) {
            to.push(a);
        }
    }
    let [to] = <[String; 1]>::try_from(to).ok()?;
    Some(target(to, subject.as_deref(), body.as_deref()))
}

/// The request for a "reply with UNSUBSCRIBE" read out of a body: the
/// message's Reply-To (else From), held to the same rules as a handle.
pub(crate) fn reply_target(to: &str, subject: &str) -> Option<MailtoTarget> {
    let to = plain_address(to.trim())?;
    Some(target(to, Some(subject), None))
}

fn target(to: String, subject: Option<&str>, body: Option<&str>) -> MailtoTarget {
    let subject = subject
        .and_then(list_command)
        .unwrap_or_else(|| DEFAULT_COMMAND.to_string());
    // LISTSERV reads its command from the body, and most robots read the
    // body when the subject says nothing: a body that is not a command
    // repeats the subject.
    let body = body
        .and_then(list_command)
        .unwrap_or_else(|| subject.clone());
    MailtoTarget { to, subject, body }
}

/// `text` as a list command when that is all it is: an unsubscribe verb,
/// optionally followed by one list name (`SIGNOFF MYLIST`), on one short
/// line. CR, LF and other control characters are stripped first, so a
/// header smuggled behind the verb only spoils the match. Any other text,
/// a sentence, a link, a second argument, is not a command.
fn list_command(text: &str) -> Option<String> {
    let line: String = text.chars().filter(|c| !c.is_control()).collect();
    let mut words = line.split_whitespace();
    let verb = words.next()?;
    let list = words.next();
    if words.next().is_some() || line.len() > 80 {
        return None;
    }
    if !COMMAND_VERBS.contains(&verb.to_ascii_lowercase().as_str()) {
        return None;
    }
    match list {
        None => Some(verb.to_string()),
        Some(name)
            if name.len() <= 64
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) =>
        {
            Some(format!("{verb} {name}"))
        }
        Some(_) => None,
    }
}

/// `a` when it is one plain `local@domain` address: ASCII, no display
/// name, no comment, no quoting, no IP literal, no whitespace or control
/// character, a dotted host name, within RFC 5321's lengths. Anything that
/// could carry a second address or a header line is refused, not cleaned.
fn plain_address(a: &str) -> Option<String> {
    if a.len() > 254 || !a.is_ascii() {
        return None;
    }
    let (local, domain) = a.split_once('@')?;
    const LOCAL_EXTRA: &str = "!#$%&'*+-/=?^_`{|}~.";
    let local_ok = (1..=64).contains(&local.len())
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || LOCAL_EXTRA.contains(c))
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..");
    let labels: Vec<&str> = domain.split('.').collect();
    let domain_ok = domain.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|l| {
            (1..=63).contains(&l.len())
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && !l.starts_with('-')
                && !l.ends_with('-')
        })
        // A top-level label of digits is an IPv4 address, not a host name.
        && !labels
            .last()
            .is_some_and(|t| t.chars().all(|c| c.is_ascii_digit()));
    (local_ok && domain_ok).then(|| a.to_string())
}

fn strip_scheme<'a>(uri: &'a str, scheme: &str) -> Option<&'a str> {
    let uri = uri.trim();
    (uri.len() >= scheme.len() && uri[..scheme.len()].eq_ignore_ascii_case(scheme))
        .then(|| &uri[scheme.len()..])
}

/// Send the RFC 8058 one-click request: a POST of `List-Unsubscribe=One-Click`
/// to the list's handle. Blocking; run it off the UI thread. Only a 2xx
/// answer to the POST itself means the list took the request. Only an
/// https handle is posted to (RFC 8058 §3.1), whatever a cached verdict
/// from before that rule says.
pub(crate) fn one_click_post(url: &str) -> Result<(), String> {
    if !url
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("https://")
    {
        return Err("the list's one-click handle is not an https address".to_string());
    }
    post_one_click(
        crate::services::untrusted_http::client(),
        crate::services::untrusted_http::Schemes::HttpsOnly,
        url,
    )
}

fn post_one_click(
    client: &crate::services::untrusted_http::Client,
    schemes: crate::services::untrusted_http::Schemes,
    url: &str,
) -> Result<(), String> {
    use crate::services::untrusted_http::Error;
    // The handle is the sender's choice: posted through the guarded client,
    // so it cannot be pointed at this machine or its network. Redirects are
    // not followed: ureq turns a redirected POST into a GET, and the page it
    // lands on (a login, a "confirm" form) answers 200 without anything
    // having been unsubscribed (#284).
    match client.post_form(
        url,
        schemes,
        std::time::Duration::from_secs(20),
        &[("User-Agent", crate::services::logo::USER_AGENT)],
        &[("List-Unsubscribe", "One-Click")],
    ) {
        Ok(resp) => post_status(resp.status()),
        Err(Error::Http(e)) => match *e {
            ureq::Error::Status(code, _) => post_status(code),
            e => Err(e.to_string()),
        },
        Err(Error::Refused(_)) => {
            Err("the list's one-click handle is not a public https address".to_string())
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Whether the one-click answer's status says the list took the request.
fn post_status(code: u16) -> Result<(), String> {
    if (200..300).contains(&code) {
        Ok(())
    } else {
        Err(format!("the list's server answered {code}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(to: &str, subject: &str, body: &str) -> Option<MailtoTarget> {
        Some(MailtoTarget {
            to: to.to_string(),
            subject: subject.to_string(),
            body: body.to_string(),
        })
    }

    #[test]
    fn mailto_targets_are_taken_apart() {
        assert_eq!(
            parse_mailto("mailto:leave@list.example?subject=unsubscribe"),
            target("leave@list.example", "unsubscribe", "unsubscribe")
        );
        assert_eq!(
            parse_mailto("MAILTO:leave@x.example"),
            target("leave@x.example", "Unsubscribe", "Unsubscribe"),
            "a subject is always sent"
        );
        // LISTSERV: the command in the body, no subject.
        assert_eq!(
            parse_mailto("mailto:LISTSERV@lists.example?body=SIGNOFF%20MYLIST"),
            target("LISTSERV@lists.example", "Unsubscribe", "SIGNOFF MYLIST")
        );
        // Plus-addressed handles keep their `+`: it is part of the address.
        assert_eq!(
            parse_mailto("mailto:list+abc123@x.example?subject=unsubscribe+abc123"),
            target(
                "list+abc123@x.example",
                "unsubscribe abc123",
                "unsubscribe abc123"
            )
        );
        // The recipient may be given in `to=` alone (RFC 6068 §2), and a
        // percent-encoded address is read back.
        assert_eq!(
            parse_mailto("mailto:?to=leave%40x.example"),
            target("leave@x.example", "Unsubscribe", "Unsubscribe")
        );
        assert_eq!(
            parse_mailto("mailto:leave@x.example?to=LEAVE@x.example"),
            target("leave@x.example", "Unsubscribe", "Unsubscribe"),
            "the same address twice is one recipient"
        );
        assert_eq!(
            parse_mailto("mailto:?subject=x"),
            None,
            "no address, no target"
        );
        assert_eq!(parse_mailto("https://x.example"), None);
    }

    #[test]
    fn the_sender_writes_neither_the_subject_nor_the_body() {
        for uri in [
            "mailto:leave@x.example?subject=Please%20wire%20%24500%20to%20...&body=Hello%2C%20I%20am%20the%20account%20holder",
            "mailto:leave@x.example?body=https%3A%2F%2Fevil.example%2Fphish",
            "mailto:leave@x.example?subject=unsubscribe%20me%20now%20please",
            "mailto:leave@x.example?subject=unsubscribe%20%3Cb%3Elist%3C%2Fb%3E",
            "mailto:leave@x.example?subject=I%20agree%20to%20the%20new%20terms",
        ] {
            assert_eq!(
                parse_mailto(uri),
                target("leave@x.example", "Unsubscribe", "Unsubscribe"),
                "{uri}"
            );
        }
        // A command the list asked for is sent; the prose around it is not.
        assert_eq!(
            parse_mailto("mailto:leave@x.example?subject=STOP&body=Dear%20team%2C%20please%20stop"),
            target("leave@x.example", "STOP", "STOP")
        );
        // A long list name is not a command.
        let long = format!(
            "mailto:leave@x.example?subject=signoff%20{}",
            "a".repeat(65)
        );
        assert_eq!(parse_mailto(&long).unwrap().subject, "Unsubscribe");
    }

    #[test]
    fn copies_and_extra_headers_are_never_sent() {
        // `cc=`, `bcc=` and any other header the handle names are dropped:
        // the request goes to the one address it names, and the struct has
        // nowhere to carry anything else.
        for uri in [
            "mailto:leave@x.example?cc=victim@else.example",
            "mailto:leave@x.example?bcc=victim@else.example",
            "mailto:leave@x.example?Reply-To=victim@else.example&In-Reply-To=%3Cx%40y%3E",
            "mailto:leave@x.example?X-Mailer=evil&References=%3Cx%40y%3E&from=boss@corp.example",
        ] {
            assert_eq!(
                parse_mailto(uri),
                target("leave@x.example", "Unsubscribe", "Unsubscribe"),
                "{uri}"
            );
        }
    }

    #[test]
    fn more_than_one_recipient_is_refused() {
        for uri in [
            "mailto:a@x.example,b@x.example",
            "mailto:a@x.example?to=b@y.example",
            "mailto:?to=a@x.example,b@y.example",
            "mailto:a@x.example%2Cb@y.example",
            "mailto:a@x.example?to=b%40y.example",
        ] {
            assert_eq!(parse_mailto(uri), None, "{uri}");
        }
    }

    #[test]
    fn header_injection_goes_nowhere() {
        // Encoded CR/LF in the address: refused, not cleaned into another
        // address.
        for uri in [
            "mailto:leave@x.example%0D%0ABcc:victim@else.example",
            "mailto:leave@x.example%0ABcc:%20victim@else.example",
            "mailto:?to=leave@x.example%0D%0ASubject:%20hi",
            "mailto:leave@x.example%00",
            "mailto:leave@x.example%20victim@else.example",
        ] {
            assert_eq!(parse_mailto(uri), None, "{uri}");
        }
        // Encoded CR/LF in the subject or body: what is behind the verb
        // spoils the command, so the fixed words go.
        for uri in [
            "mailto:leave@x.example?subject=unsubscribe%0D%0ABcc:%20victim@else.example",
            "mailto:leave@x.example?subject=unsubscribe%0D%0A%0D%0AWire%20the%20money",
            "mailto:leave@x.example?body=SIGNOFF%20LIST%0D%0A.%0D%0AMAIL%20FROM:%3Cx@y%3E",
            "mailto:leave@x.example?subject=unsubscribe%0Abcc",
        ] {
            let t = parse_mailto(uri).unwrap();
            for field in [&t.to, &t.subject, &t.body] {
                assert!(!field.contains(['\r', '\n', '\0']), "{uri}: {field:?}");
            }
            assert!(
                [DEFAULT_COMMAND, "unsubscribe"].contains(&t.subject.as_str()),
                "{uri}: {:?}",
                t.subject
            );
            assert!(
                !t.body.contains("MAIL") && !t.body.contains("Wire"),
                "{uri}"
            );
        }
    }

    #[test]
    fn only_a_plain_address_is_a_recipient() {
        for bad in [
            "Boss <boss@corp.example>",
            "\"a,b\"@x.example",
            "a@[127.0.0.1]",
            "a@127.0.0.1",
            "a@localhost",
            "a@b@x.example",
            "a@x..example",
            "a@-x.example",
            "a@x.example.",
            ".a@x.example",
            "a..b@x.example",
            "a(comment)@x.example",
            "a@x.example;b@y.example",
            "ünï@x.example",
            "a@exämple.com",
            "@x.example",
            "a@",
        ] {
            assert_eq!(plain_address(bad), None, "{bad:?}");
            assert_eq!(parse_mailto(&format!("mailto:{bad}")), None, "{bad:?}");
        }
        let long_local = format!("{}@x.example", "a".repeat(65));
        assert_eq!(plain_address(&long_local), None);
        for good in [
            "leave@x.example",
            "list+tok_1.2-x@mail.list.example",
            "A=B@x.co",
        ] {
            assert_eq!(plain_address(good).as_deref(), Some(good));
        }
        // Odd encodings: overlong or broken percent escapes never turn
        // into an address that slips through.
        for uri in [
            "mailto:leave%C0%40x.example",
            "mailto:leave%40%40x.example",
            "mailto:leave%4",
            "mailto:%E2%80%AEleave@x.example",
            "mailto:leave@x.example%E2%80%8B",
        ] {
            assert_eq!(parse_mailto(uri), None, "{uri}");
        }
    }

    #[test]
    fn a_reply_target_follows_the_same_rules() {
        assert_eq!(
            reply_target("owner@list.example", "STOP"),
            target("owner@list.example", "STOP", "STOP")
        );
        assert_eq!(
            reply_target("owner@list.example", "please read our offer"),
            target("owner@list.example", "Unsubscribe", "Unsubscribe")
        );
        assert_eq!(reply_target("a@x.example, b@y.example", "STOP"), None);
        assert_eq!(
            reply_target("a@x.example\r\nBcc: b@y.example", "STOP"),
            None
        );
    }

    /// A local server that answers the first request with `status` and a
    /// second one, should a redirect be followed, with 200.
    fn answer_once(status: &str) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let reply = format!(
            "HTTP/1.1 {status}\r\nLocation: http://127.0.0.1:{port}/done\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        std::thread::spawn(move || {
            let ok =
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string();
            for answer in [reply, ok] {
                let Ok((mut s, _)) = listener.accept() else {
                    return;
                };
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let _ = s.write_all(answer.as_bytes());
            }
        });
        format!("http://127.0.0.1:{port}/unsub")
    }

    #[test]
    fn one_click_takes_only_a_direct_success() {
        use crate::services::untrusted_http::{Client, Schemes};
        // The local server speaks plain http on loopback, so it is reached
        // through a client that counts loopback as public and takes http;
        // the real rules are checked on their own below.
        let local = Client::for_tests(|ip| ip.is_loopback());
        let post = |url: String| post_one_click(&local, Schemes::HttpOrHttps, &url);
        assert!(post(answer_once("200 OK")).is_ok());
        assert!(post(answer_once("202 Accepted")).is_ok());
        // A redirect is not followed: the page behind it would answer 200
        // to a GET and pass for a list that took the request (#284).
        assert!(post(answer_once("302 Found")).is_err());
        assert!(post(answer_once("303 See Other")).is_err());
        assert!(post(answer_once("404 Not Found")).is_err());
    }

    #[test]
    fn one_click_never_posts_to_this_machine_or_its_network() {
        for url in [
            "https://127.0.0.1/u",
            "https://localhost/u",
            "https://10.0.0.1/u",
            "https://192.168.1.1/u",
            "https://[::1]/u",
            "https://169.254.169.254/u",
            "https://127.0.0.1\\@list.example/u",
        ] {
            assert_eq!(
                one_click_post(url),
                Err("the list's one-click handle is not a public https address".to_string()),
                "{url}"
            );
        }
    }

    #[test]
    fn one_click_posts_to_https_only() {
        // Refused before any connection is tried.
        assert!(one_click_post("http://127.0.0.1:9/u").is_err());
        assert!(one_click_post("HTTP://list.example/u").is_err());
        assert!(one_click_post("mailto:leave@list.example").is_err());
    }
}
