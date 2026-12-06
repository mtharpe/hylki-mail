//! Choose the one web destination that can be offered as an invitation action.

use mail_parser::{MimeHeaders, PartType};
use url::{Host, Url};

use super::{read_event, Invite, MAX_ICS};

#[derive(Debug)]
pub(super) enum EventUrlKind {
    General,
    Google,
    Teams,
}

impl EventUrlKind {
    fn select(&self, value: &str) -> Option<Url> {
        let url = provider_url(value)?;
        let host = url.host_str()?;
        let matches = match self {
            Self::General => true,
            Self::Google => host == "meet.google.com",
            Self::Teams => teams_host(host),
        };
        matches.then_some(url)
    }
}

pub(super) fn joinable(invite: &Invite) -> bool {
    !invite.cancelled && matches!(invite.method.as_str(), "" | "REQUEST" | "PUBLISH")
}

/// Read the retained event so links also work for invitations cached before
/// Join was introduced. An ambiguous higher-priority source stops selection.
pub(crate) fn join_url(invite: &Invite) -> Option<Url> {
    if !joinable(invite) || invite.ics.len() > MAX_ICS {
        return None;
    }
    let (_, _, event) = read_event(&invite.ics)?;
    if let Some(url) = unique(event.conference_urls.iter().filter_map(|s| https_url(s))).ok()? {
        return Some(url);
    }
    if let Some(url) = unique(
        event
            .event_urls
            .iter()
            .filter_map(|(kind, value)| kind.select(value)),
    )
    .ok()?
    {
        return Some(url);
    }
    if event.multiple_events {
        return None;
    }
    invite.body_meeting_url.as_deref().and_then(provider_url)
}

/// Recognize literal meeting URLs in inline plain text. The HTML alternative
/// may contain a label that looks like a URL but points somewhere else.
pub(super) fn body_url(message: &mail_parser::Message) -> Option<Url> {
    let mut urls = Vec::new();
    for pos in 0..message.text_body_count() {
        let Some(part) = message.text_part(pos) else {
            continue;
        };
        let PartType::Text(body) = &part.body else {
            continue;
        };
        if body.len() > MAX_ICS
            || part.attachment_name().is_some()
            || !part.content_type().is_some_and(|c| {
                c.ctype().eq_ignore_ascii_case("text")
                    && c.subtype().is_some_and(|s| s.eq_ignore_ascii_case("plain"))
            })
        {
            continue;
        }
        let own = crate::mail::quote::own_text(body);
        urls.extend(
            own.split_whitespace()
                .map(body_url_token)
                .filter_map(provider_url),
        );
    }
    unique(urls).ok().flatten()
}

fn body_url_token(word: &str) -> &str {
    // Delimiters explicitly mark where a URL ends. For a bare token,
    // treat a final sentence mark as prose. Internal and percent-encoded
    // punctuation stays in the URL, as do balanced parentheses.
    let word = word.strip_suffix([',', '.']).unwrap_or(word);
    for (left, right) in [('<', '>'), ('(', ')'), ('[', ']')] {
        if let Some(url) = word.strip_prefix(left).and_then(|s| s.strip_suffix(right)) {
            return url;
        }
    }
    // Outlook also writes a label immediately before its angle-delimited URL.
    if let Some((label, url)) = word.strip_suffix('>').and_then(|s| s.split_once('<')) {
        if !label.contains("://") && !label.contains('>') {
            return url;
        }
    }
    if let Some(url) = word.strip_suffix(')') {
        if word.matches(')').count() > word.matches('(').count() {
            return url;
        }
    }
    word
}

/// None is an empty source, Err is two different destinations.
fn unique(urls: impl IntoIterator<Item = Url>) -> Result<Option<Url>, ()> {
    let mut urls = urls.into_iter();
    let Some(first) = urls.next() else {
        return Ok(None);
    };
    if urls.any(|url| url != first) {
        return Err(());
    }
    Ok(Some(first))
}

fn https_url(value: &str) -> Option<Url> {
    let value = value.trim();
    let (scheme, rest) = value.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if !scheme.eq_ignore_ascii_case("https")
        || authority.is_empty()
        || authority.contains('@')
        || value.contains(['\\', '<', '>', '"'])
        || value.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let url = Url::parse(value).ok()?;
    // A conference can be self-hosted on a named host. IP literals and local
    // hostnames are left to the ordinary message links.
    let Host::Domain(host) = url.host()? else {
        return None;
    };
    if url.port().is_some()
        || !host.contains('.')
        || host.ends_with('.')
        || host.ends_with(".local")
        || host.ends_with(".localhost")
    {
        return None;
    }
    Some(url)
}

/// General event URLs and prose need evidence of a meeting endpoint, since
/// those sources also carry calendar permalinks, help and download pages.
fn provider_url(value: &str) -> Option<Url> {
    let url = https_url(value)?;
    let host = url.host_str()?;
    let path = url.path();
    let under = |domain: &str| {
        host == domain || host.strip_suffix(domain).is_some_and(|p| p.ends_with('.'))
    };
    let has_room = |prefix: &str| {
        path.strip_prefix(prefix)
            .and_then(|rest| rest.split('/').next())
            .is_some_and(|room| !room.is_empty())
    };
    let recognized = if host == "meet.google.com" {
        let code = path.trim_matches('/');
        let mut parts = code.split('-');
        [3, 4, 3].into_iter().all(|len| {
            parts
                .next()
                .is_some_and(|s| s.len() == len && s.bytes().all(|b| b.is_ascii_lowercase()))
        }) && parts.next().is_none()
    } else if under("zoom.us") {
        zoom_id(path, "/j/") || zoom_id(path, "/w/") || has_room("/my/")
    } else if under("zoomgov.com") {
        zoom_id(path, "/j/")
    } else if teams_host(host) {
        has_room("/l/meetup-join/")
            || (matches!(host, "teams.microsoft.com" | "teams.live.com") && has_room("/meet/"))
    } else if under("webex.com") {
        has_room("/meet/") || has_room("/join/") || webex_meeting_id(&url)
    } else {
        false
    };
    recognized.then_some(url)
}

fn zoom_id(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix).is_some_and(|rest| {
        let id = rest.strip_suffix('/').unwrap_or(rest);
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
    })
}

fn teams_host(host: &str) -> bool {
    matches!(
        host,
        "teams.microsoft.com" | "teams.live.com" | "teams.microsoft.us" | "dod.teams.microsoft.us"
    )
}

fn webex_meeting_id(url: &Url) -> bool {
    let Some(site) = url
        .path()
        .strip_prefix('/')
        .and_then(|path| path.strip_suffix("/j.php"))
    else {
        return false;
    };
    if site.is_empty() || !site.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return false;
    }
    let mut ids = url.query_pairs().filter(|(key, _)| key == "MTID");
    ids.next()
        .is_some_and(|(_, id)| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()))
        && ids.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail::invite::{detect_raw, parse};

    const MEET: &str = "https://meet.google.com/abc-defg-hij";
    const ZOOM: &str = "https://company.zoom.us/j/123456789?pwd=test";

    fn calendar(properties: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:one\r\n{properties}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n")
    }

    fn message(properties: &str, body_type: &str, body: &str) -> Invite {
        let ics = calendar(properties);
        let raw = format!(
            "MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=test\r\n\r\n\
             --test\r\nContent-Type: {body_type}\r\n\r\n{body}\r\n\
             --test\r\nContent-Type: text/calendar\r\n\r\n{ics}--test--\r\n"
        );
        detect_raw(raw.as_bytes()).unwrap()
    }

    #[test]
    fn folded_conference_takes_priority_and_duplicate_destinations_count_once() {
        let invite = parse(&calendar(&format!(
            "URL:{ZOOM}\r\nCONFERENCE;VALUE=URI;LABEL=\"Video: work\":https://video.example/ro\r\n om?q=1&code=2\r\n\
             CONFERENCE:https://VIDEO.example:443/room?q=1&code=2"
        )))
        .unwrap();
        assert_eq!(
            join_url(&invite).unwrap().as_str(),
            "https://video.example/room?q=1&code=2"
        );
    }

    #[test]
    fn conflicting_calendar_links_suppress_join_and_only_the_first_event_is_used() {
        let invite = message(
            &format!("CONFERENCE:{MEET}\r\nCONFERENCE:{ZOOM}"),
            "text/plain",
            MEET,
        );
        assert!(join_url(&invite).is_none());

        let invite = parse(&calendar(&format!(
            "BEGIN:VALARM\r\nCONFERENCE:{ZOOM}\r\nEND:VALARM\r\nURL:{MEET}\r\n\
             END:VEVENT\r\nBEGIN:VEVENT\r\nUID:two\r\nCONFERENCE:{ZOOM}"
        )))
        .unwrap();
        assert_eq!(join_url(&invite).unwrap().as_str(), MEET);
    }

    #[test]
    fn untrusted_or_missing_links_suppress_join() {
        for value in [
            "",
            "http://meet.google.com/abc-defg-hij",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https:///meet.google.com/abc-defg-hij",
            "https://user@meet.google.com/abc-defg-hij",
            "https://meet.google.com:444/abc-defg-hij",
            "https://meet.google.com/abc defg-hij",
            "https://127.0.0.1/meeting",
        ] {
            let invite = parse(&calendar(&format!("CONFERENCE:{value}"))).unwrap();
            assert!(join_url(&invite).is_none(), "{value}");
        }
        for value in [
            "https://meet.google.com.evil.example/abc-defg-hij",
            "https://meet.google.com/",
            "https://zoom.us/download",
            "https://example.com/register",
        ] {
            let invite = message(&format!("URL:{value}"), "text/plain", value);
            assert!(join_url(&invite).is_none(), "{value}");
        }
    }

    #[test]
    fn body_fallback_is_unique_plain_text_outside_history_and_signature() {
        let invite = message(
            "",
            "text/plain",
            &format!("Join: <{MEET}>\r\n{MEET}\r\n> {ZOOM}\r\n-- \r\n{ZOOM}"),
        );
        assert_eq!(join_url(&invite).unwrap().as_str(), MEET);
        let cached: Invite =
            serde_json::from_str(&serde_json::to_string(&invite).unwrap()).unwrap();
        assert_eq!(join_url(&cached).unwrap().as_str(), MEET);
        let invite = message("", "text/plain", &format!("{MEET}\r\n{ZOOM}"));
        assert!(join_url(&invite).is_none());
        let invite = message(
            "",
            "text/html",
            &format!("<a href='https://example.com/'>{MEET}</a>"),
        );
        assert!(join_url(&invite).is_none());
    }

    #[test]
    fn body_urls_exclude_prose_punctuation_and_preserve_query_data() {
        for (body, expected) in [
            (
                "Join https://zoom.us/j/123?pwd=abc, then wait.",
                "https://zoom.us/j/123?pwd=abc",
            ),
            (
                "Join https://teams.microsoft.com/meet/123.",
                "https://teams.microsoft.com/meet/123",
            ),
            (
                "Join https://example.webex.com/meet/room)",
                "https://example.webex.com/meet/room",
            ),
            (
                "Join (https://example.webex.com/meet/room).",
                "https://example.webex.com/meet/room",
            ),
            (
                "Join <https://zoom.us/j/123?pwd=a,b.>, then wait.",
                "https://zoom.us/j/123?pwd=a,b.",
            ),
            (
                "Join https://zoom.us/j/123?pwd=a%2Cb%2E%29.",
                "https://zoom.us/j/123?pwd=a%2Cb%2E%29",
            ),
            (
                "Join https://zoom.us/j/123?pwd=a,b(c)",
                "https://zoom.us/j/123?pwd=a,b(c)",
            ),
        ] {
            let invite = message("", "text/plain", body);
            assert_eq!(join_url(&invite).unwrap().as_str(), expected, "{body}");
        }
    }

    #[test]
    fn supported_provider_formats_from_plain_text() {
        for (label, url) in [
            (
                "Join the meeting",
                "https://teams.microsoft.com/l/meetup-join/19%3ameeting%40thread.v2/0",
            ),
            (
                "Webex",
                "https://example.webex.com/example/j.php?MTID=m0123456789abcdef",
            ),
            ("Webinar", "https://example.zoom.us/w/123456789?tk=example"),
            ("Government Zoom", "https://example.zoomgov.com/j/123456789"),
            (
                "GCC High",
                "https://teams.microsoft.us/l/meetup-join/19%3ameeting%40thread.v2/0",
            ),
            (
                "DoD",
                "https://dod.teams.microsoft.us/l/meetup-join/19%3ameeting%40thread.v2/0",
            ),
        ] {
            let invite = message("", "text/plain", &format!("{label}<{url}>"));
            assert_eq!(join_url(&invite).unwrap().as_str(), url, "{label}");
        }
    }

    #[test]
    fn vendor_properties_require_their_provider_and_conflict_with_event_urls() {
        let teams = "https://teams.microsoft.com/l/meetup-join/19%3ameeting%40thread.v2/0";
        for (name, url) in [
            ("X-GOOGLE-CONFERENCE", MEET),
            ("X-MICROSOFT-SKYPETEAMSMEETINGURL", teams),
        ] {
            let invite = parse(&calendar(&format!("{name}:{url}"))).unwrap();
            assert_eq!(join_url(&invite).unwrap().as_str(), url);
            let invite = parse(&calendar(&format!("{name}:{url}\r\nURL:{ZOOM}"))).unwrap();
            assert!(join_url(&invite).is_none());
            let invite = parse(&calendar(&format!("{name}:{ZOOM}"))).unwrap();
            assert!(join_url(&invite).is_none());
        }
    }

    #[test]
    fn added_patterns_reject_lookalikes_nonmeeting_paths_and_conflicts() {
        for url in [
            "https://zoomgov.com.evil.example/j/123",
            "https://zoom.us/w/register",
            "https://evil.teams.microsoft.us/l/meetup-join/room",
            "https://teams.microsoft.us/download",
            "http://dod.teams.microsoft.us/l/meetup-join/room",
            "https://example.webex.com/example/j.php?track=abc",
            "https://example.webex.com/example/help/j.php?MTID=m123",
            "https://user@example.zoomgov.com/j/123",
            "https://evil.example<https://zoomgov.com/j/123>",
        ] {
            let invite = message("", "text/plain", &format!("Join<{url}>"));
            assert!(join_url(&invite).is_none(), "{url}");
        }
        let invite = message(
            "",
            "text/plain",
            &format!("Meet<{MEET}> Zoom<https://zoomgov.com/j/123>"),
        );
        assert!(join_url(&invite).is_none());
    }

    #[test]
    fn calendar_url_beats_body_and_is_available_in_legacy_cache() {
        let invite = message(&format!("URL:{ZOOM}"), "text/plain", MEET);
        assert_eq!(join_url(&invite).unwrap().as_str(), ZOOM);
        let old: Invite = serde_json::from_value(serde_json::json!({
            "method": "REQUEST",
            "ics": calendar(&format!("URL:{ZOOM}"))
        }))
        .unwrap();
        assert_eq!(join_url(&old).unwrap().as_str(), ZOOM);
    }

    #[test]
    fn replies_counterproposals_and_cancellations_have_no_join_action() {
        let mut invite = parse(&calendar(&format!("URL:{MEET}"))).unwrap();
        for method in ["CANCEL", "REPLY", "COUNTER"] {
            invite.method = method.into();
            assert!(join_url(&invite).is_none());
        }
        invite.method = "REQUEST".into();
        invite.cancelled = true;
        assert!(join_url(&invite).is_none());
    }
}
