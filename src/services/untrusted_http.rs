//! The one way to fetch a URL somebody else chose: a message's markup, a
//! sender's home page or BIMI record, a list's unsubscribe handle.
//!
//! Without a guard such a URL makes the app probe this machine and its
//! network (a router's admin page, a local daemon, a cloud metadata
//! service) on behalf of whoever sent the mail. Three layers keep it out:
//!
//! 1. The URL is parsed once, by `url::Url` (the parser ureq itself uses),
//!    and its *parsed* host is checked: a bare address must be public, and
//!    `localhost` names are refused. A hand-rolled split of the string would
//!    read `http://127.0.0.1\@img.example/` as a visit to `img.example`;
//!    the WHATWG parser reads it, as ureq does, as one to `127.0.0.1`.
//! 2. Redirects are never followed by ureq: [`Client::get`] takes each hop
//!    itself and checks it like the first URL.
//! 3. The agent's resolver drops every non-public address it is answered
//!    with, so the address that was checked is the address connected to:
//!    there is no second lookup a rebinding DNS server could answer
//!    differently. ureq resolves bare addresses through it as well, so this
//!    layer alone would refuse a private target; the others make the refusal
//!    early and explicit.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use url::{Host, Url};

/// How many redirects one fetch may follow. A loop ends at the last hop.
pub(crate) const MAX_HOPS: usize = 5;

/// Which schemes a fetch, and every hop of it, may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Schemes {
    /// Pictures in mail: plenty are still served over plain http.
    HttpOrHttps,
    /// Logos, BIMI and one-click unsubscribe.
    HttpsOnly,
}

/// Why a guarded fetch came to nothing.
#[derive(Debug)]
pub(crate) enum Error {
    /// The URL, or a redirect, is not one the guard lets through.
    Refused(&'static str),
    /// More than [`MAX_HOPS`] redirects.
    TooManyRedirects,
    /// The fetch's one deadline passed, redirects and all.
    TimedOut,
    /// What ureq said: a status it does not count as success, or a transport
    /// failure (a resolver that had only private addresses to offer among
    /// them).
    Http(Box<ureq::Error>),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Refused(why) => write!(f, "refused: {why}"),
            Error::TooManyRedirects => write!(f, "gave up after {MAX_HOPS} redirects"),
            Error::TimedOut => write!(f, "timed out"),
            Error::Http(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

type Lookup = dyn Fn(&str) -> io::Result<Vec<SocketAddr>> + Send + Sync;

/// The resolver the agent connects through: whatever the lookup answers,
/// minus every address `allowed` refuses. Nothing left is an error, so ureq
/// never opens a socket to a refused address.
struct PublicOnly {
    lookup: Arc<Lookup>,
    allowed: fn(IpAddr) -> bool,
}

impl ureq::Resolver for PublicOnly {
    fn resolve(&self, netloc: &str) -> io::Result<Vec<SocketAddr>> {
        let kept: Vec<SocketAddr> = (self.lookup)(netloc)?
            .into_iter()
            .filter(|addr| (self.allowed)(addr.ip()))
            .collect();
        if kept.is_empty() {
            tracing::debug!("untrusted fetch: {netloc} has no public address");
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the host has no public address",
            ));
        }
        Ok(kept)
    }
}

/// An HTTP agent for untrusted URLs. Use [`client`]; tests build their own
/// with a different notion of "public" and a fake DNS.
pub(crate) struct Client {
    agent: ureq::Agent,
    allowed: fn(IpAddr) -> bool,
}

/// The app's one guarded client.
pub(crate) fn client() -> &'static Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        Client::build(
            public_ip,
            Arc::new(|netloc: &str| netloc.to_socket_addrs().map(Iterator::collect)),
        )
    })
}

impl Client {
    fn build(allowed: fn(IpAddr) -> bool, lookup: Arc<Lookup>) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            // Every hop is checked by `get`; ureq would follow a public URL's
            // redirect to this machine.
            .redirects(0)
            // No proxy (none is set, and the environment's is not read): the
            // resolver has to see the real target.
            .resolver(PublicOnly { lookup, allowed })
            .build();
        Client { agent, allowed }
    }

    /// A client for tests elsewhere in the app that talk to a local server:
    /// `allowed` says which addresses count as public, DNS is the system's.
    #[cfg(test)]
    pub(crate) fn for_tests(allowed: fn(IpAddr) -> bool) -> Self {
        Client::build(
            allowed,
            Arc::new(|netloc: &str| netloc.to_socket_addrs().map(Iterator::collect)),
        )
    }

    /// `url` parsed, if the guard lets it through.
    pub(crate) fn parse(&self, url: &str, schemes: Schemes) -> Result<Url, Error> {
        let url = Url::parse(url.trim()).map_err(|_| Error::Refused("not a URL"))?;
        self.check(&url, schemes)?;
        Ok(url)
    }

    /// Whether this parsed URL may be requested: its scheme, and a host that
    /// is a public address or a name other than `localhost`'s. A name's
    /// addresses are checked by the resolver, when it is connected to.
    pub(crate) fn check(&self, url: &Url, schemes: Schemes) -> Result<(), Error> {
        match (url.scheme(), schemes) {
            ("https", _) | ("http", Schemes::HttpOrHttps) => {}
            _ => return Err(Error::Refused("scheme")),
        }
        match url.host() {
            None => Err(Error::Refused("no host")),
            Some(Host::Ipv4(v4)) if (self.allowed)(IpAddr::V4(v4)) => Ok(()),
            Some(Host::Ipv6(v6)) if (self.allowed)(IpAddr::V6(v6)) => Ok(()),
            Some(Host::Ipv4(_) | Host::Ipv6(_)) => Err(Error::Refused("non-public address")),
            Some(Host::Domain(name)) => {
                let bare = name.trim_end_matches('.').to_ascii_lowercase();
                if bare.is_empty() || bare == "localhost" || bare.ends_with(".localhost") {
                    Err(Error::Refused("localhost"))
                } else {
                    Ok(())
                }
            }
        }
    }

    /// A GET of `url`, following at most [`MAX_HOPS`] redirects, each checked
    /// as the first URL was, all within `timeout` (reading the body is the
    /// caller's, and is bounded by the same deadline ureq set). The
    /// response's `get_url` is where it landed. Blocking.
    pub(crate) fn get(
        &self,
        url: &str,
        schemes: Schemes,
        timeout: Duration,
        headers: &[(&str, &str)],
    ) -> Result<ureq::Response, Error> {
        let mut url = self.parse(url, schemes)?;
        // One deadline for the whole fetch: a chain of slow redirects does
        // not get `timeout` per hop.
        let deadline = Instant::now() + timeout;
        for _ in 0..=MAX_HOPS {
            let left = deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
                .ok_or(Error::TimedOut)?;
            let mut request = self.agent.request_url("GET", &url).timeout(left);
            for (name, value) in headers {
                request = request.set(name, value);
            }
            // With `redirects(0)` ureq hands a 3xx back as a success, the
            // way it hands back any status under 400.
            match request.call() {
                Ok(response) if is_redirect(response.status()) => {
                    let location = response
                        .header("Location")
                        .ok_or(Error::Refused("a redirect with no location"))?;
                    let next = url
                        .join(location.trim())
                        .map_err(|_| Error::Refused("a redirect to no URL"))?;
                    self.check(&next, schemes)?;
                    url = next;
                }
                Ok(response) => return Ok(response),
                Err(e) => return Err(Error::Http(Box::new(e))),
            }
        }
        Err(Error::TooManyRedirects)
    }

    /// A form POST to `url`. A redirect is not followed: the 3xx response
    /// comes back as it is, for the caller to judge. Blocking.
    pub(crate) fn post_form(
        &self,
        url: &str,
        schemes: Schemes,
        timeout: Duration,
        headers: &[(&str, &str)],
        form: &[(&str, &str)],
    ) -> Result<ureq::Response, Error> {
        let url = self.parse(url, schemes)?;
        let mut request = self.agent.request_url("POST", &url).timeout(timeout);
        for (name, value) in headers {
            request = request.set(name, value);
        }
        request
            .send_form(form)
            .map_err(|e| Error::Http(Box::new(e)))
    }
}

/// Whether a status asks to be fetched elsewhere (304 is a cache answer).
fn is_redirect(code: u16) -> bool {
    (300..400).contains(&code) && code != 304
}

/// Whether `ip` is one an ordinary mail-declared URL may go to. Loopback,
/// link-local, private, carrier-grade-NAT, multicast, documentation and
/// reserved ranges are refused; an IPv4 address carried inside an IPv6 one
/// (mapped, compatible, NAT64, 6to4) goes by the IPv4 rules.
pub(crate) fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => public_v6(v6),
    }
}

fn public_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    !(o[0] == 0                                                    // this network
        || o[0] == 10                                              // private
        || o[0] == 127                                             // loopback
        || (o[0] == 100 && (64..=127).contains(&o[1]))             // carrier-grade NAT
        || (o[0] == 169 && o[1] == 254)                            // link-local, metadata
        || (o[0] == 172 && (16..=31).contains(&o[1]))              // private
        || (o[0] == 192 && o[1] == 168)                            // private
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)                 // IETF protocols
        || (o[0] == 192 && o[1] == 0 && o[2] == 2)                 // documentation
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))             // benchmarking
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)              // documentation
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)               // documentation
        || o[0] >= 224) // multicast, reserved, broadcast
}

fn public_v6(v6: Ipv6Addr) -> bool {
    let o = v6.octets();
    let embedded = |at: usize| Ipv4Addr::new(o[at], o[at + 1], o[at + 2], o[at + 3]);
    // ::/96 (unspecified, loopback, the deprecated v4-compatible form) and
    // ::ffff:0:0/96 (v4-mapped): the last 32 bits are an IPv4 address, or
    // nothing routable.
    if o[..10] == [0; 10] && ((o[10] == 0 && o[11] == 0) || (o[10] == 0xff && o[11] == 0xff)) {
        return public_v4(embedded(12));
    }
    // 64:ff9b::/96, the well-known NAT64 prefix: a gateway turns it into the
    // IPv4 address in its last 32 bits.
    if o[..12] == [0x00, 0x64, 0xff, 0x9b, 0, 0, 0, 0, 0, 0, 0, 0] {
        return public_v4(embedded(12));
    }
    // 2002::/16, 6to4: the IPv4 relay address follows the prefix.
    if o[0] == 0x20 && o[1] == 0x02 {
        return public_v4(embedded(2));
    }
    let seg = v6.segments();
    let refused = (seg[..4] == [0, 0, 0, 0] && seg[4] == 0xffff && seg[5] == 0) // ::ffff:0:0:0/96, v4-translated
        || (seg[0] == 0x64 && seg[1] == 0xff9b && seg[2] == 1)   // 64:ff9b:1::/48, local NAT64
        || seg[..4] == [0x100, 0, 0, 0]                                 // 100::/64, discard
        || (seg[0] == 0x2001 && seg[1] == 0)                            // 2001::/32, Teredo
        || (seg[0] == 0x2001 && seg[1] == 0xdb8)                        // documentation
        || (seg[0] == 0x3fff && seg[1] & 0xf000 == 0)                   // 3fff::/20, documentation
        || o[0] & 0xfe == 0xfc                                          // fc00::/7, unique local
        || (o[0] == 0xfe && o[1] & 0xc0 == 0x80)                        // fe80::/10, link-local
        || (o[0] == 0xfe && o[1] & 0xc0 == 0xc0)                        // fec0::/10, site-local
        || o[0] == 0xff; // ff00::/8, multicast
    !refused
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn offline() -> Client {
        // DNS is never asked in these tests: a lookup is an error.
        Client::build(
            public_ip,
            Arc::new(|_: &str| Err(io::Error::other("no DNS in tests"))),
        )
    }

    fn refused(client: &Client, url: &str, schemes: Schemes) -> bool {
        matches!(client.parse(url, schemes), Err(Error::Refused(_)))
    }

    /// A message's own markup names these URLs, so none of them may make the
    /// app probe this machine or its network.
    #[test]
    fn loopback_and_private_targets_are_refused() {
        let c = offline();
        for url in [
            "http://127.0.0.1/logo.png",
            "https://127.0.0.1:8443/",
            "http://[::1]/a",
            "http://[::ffff:127.0.0.1]/a",
            "http://[::ffff:7f00:1]/a",
            "http://[::ffff:0:7f00:1]/a",
            "http://[0:0:0:0:0:0:0:1]/a",
            "http://[::127.0.0.1]/a",
            "http://[fe80::1]/a",
            "http://[fd00::1]/a",
            "http://[64:ff9b::a00:1]/a",
            "http://[64:ff9b::127.0.0.1]/a",
            "http://[2002:c0a8:101::1]/a",
            "http://[2002:7f00:1::]/a",
            "http://10.1.2.3/x",
            "http://172.16.0.9/x",
            "http://192.168.1.1/x",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.64.0.1/x",
            "http://0.0.0.0/x",
            "http://224.0.0.1/x",
            "http://255.255.255.255/",
            // The WHATWG parser reads these as 127.0.0.1, so does ureq.
            "http://2130706433/x",
            "http://0x7f.1/x",
            "http://0177.0.0.1/x",
            "http://127.1/x",
            "http://%31%32%37.0.0.1/x",
            "http://localhost/x",
            "http://LOCALHOST./x",
            "http://printer.localhost/x",
        ] {
            assert!(
                refused(&c, url, Schemes::HttpOrHttps),
                "{url} should be refused"
            );
        }
    }

    /// The bypass of #52: the old guard split the string by hand and saw
    /// `img.example` where the parser that connects sees 127.0.0.1.
    #[test]
    fn the_host_checked_is_the_host_connected_to() {
        let c = offline();
        for url in [
            "http://127.0.0.1\\@img.example/",
            "http://127.0.0.1\\img.example/",
            "http://img.example%5C@127.0.0.1/",
            "http://user:pw@127.0.0.1/",
            "http://img.example@127.0.0.1/",
            "http://img.example:80@127.0.0.1:80/",
            "http://img.example@[::1]/",
            "https://[::ffff:10.0.0.1]:443@img.example@192.168.0.1/",
        ] {
            assert!(
                refused(&c, url, Schemes::HttpOrHttps),
                "{url} should be refused"
            );
        }
        // `%5C` before the `@` is userinfo, not part of the host: the host
        // is the name, which the resolver then judges.
        let url = c
            .parse("http://127.0.0.1%5C@img.example/", Schemes::HttpOrHttps)
            .expect("a name is let through to the resolver");
        assert_eq!(url.host_str(), Some("img.example"));
        // What is checked round-trips to what ureq parses again.
        assert_eq!(Url::parse(url.as_str()).unwrap(), url);
    }

    #[test]
    fn only_http_and_well_formed_urls_pass() {
        let c = offline();
        for url in [
            "ftp://example.com/x",
            "file:///etc/passwd",
            "data:image/png;base64,AAAA",
            "//example.com/x",
            "http://exa mple.com/x",
            "http://example.com:99999/x",
            "http://[::1/x",
            "hylki-https://example.com/x",
        ] {
            assert!(
                refused(&c, url, Schemes::HttpOrHttps),
                "{url} should be refused"
            );
        }
        // A bare public address needs no resolver, so this stays offline-safe.
        assert!(c
            .parse("https://93.184.216.34/logo.png", Schemes::HttpOrHttps)
            .is_ok());
        assert!(c.parse("http://8.8.8.8:80/x", Schemes::HttpOrHttps).is_ok());
        assert!(c
            .parse("http://[2606:4700::1111]/x", Schemes::HttpOrHttps)
            .is_ok());
        assert!(c
            .parse("http://[64:ff9b::808:808]/x", Schemes::HttpOrHttps)
            .is_ok());
        assert!(c
            .parse("http://[2002:808:808::1]/x", Schemes::HttpOrHttps)
            .is_ok());
        // Icons, BIMI and unsubscribe take https alone.
        assert!(refused(
            &c,
            "http://93.184.216.34/i.png",
            Schemes::HttpsOnly
        ));
        assert!(c
            .parse("HTTPS://93.184.216.34/i.png", Schemes::HttpsOnly)
            .is_ok());
    }

    #[test]
    fn embedded_ipv4_goes_by_the_ipv4_rules() {
        for (ip, public) in [
            ("::ffff:8.8.8.8", true),
            ("::ffff:192.168.0.1", false),
            ("64:ff9b::8.8.8.8", true),
            ("64:ff9b::10.0.0.1", false),
            ("64:ff9b::169.254.169.254", false),
            ("64:ff9b:1::8.8.8.8", false),
            ("::ffff:0:8.8.8.8", false),
            ("::ffff:0:127.0.0.1", false),
            ("2002:0808:0808::", true),
            ("2002:a9fe:a9fe::1", false),
            ("2001:0:4136:e378::1", false),
            ("2001:db8::1", false),
            ("::", false),
            ("::1", false),
            ("ff02::1", false),
            ("2a00:1450:4001::200e", true),
        ] {
            let addr: IpAddr = ip.parse().unwrap();
            assert_eq!(public_ip(addr), public, "{ip}");
        }
    }

    /// A name whose DNS answer is private is refused at connect time, by the
    /// resolver ureq connects through: no socket is opened.
    #[test]
    fn a_private_dns_answer_is_not_connected_to() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let c = Client::build(
            public_ip,
            Arc::new(move |_: &str| {
                Ok(vec![
                    SocketAddr::from(([127, 0, 0, 1], port)),
                    SocketAddr::from(([10, 0, 0, 1], port)),
                ])
            }),
        );
        let got = c.get(
            &format!("http://img.example:{port}/a.png"),
            Schemes::HttpOrHttps,
            Duration::from_secs(5),
            &[],
        );
        assert!(matches!(got, Err(Error::Http(_))), "{got:?}");
        assert!(listener.accept().is_err(), "nothing may have connected");
    }

    #[test]
    fn the_resolver_keeps_only_public_answers() {
        let r = PublicOnly {
            lookup: Arc::new(|_: &str| {
                Ok(vec![
                    SocketAddr::from(([192, 168, 1, 1], 443)),
                    SocketAddr::from(([8, 8, 8, 8], 443)),
                    "[64:ff9b::7f00:1]:443".parse().unwrap(),
                ])
            }),
            allowed: public_ip,
        };
        let kept = ureq::Resolver::resolve(&r, "mixed.example:443").unwrap();
        assert_eq!(kept, vec![SocketAddr::from(([8, 8, 8, 8], 443))]);
        let r = PublicOnly {
            lookup: Arc::new(|_: &str| Ok(vec![SocketAddr::from(([169, 254, 169, 254], 80))])),
            allowed: public_ip,
        };
        assert!(ureq::Resolver::resolve(&r, "metadata.example:80").is_err());
    }

    /// A local server on `ip` that answers every request with `reply` and
    /// counts the connections it took.
    fn serve(
        ip: [u8; 4],
        reply: impl Fn(u16) -> String + Send + 'static,
    ) -> (u16, Arc<AtomicUsize>) {
        let listener = TcpListener::bind((Ipv4Addr::from(ip), 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { return };
                counted.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let _ = s.write_all(reply(port).as_bytes());
            }
        });
        (port, hits)
    }

    /// In these tests 127.0.0.2 stands for the public internet and every
    /// other address for this machine.
    fn only_127_0_0_2(ip: IpAddr) -> bool {
        ip == IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2))
    }

    fn local_client() -> Client {
        Client::for_tests(only_127_0_0_2)
    }

    /// A "public" server that redirects to this machine: the hop is checked
    /// and refused before it is taken.
    #[test]
    fn a_redirect_to_loopback_is_not_followed() {
        let (inner_port, inner_hits) = serve([127, 0, 0, 1], |_| {
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".into()
        });
        for location in [
            format!("http://127.0.0.1:{inner_port}/secret"),
            format!("http://127.0.0.1\\@img.example:{inner_port}/secret"),
            format!("http://localhost:{inner_port}/secret"),
            "file:///etc/passwd".to_string(),
        ] {
            let (outer_port, outer_hits) = serve([127, 0, 0, 2], move |_| {
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
            });
            let got = local_client().get(
                &format!("http://127.0.0.2:{outer_port}/a.png"),
                Schemes::HttpOrHttps,
                Duration::from_secs(5),
                &[],
            );
            assert!(matches!(got, Err(Error::Refused(_))), "{got:?}");
            assert_eq!(outer_hits.load(Ordering::SeqCst), 1);
        }
        assert_eq!(inner_hits.load(Ordering::SeqCst), 0, "loopback was reached");
    }

    /// A redirect that stays public is followed, relative or not, and the
    /// response says where it landed.
    #[test]
    fn a_public_redirect_is_followed() {
        let (port, _) = serve([127, 0, 0, 2], |port| {
            format!(
                "HTTP/1.1 301 Moved\r\nLocation: http://127.0.0.2:{port}/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
        });
        // A loop of redirects ends after MAX_HOPS.
        let got = local_client().get(
            &format!("http://127.0.0.2:{port}/start"),
            Schemes::HttpOrHttps,
            Duration::from_secs(5),
            &[],
        );
        assert!(matches!(got, Err(Error::TooManyRedirects)), "{got:?}");

        let served = Arc::new(AtomicUsize::new(0));
        let n = served.clone();
        let (port, _) = serve([127, 0, 0, 2], move |_| {
            if n.fetch_add(1, Ordering::SeqCst) == 0 {
                "HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
            } else {
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".into()
            }
        });
        let response = local_client()
            .get(
                &format!("http://127.0.0.2:{port}/start"),
                Schemes::HttpOrHttps,
                Duration::from_secs(5),
                &[],
            )
            .expect("a public redirect is followed");
        assert_eq!(response.get_url(), format!("http://127.0.0.2:{port}/final"));
        assert_eq!(response.into_string().unwrap(), "ok");
    }

    /// A chain of slow redirects shares one deadline: five hops of 300ms do
    /// not each get the whole timeout.
    #[test]
    fn redirects_share_one_deadline() {
        let (port, _) = serve([127, 0, 0, 2], |port| {
            std::thread::sleep(Duration::from_millis(300));
            format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.2:{port}/again\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
        });
        let started = Instant::now();
        let got = local_client().get(
            &format!("http://127.0.0.2:{port}/start"),
            Schemes::HttpOrHttps,
            Duration::from_millis(700),
            &[],
        );
        assert!(
            matches!(got, Err(Error::TimedOut | Error::Http(_))),
            "{got:?}"
        );
        assert!(started.elapsed() < Duration::from_millis(1500));
        // No time at all is no fetch at all.
        let got = local_client().get(
            &format!("http://127.0.0.2:{port}/start"),
            Schemes::HttpOrHttps,
            Duration::ZERO,
            &[],
        );
        assert!(matches!(got, Err(Error::TimedOut)), "{got:?}");
    }

    /// An https-only fetch refuses a redirect down to plain http.
    #[test]
    fn https_only_holds_for_every_hop() {
        let c = offline();
        let base = c
            .parse("https://93.184.216.34/a", Schemes::HttpsOnly)
            .unwrap();
        let next = base.join("http://93.184.216.34/b").unwrap();
        assert!(matches!(
            c.check(&next, Schemes::HttpsOnly),
            Err(Error::Refused(_))
        ));
        assert!(c.check(&next, Schemes::HttpOrHttps).is_ok());
    }

    /// A POST is never redirected: the 3xx comes back as it is.
    #[test]
    fn a_post_is_not_redirected() {
        let (port, hits) = serve([127, 0, 0, 2], |port| {
            format!(
                "HTTP/1.1 303 See Other\r\nLocation: http://127.0.0.2:{port}/done\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
        });
        let got = local_client().post_form(
            &format!("http://127.0.0.2:{port}/u"),
            Schemes::HttpOrHttps,
            Duration::from_secs(5),
            &[],
            &[("List-Unsubscribe", "One-Click")],
        );
        assert_eq!(got.expect("the 303 itself").status(), 303);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        // And the guard stands in front of it too.
        let got = local_client().post_form(
            "http://127.0.0.1:9/u",
            Schemes::HttpOrHttps,
            Duration::from_secs(5),
            &[],
            &[],
        );
        assert!(matches!(got, Err(Error::Refused(_))), "{got:?}");
    }
}
