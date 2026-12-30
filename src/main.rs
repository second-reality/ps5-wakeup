//! ps5-wakeup: wake up a PS5 in rest mode through Spotify Connect.
//!
//! 1. Discover Spotify Connect devices on the local network via mDNS,
//!    equivalent to `avahi-browse -rtp _spotify-connect._tcp`, and keep the
//!    PS5 consoles.
//! 2. Query each console's Spotify Connect (ZeroConf) HTTP endpoint,
//!    equivalent to `curl 'http://<ip>:<port><CPath>?action=getInfo'`, and
//!    keep the consoles in rest mode (`availability` = `SLEEP`).

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use mdns_sd::{ResolvedService, ServiceDaemon, ServiceEvent};

const SPOTIFY_CONNECT_SERVICE: &str = "_spotify-connect._tcp.local.";
/// mDNS hostname prefix advertised by PS5 consoles.
const PS5_HOSTNAME_PREFIX: &str = "PS5-";
const DEFAULT_BROWSE_TIMEOUT: Duration = Duration::from_secs(3);
/// Timeout for the whole HTTP request to a console.
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
/// Value of the getInfo `availability` field for a console in rest mode.
const AVAILABILITY_SLEEP: &str = "SLEEP";

/// Like the standard `println!`, but ignore write errors instead of
/// panicking: a closed output (e.g. `ps5-wakeup | head -1`) must not stop
/// the program.
macro_rules! println {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

/// Like the standard `eprintln!`, but ignore write errors, see `println!`.
macro_rules! eprintln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

/// A Spotify Connect device found on the network.
#[derive(Debug, Clone)]
struct SpotifyDevice {
    instance: String,
    hostname: String,
    /// Sorted, IPv4 addresses first.
    addresses: Vec<IpAddr>,
    port: u16,
    txt: Vec<(String, String)>,
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(HTTP_TIMEOUT))
        // Consoles are on the local network: ignore http_proxy.
        .proxy(None)
        .build()
        .into()
}

impl SpotifyDevice {
    fn is_ps5(&self) -> bool {
        self.hostname.starts_with(PS5_HOSTNAME_PREFIX)
    }

    /// Look up a TXT record value (keys are case-insensitive, RFC 6763).
    fn txt_value(&self, key: &str) -> Option<&str> {
        self.txt
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    /// URL of the Spotify Connect ZeroConf endpoint, built from the first
    /// address, the service port and the `CPath` TXT record.
    fn endpoint_url(&self) -> Result<String, String> {
        let ip = *self.addresses.first().ok_or("no address resolved")?;
        let cpath = self.txt_value("CPath").ok_or("no CPath TXT record")?;
        let sep = if cpath.starts_with('/') { "" } else { "/" };
        let addr = SocketAddr::new(ip, self.port);
        Ok(format!("http://{addr}{sep}{cpath}"))
    }

    /// Query the console's ZeroConf `getInfo` action and return the raw body.
    fn get_info(&self) -> Result<String, String> {
        let url = format!("{}?action=getInfo", self.endpoint_url()?);
        http_agent()
            .get(&url)
            .call()
            .and_then(|mut resp| resp.body_mut().read_to_string())
            .map_err(|e| format!("GET {url}: {e}"))
    }

    /// Short human readable description: instance, hostname and address.
    fn describe(&self) -> String {
        match self.addresses.first() {
            Some(ip) => format!("{} ({}, {ip})", self.instance, self.hostname),
            None => format!("{} ({})", self.instance, self.hostname),
        }
    }
}

impl From<&ResolvedService> for SpotifyDevice {
    fn from(svc: &ResolvedService) -> Self {
        let fullname = svc.get_fullname();
        let instance = fullname
            .strip_suffix(SPOTIFY_CONNECT_SERVICE)
            .map(|s| s.trim_end_matches('.'))
            .unwrap_or(fullname);
        let mut addresses: Vec<IpAddr> =
            svc.get_addresses().iter().map(|a| a.to_ip_addr()).collect();
        addresses.sort();
        let txt = svc
            .get_properties()
            .iter()
            .map(|p| (p.key().to_string(), p.val_str().to_string()))
            .collect();
        Self {
            instance: mdns_sd::instance_name_unescaped(instance),
            hostname: svc.get_hostname().to_string(),
            addresses,
            port: svc.get_port(),
            txt,
        }
    }
}

/// Browse the network for Spotify Connect devices during `timeout`.
fn discover_spotify_devices(timeout: Duration) -> mdns_sd::Result<Vec<SpotifyDevice>> {
    let daemon = ServiceDaemon::new()?;
    let receiver = daemon.browse(SPOTIFY_CONNECT_SERVICE)?;

    // Keyed by fullname so that repeated resolutions of the same instance merge.
    let mut devices: BTreeMap<String, SpotifyDevice> = BTreeMap::new();
    let deadline = Instant::now() + timeout;

    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        match receiver.recv_timeout(remaining) {
            Ok(ServiceEvent::ServiceResolved(svc)) => {
                devices.insert(svc.get_fullname().to_string(), SpotifyDevice::from(&*svc));
            }
            Ok(ServiceEvent::ServiceRemoved(_, fullname)) => {
                devices.remove(&fullname);
            }
            Ok(_) => {}
            Err(_) => break, // timeout or daemon gone
        }
    }

    // Best effort cleanup; errors here are irrelevant to the result.
    let _ = daemon.stop_browse(SPOTIFY_CONNECT_SERVICE);
    let _ = daemon.shutdown();

    Ok(devices.into_values().collect())
}

/// Extract the `availability` field of a getInfo JSON answer.
/// A console in rest mode reports [`AVAILABILITY_SLEEP`].
fn availability(body: &str) -> Result<String, String> {
    let info: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("invalid getInfo answer: {e}"))?;
    match info.get("availability") {
        Some(serde_json::Value::String(a)) => Ok(a.clone()),
        Some(other) => Err(format!("invalid availability field: {other}")),
        None => Err("getInfo answer has no availability field".to_string()),
    }
}

/// Result of looking for consoles in rest mode.
struct Probe {
    /// PS5 consoles in rest mode.
    sleeping: Vec<SpotifyDevice>,
    /// Whether querying at least one console failed.
    had_errors: bool,
}

/// Find PS5 consoles on the network and keep those in rest mode.
///
/// With `verbose`, print every detail of each console found (mDNS data and
/// raw getInfo answer); otherwise print one line per console.
fn find_sleeping_consoles(timeout: Duration, verbose: bool) -> Result<Probe, String> {
    eprintln!(
        "Browsing {SPOTIFY_CONNECT_SERVICE} for {:.1}s...",
        timeout.as_secs_f64()
    );
    let consoles: Vec<SpotifyDevice> = discover_spotify_devices(timeout)
        .map_err(|e| format!("mDNS browse failed: {e}"))?
        .into_iter()
        .filter(SpotifyDevice::is_ps5)
        .collect();

    if consoles.is_empty() {
        return Err("no PS5 console found on the network".to_string());
    }

    let mut probe = Probe {
        sleeping: Vec::new(),
        had_errors: false,
    };
    for dev in consoles {
        if verbose {
            println!("{}", dev.instance);
            println!("  hostname = {}", dev.hostname);
            let addresses: Vec<String> = dev.addresses.iter().map(IpAddr::to_string).collect();
            println!("  address  = {}", addresses.join(", "));
            println!("  port     = {}", dev.port);
            for (k, v) in &dev.txt {
                println!("  txt      = {k}={v}");
            }
        } else {
            println!("{}", dev.describe());
        }
        let result = dev.get_info().and_then(|body| {
            if verbose {
                println!("  getInfo  = {body}");
            }
            availability(&body)
        });
        match result {
            Ok(a) if a == AVAILABILITY_SLEEP => {
                println!("  => console is in rest mode");
                probe.sleeping.push(dev);
            }
            Ok(a) => {
                println!("  => console is not in rest mode (availability = \"{a}\"), discarded")
            }
            Err(e) => {
                eprintln!("error: {}: {e}", dev.instance);
                probe.had_errors = true;
            }
        }
    }

    if probe.sleeping.is_empty() {
        return Err("no PS5 console in rest mode".to_string());
    }
    Ok(probe)
}

/// Wake up a PS5 in rest mode through Spotify Connect.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Search the local network for PS5 consoles exposing Spotify Connect (mDNS).
    FindConsole {
        /// How long to browse the network, in seconds.
        #[arg(short, long, default_value_t = DEFAULT_BROWSE_TIMEOUT.as_secs_f64(), value_parser = parse_timeout)]
        timeout: f64,
    },
}

/// Longest duration accepted on the command line (one day), so that
/// computing a deadline cannot overflow.
const MAX_SECS: f64 = 86400.0;

/// Parse a duration in seconds given on the command line.
fn parse_secs(value: &str) -> Result<f64, String> {
    let secs: f64 = value
        .parse()
        .map_err(|_| format!("invalid number: {value}"))?;
    Duration::try_from_secs_f64(secs).map_err(|e| e.to_string())?;
    if secs > MAX_SECS {
        return Err(format!("must be at most {MAX_SECS} seconds"));
    }
    Ok(secs)
}

/// Like [`parse_secs`], but zero is rejected: nothing could be found.
fn parse_timeout(value: &str) -> Result<f64, String> {
    let secs = parse_secs(value)?;
    if secs == 0.0 {
        return Err("must be greater than 0".to_string());
    }
    Ok(secs)
}

fn cmd_find_console(timeout: Duration) -> Result<(), String> {
    let probe = find_sleeping_consoles(timeout, true)?;
    if probe.had_errors {
        return Err("some consoles could not be queried".to_string());
    }
    Ok(())
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::FindConsole { timeout } => cmd_find_console(Duration::from_secs_f64(timeout)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    fn device(addresses: Vec<IpAddr>, port: u16, cpath: Option<&str>) -> SpotifyDevice {
        SpotifyDevice {
            instance: "PS5".into(),
            hostname: "PS5-123.local.".into(),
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
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
    fn url_missing_cpath() {
        let dev = device(vec!["192.168.1.10".parse().unwrap()], 1, None);
        assert!(dev.endpoint_url().is_err());
    }

    #[test]
    fn availability_field() {
        assert_eq!(
            availability(r#"{"availability":"SLEEP"}"#).unwrap(),
            AVAILABILITY_SLEEP
        );
        assert_eq!(availability(r#"{"availability":""}"#).unwrap(), "");
        assert!(availability(r#"{"availability":1}"#).is_err());
        assert!(availability(r#"{"status":101}"#).is_err());
        assert!(availability("not json").is_err());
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
    fn duration_parsing() {
        assert_eq!(parse_secs("1.5"), Ok(1.5));
        assert_eq!(parse_secs("0"), Ok(0.0));
        assert_eq!(parse_timeout("1.5"), Ok(1.5));
        assert!(parse_timeout("0").is_err());
        for value in ["-1", "nan", "inf", "1e19", "abc"] {
            assert!(parse_secs(value).is_err(), "{value}");
            assert!(parse_timeout(value).is_err(), "{value}");
        }
    }
}
