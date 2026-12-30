//! Spotify Connect (ZeroConf) service of a console.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use crate::mdns;
use crate::net::printable;

const SPOTIFY_CONNECT_SERVICE: &str = "_spotify-connect._tcp.local";
/// How long to wait for a console to answer the Spotify Connect query.
/// It is asked directly, so it normally answers at once.
const SPOTIFY_QUERY_TIMEOUT: Duration = Duration::from_secs(10);
/// Timeout for the whole HTTP request to a console.
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);

/// Name and identifier this tool presents itself with in `addUser`.
const CLIENT_DEVICE_NAME: &str = "ps5-wakeup";
/// 40 hexadecimal digits, like the ids Spotify clients send
/// ("ps5-wakeup" in ASCII, zero padded).
const CLIENT_DEVICE_ID: &str = "7073352d77616b65757000000000000000000000";
/// ZeroConf protocol version sent in `addUser`.
const ZEROCONF_VERSION: &str = "2.7.1";
/// Value of the getInfo `availability` field for a console which does not
/// allow being woken up from Spotify.
pub const AVAILABILITY_NOT_AUTHORIZED: &str = "NOT-AUTHORIZED";
/// Value of the getInfo `availability` field for a console in rest mode, which
/// can be woken up.
const AVAILABILITY_SLEEP: &str = "SLEEP";
/// How to allow a console to be woken up from Spotify.
pub const ENABLE_WAKE_HELP: &str = "To allow wake-up from Spotify, enable:\n\
    Settings -> System -> Power Saving -> Features available in Rest mode -> \
    Enable Turning On PS5 from Spotify";

/// A Spotify Connect device found on the network.
#[derive(Debug, Clone)]
pub struct SpotifyDevice {
    /// Hostname, without the trailing dot, e.g. `PS5-268AAD.local`.
    pub hostname: String,
    /// The address the console answered from, then the other ones it
    /// advertises, which may not be reachable from here.
    pub addresses: Vec<IpAddr>,
    pub port: u16,
    pub txt: Vec<(String, String)>,
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(HTTP_TIMEOUT))
        // Consoles are on the local network: ignore http_proxy.
        .proxy(None)
        // They have no reason to send us to another address.
        .max_redirects(0)
        .build()
        .into()
}

impl SpotifyDevice {
    /// Look up a TXT record value (keys are case-insensitive, RFC 6763).
    fn txt_value(&self, key: &str) -> Option<&str> {
        self.txt
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    /// URL of the Spotify Connect ZeroConf endpoint, built from the first
    /// address, the service port and the `CPath` TXT record.
    pub fn endpoint_url(&self) -> Result<String, String> {
        let ip = *self.addresses.first().ok_or("no address resolved")?;
        let cpath = self.txt_value("CPath").ok_or("no CPath TXT record")?;
        let sep = if cpath.starts_with('/') { "" } else { "/" };
        let addr = SocketAddr::new(ip, self.port);
        Ok(format!("http://{addr}{sep}{cpath}"))
    }

    /// Query the console's ZeroConf `getInfo` action and return the body, without
    /// control characters.
    pub fn get_info(&self) -> Result<String, String> {
        let url = format!("{}?action=getInfo", self.endpoint_url()?);
        log::debug!("HTTP: GET {url}");
        http_agent()
            .get(&url)
            .call()
            .and_then(|mut resp| resp.body_mut().read_to_string())
            .map(|body| printable(&body))
            .map_err(|e| format!("GET {url}: {e}"))
            .inspect(|body| log::debug!("HTTP: getInfo answer: {body}"))
            .inspect_err(|e| log::debug!("HTTP: {e}"))
    }

    /// Send a ZeroConf `addUser` request and return the body, without control
    /// characters.
    ///
    /// We have no Spotify credentials, so the login fields are empty: the
    /// request only serves to make the console come out of rest mode.
    ///
    /// A console in rest mode answers with HTTP status 500, which is
    /// expected: `Ok(None)` is returned in this case.
    pub fn add_user(&self) -> Result<Option<String>, String> {
        let url = self.endpoint_url()?;
        log::debug!("HTTP: POST {url} (addUser)");
        http_agent()
            .post(&url)
            .send_form([
                ("action", "addUser"),
                ("userName", ""),
                ("blob", ""),
                ("clientKey", ""),
                ("tokenType", "default"),
                ("loginId", ""),
                ("deviceName", CLIENT_DEVICE_NAME),
                ("deviceId", CLIENT_DEVICE_ID),
                ("version", ZEROCONF_VERSION),
            ])
            .and_then(|mut resp| resp.body_mut().read_to_string())
            .map(|body| Some(printable(&body)))
            .or_else(|e| match e {
                ureq::Error::StatusCode(500) => Ok(None),
                e => Err(format!("POST {url}: {e}")),
            })
            .inspect(|body| match body {
                Some(body) => log::debug!("HTTP: addUser answer: {body}"),
                None => log::debug!("HTTP: addUser answer: status 500, as expected"),
            })
            .inspect_err(|e| log::debug!("HTTP: {e}"))
    }
}

impl SpotifyDevice {
    /// Ask the console at `ip` for its Spotify Connect service, if any.
    pub fn find(ip: Ipv4Addr) -> io::Result<Option<Self>> {
        let ip = IpAddr::V4(ip);
        let service = mdns::query(ip, SPOTIFY_CONNECT_SERVICE, SPOTIFY_QUERY_TIMEOUT)?;
        Ok(service.map(|service| Self::new(service, ip)))
    }

    /// Build the device of the service found on the console at `ip`.
    fn new(service: mdns::Service, ip: IpAddr) -> Self {
        let mut addresses = service.addresses;
        addresses.retain(|a| *a != ip);
        addresses.sort();
        addresses.insert(0, ip);
        Self {
            hostname: printable(&service.hostname),
            addresses,
            port: service.port,
            txt: service
                .txt
                .iter()
                .map(|(k, v)| (printable(k), printable(v)))
                .collect(),
        }
    }
}

/// Whether a getInfo answer tells that the console does not allow being
/// woken up from Spotify. An answer that cannot be understood does not.
pub fn wake_forbidden(info: &str) -> bool {
    has_availability(info, AVAILABILITY_NOT_AUTHORIZED)
}

/// Whether a getInfo answer tells that the console is in rest mode, and can be
/// woken up. An answer that cannot be understood does not.
pub fn is_sleeping(info: &str) -> bool {
    has_availability(info, AVAILABILITY_SLEEP)
}

fn has_availability(info: &str, availability: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(info)
        .is_ok_and(|info| info["availability"] == availability)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    fn device(addresses: Vec<IpAddr>, port: u16, cpath: Option<&str>) -> SpotifyDevice {
        SpotifyDevice {
            hostname: "PS5-123.local".into(),
            addresses,
            port,
            txt: cpath
                .map(|c| vec![("CPath".to_string(), c.to_string())])
                .unwrap_or_default(),
        }
    }

    /// Serve a single HTTP request answering `body`; the thread returns the
    /// request received (request line, headers and body).
    fn serve_once(body: &'static str) -> (u16, JoinHandle<String>) {
        serve_once_with_status("200 OK", body)
    }

    /// Like [`serve_once`], answering with HTTP `status` (e.g. "200 OK").
    fn serve_once_with_status(
        status: &'static str,
        body: &'static str,
    ) -> (u16, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            let mut content_length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let lower = line.to_ascii_lowercase();
                if let Some(v) = lower.strip_prefix("content-length:") {
                    content_length = v.trim().parse().unwrap();
                }
                request.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let mut req_body = vec![0; content_length];
            reader.read_exact(&mut req_body).unwrap();
            request.push_str(&String::from_utf8(req_body).unwrap());
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            request
        });
        (port, server)
    }

    #[test]
    fn url_ipv4() {
        let dev = device(vec!["192.168.1.10".parse().unwrap()], 40000, Some("/zc/0"));
        assert_eq!(
            dev.endpoint_url().unwrap(),
            "http://192.168.1.10:40000/zc/0"
        );
    }

    #[test]
    fn url_ipv6_and_relative_cpath() {
        let dev = device(vec!["fd00::1".parse().unwrap()], 1234, Some("zc"));
        assert_eq!(dev.endpoint_url().unwrap(), "http://[fd00::1]:1234/zc");
    }

    #[test]
    fn url_uses_answering_address() {
        let ip: IpAddr = "192.168.1.10".parse().unwrap();
        let others: Vec<IpAddr> = vec!["10.0.0.1".parse().unwrap(), "fe80::1".parse().unwrap()];
        for addresses in [vec![], others.clone(), vec![others[0], ip, others[1]]] {
            let service = mdns::Service {
                instance: "SpZc-123._spotify-connect._tcp.local".into(),
                hostname: "PS5-123.local".into(),
                port: 1234,
                txt: vec![("CPath".into(), "/zc".into())],
                addresses,
            };
            let dev = SpotifyDevice::new(service, ip);
            assert_eq!(dev.endpoint_url().unwrap(), "http://192.168.1.10:1234/zc");
            assert_eq!(dev.addresses.iter().filter(|a| **a == ip).count(), 1);
        }
    }

    #[test]
    fn url_missing_cpath() {
        let dev = device(vec!["192.168.1.10".parse().unwrap()], 1, None);
        assert!(dev.endpoint_url().is_err());
    }

    #[test]
    fn wake_forbidden_detection() {
        assert!(wake_forbidden(
            r#"{"status":101,"availability":"NOT-AUTHORIZED"}"#
        ));
        for info in [
            r#"{"availability":"SLEEP"}"#,
            r#"{"availability":""}"#,
            r#"{"availability":1}"#,
            r#"{"remoteName":"NOT-AUTHORIZED"}"#,
            r#"["NOT-AUTHORIZED"]"#,
            "not json",
            "",
        ] {
            assert!(!wake_forbidden(info), "{info}");
        }
    }

    #[test]
    fn sleep_detection() {
        assert!(is_sleeping(r#"{"status":101,"availability":"SLEEP"}"#));
        for info in [
            r#"{"availability":"NOT-AUTHORIZED"}"#,
            r#"{"availability":""}"#,
            r#"{"remoteName":"SLEEP"}"#,
            "not json",
        ] {
            assert!(!is_sleeping(info), "{info}");
        }
    }

    #[test]
    fn answers_have_no_control_characters() {
        let (port, server) = serve_once("{\r\n\"availability\":\"SLEEP\"}\x1b[31m");
        let dev = device(vec!["127.0.0.1".parse().unwrap()], port, Some("/zc"));
        let info = dev.get_info().unwrap();
        assert_eq!(info, r#"{  "availability":"SLEEP"} [31m"#);
        server.join().unwrap();
    }

    #[test]
    fn get_info_over_http() {
        let (port, server) = serve_once(r#"{"status":101}"#);
        let dev = device(vec!["127.0.0.1".parse().unwrap()], port, Some("/zc/0"));
        assert_eq!(dev.get_info().unwrap(), r#"{"status":101}"#);
        assert!(
            server
                .join()
                .unwrap()
                .starts_with("GET /zc/0?action=getInfo HTTP/1.1")
        );
    }

    #[test]
    fn redirects_are_not_followed() {
        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        other.set_nonblocking(true).unwrap();
        let status = format!(
            "302 Found\r\nLocation: http://{}/",
            other.local_addr().unwrap()
        );
        let (port, server) = serve_once_with_status(status.leak(), "moved");
        let dev = device(vec!["127.0.0.1".parse().unwrap()], port, Some("/zc"));
        assert_eq!(dev.get_info().unwrap(), "moved");
        server.join().unwrap();
        assert!(other.accept().is_err());
    }

    #[test]
    fn add_user_over_http() {
        let (port, server) = serve_once(r#"{"status":203}"#);
        let dev = device(vec!["127.0.0.1".parse().unwrap()], port, Some("/zc/0"));
        assert_eq!(
            dev.add_user().unwrap().as_deref(),
            Some(r#"{"status":203}"#)
        );
        let request = server.join().unwrap();
        assert!(request.starts_with("POST /zc/0 HTTP/1.1"), "{request}");
        assert!(
            request
                .to_ascii_lowercase()
                .contains("content-type: application/x-www-form-urlencoded"),
            "{request}"
        );
        assert!(request.contains("action=addUser&"), "{request}");
        assert!(
            request.contains(&format!("deviceId={CLIENT_DEVICE_ID}")),
            "{request}"
        );
    }

    #[test]
    fn add_user_ignores_status_500() {
        let (port, server) = serve_once_with_status("500 Internal Server Error", "");
        let dev = device(vec!["127.0.0.1".parse().unwrap()], port, Some("/zc/0"));
        assert_eq!(dev.add_user().unwrap(), None);
        server.join().unwrap();

        // Other error statuses are still reported.
        let (port, server) = serve_once_with_status("404 Not Found", "");
        let dev = device(vec!["127.0.0.1".parse().unwrap()], port, Some("/zc/0"));
        assert!(dev.add_user().is_err());
        server.join().unwrap();
    }

    #[test]
    fn client_device_id_format() {
        assert_eq!(CLIENT_DEVICE_ID.len(), 40);
        assert!(CLIENT_DEVICE_ID.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
