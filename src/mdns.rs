//! Unicast DNS-SD query of a service on a known host.
//!
//! The console address is already known from the discovery step: rather
//! than browsing the whole network, ask the console directly on its port
//! 5353 (RFC 6762, section 6.7 "legacy unicast responses"), which takes a
//! single exchange.

use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use simple_dns::rdata::RData;
use simple_dns::{CLASS, Name, Packet, Question, TYPE};

const MDNS_PORT: u16 = 5353;
/// UDP is lossy: repeat the query at this interval while waiting.
const RESEND_INTERVAL: Duration = Duration::from_millis(500);

/// A service instance resolved from DNS-SD records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// Full instance name, e.g. `SpZc-268AAD._spotify-connect._tcp.local`.
    pub instance: String,
    /// Target host of the SRV record, without trailing dot.
    pub hostname: String,
    pub port: u16,
    /// TXT record entries, in order; a key without value has an empty one.
    pub txt: Vec<(String, String)>,
    /// Addresses of `hostname` given in the answer (may be empty).
    pub addresses: Vec<IpAddr>,
}

/// Ask the host at `ip` for an instance of `service_type` (e.g.
/// `_spotify-connect._tcp.local`), waiting at most `timeout`.
pub fn query(ip: IpAddr, service_type: &str, timeout: Duration) -> io::Result<Option<Service>> {
    log::debug!("mDNS: asking {ip} for {service_type}");
    let result = query_at(SocketAddr::new(ip, MDNS_PORT), service_type, timeout);
    match &result {
        Ok(Some(service)) => {
            let txt: Vec<_> = service
                .txt
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            log::debug!(
                "mDNS: {ip}: {} on {} port {} ({})",
                service.instance,
                service.hostname,
                service.port,
                txt.join(", ")
            );
        }
        Ok(None) => log::debug!("mDNS: no such service found on {ip}"),
        Err(e) => log::debug!("mDNS: cannot query {ip}: {e}"),
    }
    result
}

/// [`query`] sent to an arbitrary UDP address.
fn query_at(
    dest: SocketAddr,
    service_type: &str,
    timeout: Duration,
) -> io::Result<Option<Service>> {
    let bind_addr: IpAddr = match dest {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let socket = UdpSocket::bind((bind_addr, 0))?;

    let mut buf = [0u8; 9000];
    let deadline = Instant::now() + timeout;
    let mut next_send = Instant::now();
    // Error of the last request sent, if it failed. The network may only be
    // down for a moment: go on until the deadline.
    let mut send_error = None;
    // Instance name learnt from an answer without its SRV or TXT record,
    // if any: then ask for both explicitly.
    let mut instance: Option<String> = None;

    loop {
        let now = Instant::now();
        if now >= deadline {
            return send_error.map_or(Ok(None), Err);
        }
        if now >= next_send {
            let query = build_query(service_type, instance.as_deref())?;
            send_error = socket.send_to(&query, dest).err();
            next_send = now + RESEND_INTERVAL;
        }
        let wait = deadline.min(next_send) - now;
        socket.set_read_timeout(Some(wait.max(Duration::from_millis(1))))?;
        match socket.recv_from(&mut buf) {
            Ok((n, from)) if from == dest => match parse_answer(&buf[..n], service_type) {
                Answer::Complete(service) => return Ok(Some(service)),
                Answer::InstanceOnly(name) => {
                    if instance.is_none() {
                        instance = Some(name);
                        next_send = Instant::now(); // ask for the details now
                    }
                }
                Answer::Nothing => {}
            },
            Ok(_) => {} // not from the host we asked
            // Interrupted: the process was suspended then resumed.
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e),
        }
    }
}

/// Build the query: the PTR record of `service_type`, plus the SRV and
/// TXT records of `instance` if already known.
fn build_query(service_type: &str, instance: Option<&str>) -> io::Result<Vec<u8>> {
    let invalid = |e: simple_dns::SimpleDnsError| io::Error::new(ErrorKind::InvalidInput, e);
    let mut wanted = vec![(service_type, TYPE::PTR)];
    if let Some(instance) = instance {
        wanted.push((instance, TYPE::SRV));
        wanted.push((instance, TYPE::TXT));
    }
    let mut packet = Packet::new_query(0);
    for (name, rtype) in wanted {
        let name = Name::new(name).map_err(invalid)?;
        packet
            .questions
            .push(Question::new(name, rtype.into(), CLASS::IN.into(), false));
    }
    packet.build_bytes_vec().map_err(invalid)
}

/// What an answer tells about the service.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    /// The instance and its SRV and TXT records were found.
    Complete(Service),
    /// The instance was found, but its SRV or TXT record is missing.
    InstanceOnly(String),
    Nothing,
}

/// Compare DNS names, ignoring case and the trailing dot.
fn same_name(a: &str, b: &str) -> bool {
    a.trim_end_matches('.')
        .eq_ignore_ascii_case(b.trim_end_matches('.'))
}

/// Whether `name` is `instance` if known, else any instance of
/// `service_type` (`<instance>.<service_type>`).
fn is_instance_of(name: &str, instance: Option<&str>, service_type: &str) -> bool {
    match instance {
        Some(instance) => same_name(name, instance),
        None => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            let suffix = format!(
                ".{}",
                service_type.trim_end_matches('.').to_ascii_lowercase()
            );
            name.ends_with(&suffix)
        }
    }
}

/// Extract the instance of `service_type` from a DNS answer, looking at
/// both the answer and additional sections.
fn parse_answer(data: &[u8], service_type: &str) -> Answer {
    let Ok(packet) = Packet::parse(data) else {
        return Answer::Nothing;
    };
    let records: Vec<_> = packet
        .answers
        .iter()
        .chain(&packet.additional_records)
        .collect();

    // The instance either comes from the PTR record, or, when answering a
    // follow-up query, from the owner of the SRV record.
    let instance = records.iter().find_map(|rr| match &rr.rdata {
        RData::PTR(ptr) if same_name(&rr.name.to_string(), service_type) => Some(ptr.0.to_string()),
        _ => None,
    });
    let srv = records.iter().find_map(|rr| match &rr.rdata {
        RData::SRV(srv)
            if is_instance_of(&rr.name.to_string(), instance.as_deref(), service_type) =>
        {
            Some((rr.name.to_string(), srv.port, srv.target.to_string()))
        }
        _ => None,
    });

    let Some((instance, port, target)) = srv else {
        return match instance {
            Some(instance) => Answer::InstanceOnly(instance),
            None => Answer::Nothing,
        };
    };

    let txt_records: Vec<_> = records
        .iter()
        .filter_map(|rr| match &rr.rdata {
            RData::TXT(txt) if same_name(&rr.name.to_string(), &instance) => Some(txt),
            _ => None,
        })
        .collect();
    if txt_records.is_empty() {
        return Answer::InstanceOnly(instance);
    }
    let txt = txt_records
        .iter()
        .flat_map(|txt| txt.iter_raw())
        .map(|(k, v)| {
            (
                String::from_utf8_lossy(k).into_owned(),
                String::from_utf8_lossy(v.unwrap_or_default()).into_owned(),
            )
        })
        .collect();

    let addresses = records
        .iter()
        .filter(|rr| same_name(&rr.name.to_string(), &target))
        .filter_map(|rr| match &rr.rdata {
            RData::A(a) => Some(IpAddr::V4(Ipv4Addr::from(a.address))),
            RData::AAAA(aaaa) => Some(IpAddr::V6(Ipv6Addr::from(aaaa.address))),
            _ => None,
        })
        .collect();

    Answer::Complete(Service {
        instance: instance.trim_end_matches('.').to_string(),
        hostname: target.trim_end_matches('.').to_string(),
        port,
        txt,
        addresses,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVICE: &str = "_spotify-connect._tcp.local";

    /// Answer of a real PS5 in rest mode to a PTR query for
    /// `_spotify-connect._tcp.local`.
    const PS5_ANSWER: [u8; 144] = [
        0x00, 0x00, 0x84, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x03, 0x10, 0x5f, 0x73,
        0x70, 0x6f, 0x74, 0x69, 0x66, 0x79, 0x2d, 0x63, 0x6f, 0x6e, 0x6e, 0x65, 0x63, 0x74, 0x04,
        0x5f, 0x74, 0x63, 0x70, 0x05, 0x6c, 0x6f, 0x63, 0x61, 0x6c, 0x00, 0x00, 0x0c, 0x00, 0x01,
        0xc0, 0x0c, 0x00, 0x0c, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x0e, 0x0b, 0x53, 0x70,
        0x5a, 0x63, 0x2d, 0x32, 0x36, 0x38, 0x41, 0x41, 0x44, 0xc0, 0x0c, 0xc0, 0x39, 0x00, 0x21,
        0x00, 0x01, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x13, 0x00, 0x00, 0x00, 0x00, 0xa3, 0x48, 0x0a,
        0x50, 0x53, 0x35, 0x2d, 0x32, 0x36, 0x38, 0x41, 0x41, 0x44, 0xc0, 0x22, 0xc0, 0x39, 0x00,
        0x10, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x0e, 0x0d, 0x43, 0x50, 0x61, 0x74, 0x68,
        0x3d, 0x2f, 0x73, 0x70, 0x43, 0x6f, 0x6e, 0x6e, 0xc0, 0x59, 0x00, 0x01, 0x00, 0x01, 0x00,
        0x00, 0x00, 0x0a, 0x00, 0x04, 0xc0, 0xa8, 0x01, 0x88,
    ];

    fn ps5_service() -> Service {
        Service {
            instance: "SpZc-268AAD._spotify-connect._tcp.local".into(),
            hostname: "PS5-268AAD.local".into(),
            port: 41800,
            txt: vec![("CPath".into(), "/spConn".into())],
            addresses: vec!["192.168.1.136".parse().unwrap()],
        }
    }

    #[test]
    fn parse_real_ps5_answer() {
        assert_eq!(
            parse_answer(&PS5_ANSWER, SERVICE),
            Answer::Complete(ps5_service())
        );
        assert_eq!(
            parse_answer(&PS5_ANSWER, "_other._tcp.local"),
            Answer::Nothing
        );
        assert_eq!(parse_answer(&PS5_ANSWER[..20], SERVICE), Answer::Nothing);
    }

    #[test]
    fn answer_without_txt_is_incomplete() {
        let mut packet = Packet::parse(&PS5_ANSWER).unwrap();
        packet
            .additional_records
            .retain(|rr| !matches!(rr.rdata, RData::TXT(_)));
        let answer = packet.build_bytes_vec().unwrap();
        assert_eq!(
            parse_answer(&answer, SERVICE),
            Answer::InstanceOnly(ps5_service().instance)
        );
    }

    #[test]
    fn query_shape() {
        let query = build_query(SERVICE, None).unwrap();
        let packet = Packet::parse(&query).unwrap();
        assert_eq!(packet.questions.len(), 1);
        assert_eq!(packet.questions[0].qname.to_string(), SERVICE);

        let query = build_query(SERVICE, Some("SpZc-268AAD._spotify-connect._tcp.local")).unwrap();
        assert_eq!(Packet::parse(&query).unwrap().questions.len(), 3);
    }

    #[test]
    fn send_error_is_reported() {
        // Port 0 is not a valid destination.
        let dest = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        assert!(query_at(dest, SERVICE, Duration::from_millis(50)).is_err());
    }

    #[test]
    fn query_over_udp() {
        let responder = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = responder.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (n, from) = responder.recv_from(&mut buf).unwrap();
            responder.send_to(&PS5_ANSWER, from).unwrap();
            Packet::parse(&buf[..n]).unwrap().questions[0]
                .qname
                .to_string()
        });
        let service = query_at(addr, SERVICE, Duration::from_secs(2)).unwrap();
        assert_eq!(server.join().unwrap(), SERVICE);
        assert_eq!(service, Some(ps5_service()));
    }

    #[test]
    fn query_follows_up_on_instance_only_answer() {
        // First answer: PTR only. The client must then ask for SRV and TXT.
        let mut ptr_only = Packet::parse(&PS5_ANSWER).unwrap();
        ptr_only.additional_records.clear();
        let ptr_only = ptr_only.build_bytes_vec().unwrap();

        let responder = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = responder.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (_, from) = responder.recv_from(&mut buf).unwrap();
            responder.send_to(&ptr_only, from).unwrap();
            loop {
                let (n, from) = responder.recv_from(&mut buf).unwrap();
                let questions = Packet::parse(&buf[..n]).unwrap().questions.len();
                if questions == 3 {
                    responder.send_to(&PS5_ANSWER, from).unwrap();
                    return;
                }
            }
        });
        let service = query_at(addr, SERVICE, Duration::from_secs(3)).unwrap();
        server.join().unwrap();
        assert_eq!(service, Some(ps5_service()));
    }
}
