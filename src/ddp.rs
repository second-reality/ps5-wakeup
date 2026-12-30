//! PlayStation Device Discovery Protocol (DDP).
//!
//! Consoles listen on UDP port 9302 (PS5) for HTTP-like requests. A `SRCH`
//! request, sent unicast or broadcast, is answered with the console state:
//!
//! ```text
//! HTTP/1.1 620 Server Standby
//! host-id:904748268AAD
//! host-type:PS5
//! host-name:PS5-017
//! host-request-port:997
//! device-discovery-protocol-version:00030010
//! system-version:14420001
//! ```
//!
//! The status is `620 Server Standby` in rest mode and `200 Ok` when on.

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

use crate::net::{no_answer_yet, printable};

/// UDP port PS5 consoles listen on for DDP requests.
pub const PS5_PORT: u16 = 9302;
/// DDP protocol version used by PS5 consoles.
const PROTOCOL_VERSION: &str = "00030010";
/// UDP is lossy: repeat the request at this interval while waiting.
const RESEND_INTERVAL: Duration = Duration::from_millis(500);

/// Status code of a console in rest mode.
const STATUS_STANDBY: u16 = 620;
/// Status code of a console turned on.
const STATUS_ON: u16 = 200;

/// A console answering DDP requests.
#[derive(Debug, Clone)]
pub struct Console {
    pub ip: Ipv4Addr,
    /// Status code, e.g. 620.
    pub status: u16,
    /// Status reason, e.g. "Server Standby".
    pub status_text: String,
    /// Header fields, in the order of the answer.
    pub fields: Vec<(String, String)>,
}

impl Console {
    /// Look up a header field (keys are case-insensitive).
    pub fn field(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    /// Name of the console, as set by its owner (e.g. `PS5-017`).
    pub fn name(&self) -> &str {
        self.field("host-name").unwrap_or("unnamed console")
    }

    /// Identifier of the console, which does not change with its address.
    pub fn host_id(&self) -> Option<&str> {
        self.field("host-id")
    }

    /// Whether `other` may be the same console: not if both have a host id,
    /// and these differ.
    pub fn may_be(&self, other: &Self) -> bool {
        match (self.host_id(), other.host_id()) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
    }

    pub fn is_ps5(&self) -> bool {
        self.field("host-type") == Some("PS5")
    }

    pub fn in_standby(&self) -> bool {
        self.status == STATUS_STANDBY
    }

    pub fn is_on(&self) -> bool {
        self.status == STATUS_ON
    }
}

/// Parse a DDP answer received from `ip`. Control characters are replaced.
pub fn parse_answer(ip: Ipv4Addr, data: &[u8]) -> Option<Console> {
    let text = std::str::from_utf8(data).ok()?;
    let mut lines = text.lines();
    let status_line = lines.next()?.strip_prefix("HTTP/1.1 ")?;
    let (code, reason) = status_line.split_once(' ').unwrap_or((status_line, ""));
    let fields = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (printable(k.trim()), printable(v.trim())))
        .collect();
    Some(Console {
        ip,
        status: code.trim().parse().ok()?,
        status_text: printable(reason.trim()),
        fields,
    })
}

/// Result of a search on every network interface.
#[derive(Debug, Default)]
pub struct Found {
    /// Every console which answered.
    pub consoles: Vec<Console>,
    /// Address of each interface which could not be searched, and why.
    pub errors: Vec<(Ipv4Addr, io::Error)>,
}

/// Broadcast a search on every network interface and return every console
/// answering within `timeout`. Some interfaces may not be usable: only fail
/// if every search failed.
///
/// The system sends a broadcast through a single interface, the one of the
/// default route, unless the socket is bound to the address of another one:
/// run a search from each local address, all at the same time.
pub fn search_all(timeout: Duration) -> io::Result<Found> {
    let dest = SocketAddrV4::new(Ipv4Addr::BROADCAST, PS5_PORT);
    let locals = local_addresses()?;
    let results: Vec<_> = std::thread::scope(|scope| {
        let searches: Vec<_> = locals
            .iter()
            .map(|&local| {
                (
                    local,
                    scope.spawn(move || search(local, dest, timeout, false)),
                )
            })
            .collect();
        searches
            .into_iter()
            .map(|(local, search)| (local, search.join().expect("search thread panicked")))
            .collect()
    });
    merge(results)
}

/// IPv4 address of each network interface, except loopback. If there is
/// none, return the unspecified address: the system picks the interface.
fn local_addresses() -> io::Result<Vec<Ipv4Addr>> {
    let mut locals: Vec<Ipv4Addr> = if_addrs::get_if_addrs()?
        .into_iter()
        .filter_map(|interface| match interface.ip() {
            IpAddr::V4(ip) if !ip.is_loopback() => Some(ip),
            _ => None,
        })
        .collect();
    if locals.is_empty() {
        locals.push(Ipv4Addr::UNSPECIFIED);
    }
    Ok(locals)
}

/// Merge the results of the searches made from each local address, keeping
/// each console once.
fn merge(results: Vec<(Ipv4Addr, io::Result<Vec<Console>>)>) -> io::Result<Found> {
    let mut found: BTreeMap<Ipv4Addr, Console> = BTreeMap::new();
    let mut any_success = false;
    let mut errors = Vec::new();
    for (local, result) in results {
        match result {
            Ok(consoles) => {
                any_success = true;
                found.extend(consoles.into_iter().map(|c| (c.ip, c)));
            }
            Err(e) => errors.push((local, e)),
        }
    }
    match errors.pop() {
        Some((_, e)) if !any_success => return Err(e),
        last => errors.extend(last),
    }
    Ok(Found {
        consoles: found.into_values().collect(),
        errors,
    })
}

/// Ask the console at `ip` for its state, waiting at most `timeout`.
pub fn query(ip: Ipv4Addr, timeout: Duration) -> io::Result<Option<Console>> {
    let found = search(
        Ipv4Addr::UNSPECIFIED,
        SocketAddrV4::new(ip, PS5_PORT),
        timeout,
        true,
    )?;
    Ok(found.into_iter().next())
}

/// Send `SRCH` requests from the `local` address to `dest` until `timeout`,
/// or until the first answer of `dest` itself if `first_only`, and collect
/// the answers (one per console).
fn search(
    local: Ipv4Addr,
    dest: SocketAddrV4,
    timeout: Duration,
    first_only: bool,
) -> io::Result<Vec<Console>> {
    let socket = UdpSocket::bind((local, 0))?;
    socket.set_broadcast(true)?;
    let request =
        format!("SRCH * HTTP/1.1\ndevice-discovery-protocol-version:{PROTOCOL_VERSION}\n");

    let mut found: BTreeMap<Ipv4Addr, Console> = BTreeMap::new();
    let mut buf = [0u8; 2048];
    let deadline = Instant::now() + timeout;
    let mut next_send = Instant::now();
    // Error of the last request sent, if it failed. The network may only be
    // down for a moment: go on until the deadline.
    let mut send_error = None;

    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        if now >= next_send {
            send_error = socket.send_to(request.as_bytes(), dest).err();
            next_send = now + RESEND_INTERVAL;
        }
        let wait = deadline.min(next_send) - now;
        socket.set_read_timeout(Some(wait.max(Duration::from_millis(1))))?;
        match socket.recv_from(&mut buf) {
            // Not from the console we asked.
            Ok((_, from)) if first_only && from.ip() != *dest.ip() => {}
            Ok((n, SocketAddr::V4(from))) => {
                if let Some(console) = parse_answer(*from.ip(), &buf[..n]) {
                    found.insert(*from.ip(), console);
                    if first_only {
                        break;
                    }
                }
            }
            Ok(_) => {}
            Err(e) if no_answer_yet(&e) => {}
            Err(e) => return Err(e),
        }
    }
    match send_error {
        Some(e) if found.is_empty() => Err(e),
        _ => Ok(found.into_values().collect()),
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::*;

    const STANDBY: &str = "HTTP/1.1 620 Server Standby\nhost-id:904748268AAD\nhost-type:PS5\nhost-name:PS5-017\nhost-request-port:997\ndevice-discovery-protocol-version:00030010\nsystem-version:14420001\n";

    #[test]
    fn parse_standby() {
        let c = parse_answer(Ipv4Addr::new(192, 168, 1, 136), STANDBY.as_bytes()).unwrap();
        assert_eq!(c.status, 620);
        assert_eq!(c.status_text, "Server Standby");
        assert!(c.in_standby() && !c.is_on() && c.is_ps5());
        assert_eq!(c.name(), "PS5-017");
        assert_eq!(c.field("HOST-ID"), Some("904748268AAD"));
    }

    #[test]
    fn parse_on() {
        let c = parse_answer(
            Ipv4Addr::LOCALHOST,
            b"HTTP/1.1 200 Ok\r\nhost-type:PS5\r\nhost-name:PS5-017\r\n",
        )
        .unwrap();
        assert!(c.is_on() && !c.in_standby());
        assert_eq!(c.name(), "PS5-017");
    }

    #[test]
    fn parse_invalid() {
        assert!(parse_answer(Ipv4Addr::LOCALHOST, b"").is_none());
        assert!(parse_answer(Ipv4Addr::LOCALHOST, b"SRCH * HTTP/1.1\n").is_none());
        assert!(parse_answer(Ipv4Addr::LOCALHOST, b"HTTP/1.1 abc\n").is_none());
        assert!(parse_answer(Ipv4Addr::LOCALHOST, &[0xff, 0xfe]).is_none());
    }

    #[test]
    fn merge_searches() {
        let console = |last| {
            let ip = Ipv4Addr::new(192, 168, 1, last);
            parse_answer(ip, STANDBY.as_bytes()).unwrap()
        };
        let local = |last| Ipv4Addr::new(192, 168, 2, last);
        let ok = |consoles| (local(1), Ok(consoles));
        let error = |last| {
            let error = io::Error::from(ErrorKind::NetworkUnreachable);
            (local(last), Err(error))
        };
        let ips = |results| -> Vec<u8> {
            let found = merge(results).unwrap();
            found.consoles.iter().map(|c| c.ip.octets()[3]).collect()
        };

        // A console found through two interfaces is only kept once.
        let results = vec![ok(vec![console(2)]), ok(vec![console(1), console(2)])];
        assert_eq!(ips(results), [1, 2]);
        // An unusable interface does not hide the result of the others, and
        // is reported.
        assert_eq!(ips(vec![ok(vec![console(1)]), error(2)]), [1]);
        let found = merge(vec![error(2), ok(vec![]), error(3)]).unwrap();
        assert!(found.consoles.is_empty());
        let failed: Vec<_> = found.errors.iter().map(|(ip, _)| *ip).collect();
        assert_eq!(failed, [local(2), local(3)]);
        assert!(merge(vec![error(2), error(3)]).is_err());
    }

    #[test]
    fn same_console() {
        let console = |id: &str| {
            let answer = format!("HTTP/1.1 200 Ok\n{id}\nhost-type:PS5\n");
            parse_answer(Ipv4Addr::LOCALHOST, answer.as_bytes()).unwrap()
        };
        let a = console("host-id:A");
        assert!(a.may_be(&console("host-id:A")));
        assert!(a.may_be(&console("")));
        assert!(!a.may_be(&console("host-id:B")));
    }

    #[test]
    fn control_characters_are_replaced() {
        let answer = b"HTTP/1.1 620 \x1b[1mStandby\nhost-name:\x1b[31mPS5\n";
        let c = parse_answer(Ipv4Addr::LOCALHOST, answer).unwrap();
        assert_eq!(c.status_text, " [1mStandby");
        assert_eq!(c.name(), " [31mPS5");
    }

    // Windows sends to port 0 without any error.
    #[cfg(not(windows))]
    #[test]
    fn send_error_is_reported() {
        // Port 0 is not a valid destination.
        let dest = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
        assert!(
            search(
                Ipv4Addr::UNSPECIFIED,
                dest,
                Duration::from_millis(50),
                false
            )
            .is_err()
        );
    }

    #[test]
    fn search_over_udp() {
        let responder = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = responder.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (n, from) = responder.recv_from(&mut buf).unwrap();
            responder.send_to(STANDBY.as_bytes(), from).unwrap();
            String::from_utf8(buf[..n].to_vec()).unwrap()
        });
        let found = search(
            Ipv4Addr::UNSPECIFIED,
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
            Duration::from_secs(2),
            true,
        )
        .unwrap();
        let request = server.join().unwrap();
        assert!(request.starts_with("SRCH * HTTP/1.1\n"), "{request}");
        assert!(request.contains("device-discovery-protocol-version:00030010"));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name(), "PS5-017");
    }

    /// Only Linux accepts any 127.0.0.0/8 address without configuration.
    #[cfg(target_os = "linux")]
    #[test]
    fn query_ignores_other_hosts() {
        let responder = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let other = UdpSocket::bind((Ipv4Addr::new(127, 0, 0, 2), 0)).unwrap();
        let port = responder.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (_, from) = responder.recv_from(&mut buf).unwrap();
            other
                .send_to(b"HTTP/1.1 200 Ok\nhost-type:PS5\n", from)
                .unwrap();
            responder.send_to(STANDBY.as_bytes(), from).unwrap();
        });
        let found = search(
            Ipv4Addr::UNSPECIFIED,
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
            Duration::from_secs(2),
            true,
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].in_standby());
    }
}
