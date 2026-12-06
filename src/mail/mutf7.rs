//! IMAP's modified UTF-7 for mailbox names (RFC 3501 §5.1.3).
//!
//! Servers name mailboxes in US-ASCII, escaping everything else into a modified
//! BASE64 of UTF-16BE between `&` and `-`. So a Gmail label reaches us as
//! `&XfJSoGYfaAc-` and has to be shown as 已加星标 (issue #1). Two differences
//! from ordinary BASE64 matter: `,` replaces `/`, so that `/` stays available as
//! a hierarchy delimiter, and there is no `=` padding.
//!
//! Only *display* is decoded. The encoded form is the mailbox's real name on the
//! server — the string SELECT, APPEND, CREATE and the rest must be given — so it
//! is what Hylki stores and sends; [`encode`] exists for the one direction that
//! goes the other way, naming a new folder the user typed.
//!
//! Decoding is deliberately forgiving. A name that isn't valid modified UTF-7 —
//! because a server ignored the rule, or because it already speaks UTF-8 under
//! `UTF8=ACCEPT` — is passed through unchanged rather than mangled or rejected.

/// Whether a character in a decoded name must never reach a label (#80):
/// a control character (CR, LF, NUL…), a line or paragraph separator, which
/// Pango breaks a line on as well, or a bidi embedding, override or isolate,
/// which can reorder the text around it. Any of them would let a server-chosen
/// name pass itself off as another one.
pub(crate) fn is_spoofing_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
}

/// Whether a character is invisible and only there to make a name look like
/// another (#82, #87): a soft hyphen, the Mongolian vowel separator, a
/// zero-width space, a word joiner, the invisible math operators (function
/// application, times, separator, plus), a byte-order mark. They change
/// nothing a reader can see in a one-line name, so dropping them from a
/// shown name loses nothing. Kept: zero-width joiners and non-joiners, which
/// emoji sequences and Persian or Indic shaping need, and the tag characters
/// (U+E0000 block), which spell out subdivision flags such as Scotland's.
pub(crate) fn is_invisible_char(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}' | '\u{180E}' | '\u{200B}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}'
    )
}

/// A folder or label name as a label may show it (#80, #82): every
/// [`is_spoofing_char`] turned into a space, every [`is_invisible_char`]
/// dropped. For display only: the name the server knows, which every
/// request must use, is left as it is.
pub(crate) fn shown_name(name: &str) -> String {
    name.chars()
        .filter(|c| !is_invisible_char(*c))
        .map(|c| if is_spoofing_char(c) { ' ' } else { c })
        .collect()
}

/// Decode a mailbox name for display. Input that isn't valid modified UTF-7 is
/// returned as-is.
pub(crate) fn decode(name: &str) -> String {
    // Nothing to do for a name with no escapes, which is the overwhelmingly
    // common case (and every ASCII name).
    if !name.contains('&') {
        return name.to_string();
    }

    let bytes = name.as_bytes();
    let mut out = String::with_capacity(name.len());
    let mut i = 0;
    // Remember the next '-': a run of bare ampersands would otherwise scan
    // the whole remaining name for it on every one.
    let mut next_dash: Option<usize> = None;
    let mut no_more_dashes = false;
    while i < bytes.len() {
        if bytes[i] != b'&' {
            // Multi-byte input isn't modified UTF-7 at all, but copying it
            // through keeps a UTF-8 name intact instead of corrupting it.
            let rest = &name[i..];
            let ch = rest.chars().next().unwrap_or('\u{fffd}');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        // `&-` is a literal ampersand.
        if bytes.get(i + 1) == Some(&b'-') {
            out.push('&');
            i += 2;
            continue;
        }
        let dash = if no_more_dashes {
            None
        } else {
            match next_dash {
                Some(d) if d > i => Some(d),
                _ => {
                    let found = bytes[i + 1..]
                        .iter()
                        .position(|&b| b == b'-')
                        .map(|end| i + 1 + end);
                    next_dash = found;
                    if found.is_none() {
                        no_more_dashes = true;
                    }
                    found
                }
            }
        };
        match dash {
            Some(d) => {
                let run = &name[i + 1..d];
                match decode_run(run) {
                    Some(text) => {
                        out.push_str(&text);
                        i = d + 1;
                    }
                    // Not decodable: emit the `&` and carry on from the next
                    // character, so the rest of the name still gets a chance.
                    None => {
                        out.push('&');
                        i += 1;
                    }
                }
            }
            // Unterminated run — a name that simply contains an `&`.
            None => {
                out.push('&');
                i += 1;
            }
        }
    }
    out
}

/// Modified BASE64: `,` for `/`, no padding, and no stray bits after the last
/// whole character.
const MODIFIED_BASE64: base64::engine::GeneralPurpose = base64::engine::GeneralPurpose::new(
    &base64::alphabet::IMAP_MUTF7,
    base64::engine::general_purpose::NO_PAD
        .with_decode_padding_mode(base64::engine::DecodePaddingMode::RequireNone),
);

/// Decode one `&…-` run: modified BASE64 of UTF-16BE.
fn decode_run(run: &str) -> Option<String> {
    use base64::Engine;
    let bytes = MODIFIED_BASE64
        .decode(run)
        .ok()
        .filter(|b| !b.is_empty() && b.len() % 2 == 0)?;
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| u16::from_be_bytes(*p))
        .collect();
    String::from_utf16(&units).ok()
}

/// Encode a name the user typed into the form the server expects, so a folder
/// can be created with a non-ASCII name.
pub(crate) fn encode(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut pending: Vec<u16> = Vec::new();

    for ch in name.chars() {
        // Printable US-ASCII stands for itself; `&` has to be escaped.
        if ('\u{20}'..='\u{7e}').contains(&ch) {
            if !pending.is_empty() {
                push_run(&mut out, &pending);
                pending.clear();
            }
            if ch == '&' {
                out.push_str("&-");
            } else {
                out.push(ch);
            }
        } else {
            let mut buf = [0u16; 2];
            pending.extend_from_slice(ch.encode_utf16(&mut buf));
        }
    }
    if !pending.is_empty() {
        push_run(&mut out, &pending);
    }
    out
}

/// Append one `&…-` run for a stretch of non-ASCII characters.
fn push_run(out: &mut String, units: &[u16]) {
    use base64::Engine;
    let bytes: Vec<u8> = units.iter().flat_map(|u| u.to_be_bytes()).collect();
    out.push('&');
    out.push_str(&MODIFIED_BASE64.encode(bytes));
    out.push('-');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_gmail_labels_from_issue_1() {
        // Exactly the strings in the bug report.
        assert_eq!(decode("&XfJSoGYfaAc-"), "已加星标");
        assert_eq!(decode("&g0l6Pw-"), "草稿");
        assert_eq!(decode("&XfJTOZCuTvY-"), "已匹邮件");
        assert_eq!(decode("&V4NXPpCuTvY-"), "垃圾邮件");
    }

    #[test]
    fn leaves_plain_names_alone() {
        for name in ["INBOX", "Sent", "[Gmail]/All Mail", "Работа is not encoded"] {
            assert_eq!(decode(name), name);
        }
    }

    #[test]
    fn handles_ampersands_and_mixed_names() {
        // `&-` is the escape for a literal ampersand.
        assert_eq!(decode("R&-D"), "R&D");
        assert_eq!(decode("&-"), "&");
        // Encoded runs sit inside ordinary text and can repeat.
        assert_eq!(decode("Mail/&U,BTFw-/2026"), "Mail/台北/2026");
        assert_eq!(decode("&U,BTFw- and &U,BTFw-"), "台北 and 台北");
    }

    #[test]
    fn passes_through_anything_that_isnt_valid() {
        // A bare ampersand (server ignoring the rule) must not eat the rest of
        // the name, and a broken run must not be silently dropped.
        assert_eq!(decode("R&D"), "R&D");
        assert_eq!(decode("Tom & Jerry"), "Tom & Jerry");
        assert_eq!(decode("&!!!-"), "&!!!-");
        assert_eq!(decode("&"), "&");
        // A server speaking UTF8=ACCEPT sends the name already decoded.
        assert_eq!(decode("已加星标"), "已加星标");
    }

    #[test]
    fn flags_what_could_spoof_a_name_and_nothing_else() {
        for c in [
            '\0', '\n', '\r', '\u{7f}', '\u{85}', '\u{2028}', '\u{2029}', '\u{202A}',
            '\u{202E}', '\u{2066}', '\u{2069}',
        ] {
            assert!(is_spoofing_char(c), "{:?}", c);
        }
        for c in "Inbox äpfel 已加星标 עברית 😀 R&D".chars() {
            assert!(!is_spoofing_char(c), "{:?}", c);
        }
    }

    #[test]
    fn a_shown_name_keeps_what_a_reader_sees_and_nothing_else() {
        assert_eq!(shown_name("Inbox\u{2028}Spoof"), "Inbox Spoof");
        assert_eq!(shown_name("\u{202E}gpj.exe"), " gpj.exe");
        assert_eq!(shown_name("Pa\u{200B}y\u{2060}pal\u{FEFF}"), "Paypal");
        assert_eq!(shown_name("a\r\nb\0"), "a  b ");
        // #87: soft hyphen, Mongolian vowel separator, invisible operators.
        assert_eq!(
            shown_name("Pay\u{00AD}pal\u{180E}\u{2061}\u{2062}\u{2063}\u{2064}"),
            "Paypal"
        );
        // Ordinary text, joiners included, is left alone.
        for name in ["äpfel", "已加星标", "עברית", "👩\u{200D}💻", "می\u{200C}خواهم", "R&D"] {
            assert_eq!(shown_name(name), name);
        }
        // A subdivision flag is spelled with tag characters: kept whole.
        let scotland = "Trip 🏴\u{E0067}\u{E0062}\u{E0073}\u{E0063}\u{E0074}\u{E007F}";
        assert_eq!(shown_name(scotland), scotland);
    }

    #[test]
    fn encodes_what_the_server_expects() {
        assert_eq!(encode("已加星标"), "&XfJSoGYfaAc-");
        assert_eq!(encode("草稿"), "&g0l6Pw-");
        assert_eq!(encode("Mail/台北/2026"), "Mail/&U,BTFw-/2026");
        assert_eq!(encode("R&D"), "R&-D");
        assert_eq!(encode("Sent"), "Sent");
    }

    #[test]
    fn round_trips() {
        for name in [
            "已加星标",
            "Mail/台北/2026",
            "R&D",
            "INBOX",
            "Ärger",
            "emoji 🙂 folder",
            "Tom & Jerry",
        ] {
            assert_eq!(decode(&encode(name)), name, "round trip failed for {name}");
        }
    }

    #[test]
    fn survives_a_surrogate_pair() {
        // Outside the BMP, so UTF-16 needs two units — the case a naive decoder
        // that assumes one unit per character gets wrong.
        let encoded = encode("🙂");
        assert_eq!(decode(&encoded), "🙂");
        assert_eq!(encoded, "&2D3eQg-");
    }

    /// Each unterminated `&` used to scan the whole remaining name for a
    /// `-`, so a name full of bare ampersands was quadratic.
    #[test]
    fn many_unterminated_ampersands_are_not_quadratic() {
        let name = "&".repeat(400_000);
        let start = std::time::Instant::now();
        let out = decode(&name);
        let elapsed = start.elapsed();
        assert_eq!(out, name);
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "decode took {elapsed:?}"
        );
    }
}
