//! ps5-wakeup: wake up a PS5 in rest mode through Spotify Connect.
//!
//! 1. Find PS5 consoles in rest mode with the PlayStation Device Discovery
//!    Protocol (see [`ddp`]): they answer `620 Server Standby`. A console
//!    given by its IP address is asked directly, without a search.
//! 2. Ask each of those consoles for its Spotify Connect service, with an
//!    mDNS query sent directly to it (see [`mdns`]).
//! 3. To wake a console, check with a `getInfo` request to its Spotify
//!    Connect (ZeroConf) endpoint that it allows it, then send an `addUser`
//!    request, as a Spotify client does when it selects the
//!    console, then poll the console with DDP until it is on.

mod ddp;
mod mdns;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::{Args, Parser, Subcommand};

const SPOTIFY_CONNECT_SERVICE: &str = "_spotify-connect._tcp.local";
/// How long to wait for consoles to answer the DDP search, by default.
const DEFAULT_SEARCH_TIMEOUT: Duration = Duration::from_secs(2);
/// How long to wait for a console to answer the Spotify Connect query.
/// It is asked directly, so it normally answers at once.
const SPOTIFY_QUERY_TIMEOUT: Duration = Duration::from_secs(10);
/// Timeout for the whole HTTP request to a console.
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);

/// How long to wait for a console to leave rest mode after `addUser`.
const DEFAULT_WAKE_WAIT: Duration = Duration::from_secs(60);
/// Delay between two DDP polls while waiting for the console to wake.
const WAKE_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Name and identifier this tool presents itself with in `addUser`.
const CLIENT_DEVICE_NAME: &str = "ps5-wakeup";
/// 40 hexadecimal digits, like the ids Spotify clients send
/// ("ps5-wakeup" in ASCII, zero padded).
const CLIENT_DEVICE_ID: &str = "7073352d77616b65757000000000000000000000";
/// ZeroConf protocol version sent in `addUser`.
const ZEROCONF_VERSION: &str = "2.7.1";
/// Value of the getInfo `availability` field for a console which does not
/// allow being woken up from Spotify.
const AVAILABILITY_NOT_AUTHORIZED: &str = "NOT-AUTHORIZED";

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
    /// Hostname, without the trailing dot, e.g. `PS5-268AAD.local`.
    hostname: String,
    /// The address the console answered from, then the other ones it
    /// advertises, which may not be reachable from here.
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

    /// Send a ZeroConf `addUser` request and return the raw body.
    ///
    /// We have no Spotify credentials, so the login fields are empty: the
    /// request only serves to make the console come out of rest mode.
    ///
    /// A console in rest mode answers with HTTP status 500, which is
    /// expected: `Ok(None)` is returned in this case.
    fn add_user(&self) -> Result<Option<String>, String> {
        let url = self.endpoint_url()?;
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
            .map(Some)
            .or_else(|e| match e {
                ureq::Error::StatusCode(500) => Ok(None),
                e => Err(format!("POST {url}: {e}")),
            })
    }
}

impl SpotifyDevice {
    /// Build the device of the service found on the console at `ip`.
    fn new(service: mdns::Service, ip: IpAddr) -> Self {
        let mut addresses = service.addresses;
        addresses.retain(|a| *a != ip);
        addresses.sort();
        addresses.insert(0, ip);
        Self {
            hostname: service.hostname,
            addresses,
            port: service.port,
            txt: service.txt,
        }
    }
}

/// Whether a getInfo answer tells that the console does not allow being
/// woken up from Spotify. An answer that cannot be understood does not.
fn wake_forbidden(info: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(info)
        .is_ok_and(|info| info["availability"] == AVAILABILITY_NOT_AUTHORIZED)
}

/// Warn that `console` does not allow being woken up from Spotify, and tell
/// how to enable it.
fn warn_wake_forbidden(console: &ddp::Console) {
    eprintln!(
        "warning: {} does not allow wake up from Spotify ({AVAILABILITY_NOT_AUTHORIZED})",
        describe(console)
    );
    eprintln!(
        "To enable wakeup from Spotify, enable:\n\
         Settings -> System -> Power Saving -> Features available in Rest mode -> \
         Enable Turning On PS5 from Spotify"
    );
}

/// Short human readable description of a console: name and address.
fn describe(console: &ddp::Console) -> String {
    format!("{} ({})", console.name(), console.ip)
}

/// Whether `name` designates `console`: its name (case-insensitive), its
/// IP address or its host id.
fn matches(console: &ddp::Console, name: &str) -> bool {
    name.eq_ignore_ascii_case(console.name())
        || name.parse::<IpAddr>() == Ok(IpAddr::V4(console.ip))
        || console
            .field("host-id")
            .is_some_and(|id| name.eq_ignore_ascii_case(id))
}

/// Result of looking for consoles in rest mode.
struct Probe {
    /// PS5 consoles in rest mode.
    sleeping: Vec<ddp::Console>,
    /// PS5 consoles not in rest mode.
    awake: Vec<ddp::Console>,
}

/// Find PS5 consoles on the network and tell which ones are in rest mode.
fn find_sleeping_consoles(timeout: Duration) -> Result<Probe, String> {
    eprintln!("Looking for PS5 consoles ({}s)", timeout.as_secs_f64());
    let consoles: Vec<ddp::Console> = ddp::search_all(timeout)
        .map_err(|e| format!("console search failed: {e}"))?
        .into_iter()
        .filter(ddp::Console::is_ps5)
        .collect();

    if consoles.is_empty() {
        return Err("no PS5 console found on the network".to_string());
    }
    Ok(sort_consoles(consoles))
}

/// Ask the console at `ip` for its state, without searching the network.
fn probe_console(ip: Ipv4Addr, timeout: Duration) -> Result<Probe, String> {
    eprintln!("Asking the console at {ip} for its state");
    match ddp::query(ip, timeout) {
        Ok(Some(console)) if console.is_ps5() => Ok(sort_consoles(vec![console])),
        Ok(Some(console)) => Err(format!("{} is not a PS5 console", describe(&console))),
        Ok(None) => Err(format!("no PS5 console answers at {ip}")),
        Err(e) => Err(format!("cannot ask the console at {ip}: {e}")),
    }
}

/// Tell which consoles are in rest mode.
fn sort_consoles(consoles: Vec<ddp::Console>) -> Probe {
    let mut probe = Probe {
        sleeping: Vec::new(),
        awake: Vec::new(),
    };
    for console in consoles {
        if console.in_standby() {
            println!("{} is in rest mode", describe(&console));
            probe.sleeping.push(console);
        } else {
            println!("{} is not in rest mode, discarded", describe(&console));
            probe.awake.push(console);
        }
    }

    if probe.sleeping.is_empty() {
        eprintln!("warning: no PS5 console in rest mode");
    }
    probe
}

/// Find the Spotify Connect device of each console. Consoles without one
/// are reported and left out. Also return whether a query failed.
fn find_spotify_devices(consoles: Vec<ddp::Console>) -> (Vec<(ddp::Console, SpotifyDevice)>, bool) {
    let mut found = Vec::new();
    let mut had_errors = false;
    for console in consoles {
        let ip = IpAddr::V4(console.ip);
        match mdns::query(ip, SPOTIFY_CONNECT_SERVICE, SPOTIFY_QUERY_TIMEOUT) {
            Ok(Some(service)) => found.push((console, SpotifyDevice::new(service, ip))),
            Ok(None) => eprintln!(
                "warning: {}: no Spotify Connect service found",
                describe(&console)
            ),
            Err(e) => {
                eprintln!("error: {}: mDNS query failed: {e}", describe(&console));
                had_errors = true;
            }
        }
    }
    (found, had_errors)
}

/// Pick the console to wake among those in rest mode: the one matching
/// `name` if given, else the only one found. Return `None` if there is
/// nothing to wake: the console is already `awake`, or none was asked for
/// and none is in rest mode.
fn select_console(
    sleeping: Vec<ddp::Console>,
    awake: &[ddp::Console],
    name: Option<&str>,
) -> Result<Option<ddp::Console>, String> {
    let list = |consoles: &[ddp::Console]| {
        consoles
            .iter()
            .map(|c| format!("\n  {}", describe(c)))
            .collect::<String>()
    };
    match name {
        Some(name) => {
            let all = list(&sleeping) + &list(awake);
            let mut matching: Vec<_> = sleeping.into_iter().filter(|c| matches(c, name)).collect();
            if matching.len() > 1 {
                return Err(format!(
                    "several consoles in rest mode match \"{name}\", choose one by IP address:{}",
                    list(&matching)
                ));
            }
            match matching.pop() {
                Some(console) => Ok(Some(console)),
                None if awake.iter().any(|c| matches(c, name)) => Ok(None),
                None => Err(format!("no console matches \"{name}\", candidates:{all}")),
            }
        }
        None if sleeping.len() <= 1 => Ok(sleeping.into_iter().next()),
        None => Err(format!(
            "several consoles in rest mode, choose one with --console:{}",
            list(&sleeping)
        )),
    }
}

/// Poll the console with DDP until it is on or `wait` expires.
/// Missing answers are tolerated: the console may not answer while it wakes.
fn wait_awake(console: &ddp::Console, wait: Duration) -> Result<(), String> {
    let deadline = Instant::now() + wait;
    loop {
        let last = match ddp::query(console.ip, WAKE_POLL_INTERVAL) {
            Ok(Some(c)) if c.is_on() => return Ok(()),
            Ok(Some(c)) => format!("{} {}", c.status, c.status_text),
            Ok(None) => "no answer".to_string(),
            Err(e) => e.to_string(),
        };
        if Instant::now() >= deadline {
            return Err(format!(
                "console did not wake up within {:.0}s (last state: {last})",
                wait.as_secs_f64()
            ));
        }
        // query() returns early when the console answers: pace the polls.
        std::thread::sleep(
            WAKE_POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

/// Wake up a PS5 in rest mode through Spotify Connect.
///
/// Without a command, run wake-console (its options are accepted as well).
#[derive(Parser)]
#[command(version, about, args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Options of the default command, wake-console.
    #[command(flatten)]
    wake: WakeArgs,
}

#[derive(Args)]
struct WakeArgs {
    /// How long to look for PS5 consoles on the network, in seconds.
    #[arg(short, long, default_value_t = DEFAULT_SEARCH_TIMEOUT.as_secs_f64(), value_parser = parse_timeout)]
    timeout: f64,
    /// Console to wake: name (e.g. PS5-017) or IP address.
    /// Optional when a single console in rest mode is found.
    /// With an IP address, the console is asked directly: no search.
    #[arg(short, long, value_name = "NAME|IP")]
    console: Option<String>,
    /// How long to wait for the console to leave rest mode, in seconds.
    #[arg(short, long, default_value_t = DEFAULT_WAKE_WAIT.as_secs_f64(), value_parser = parse_secs)]
    wait: f64,
}

#[derive(Subcommand)]
enum Command {
    /// Search the local network for PS5 consoles in rest mode and their
    /// Spotify Connect service.
    FindConsole {
        /// How long to look for PS5 consoles on the network, in seconds.
        #[arg(short, long, default_value_t = DEFAULT_SEARCH_TIMEOUT.as_secs_f64(), value_parser = parse_timeout)]
        timeout: f64,
    },
    /// Wake up a PS5 console in rest mode (default command).
    WakeConsole(WakeArgs),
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
    let sleeping = find_sleeping_consoles(timeout)?.sleeping;
    if sleeping.is_empty() {
        return Ok(());
    }

    let (devices, mut had_errors) = find_spotify_devices(sleeping);
    for (console, dev) in devices {
        println!("{}", describe(&console));
        for (k, v) in &console.fields {
            println!("  ddp      = {k}:{v}");
        }
        println!("  hostname = {}", dev.hostname);
        let addresses: Vec<String> = dev.addresses.iter().map(IpAddr::to_string).collect();
        println!("  address  = {}", addresses.join(", "));
        println!("  port     = {}", dev.port);
        for (k, v) in &dev.txt {
            println!("  txt      = {k}={v}");
        }
        match dev.get_info() {
            Ok(body) => {
                println!("  getInfo  = {body}");
                if wake_forbidden(&body) {
                    warn_wake_forbidden(&console);
                }
            }
            Err(e) => {
                eprintln!("error: {}: {e}", console.name());
                had_errors = true;
            }
        }
    }
    if had_errors {
        return Err("some consoles could not be queried".to_string());
    }
    Ok(())
}

fn cmd_wake_console(args: &WakeArgs) -> Result<(), String> {
    let timeout = Duration::from_secs_f64(args.timeout);
    let wait = Duration::from_secs_f64(args.wait);
    // No need to search for a console whose address is known.
    let ip = args.console.as_ref().and_then(|name| name.parse().ok());
    let probe = match ip {
        Some(ip) => probe_console(ip, timeout)?,
        None => find_sleeping_consoles(timeout)?,
    };
    let Some(console) = select_console(probe.sleeping, &probe.awake, args.console.as_deref())?
    else {
        // Nothing to wake up; sort_consoles() already told so.
        return Ok(());
    };
    let (devices, _) = find_spotify_devices(vec![console]);
    let Some((console, dev)) = devices.into_iter().next() else {
        return Err("cannot wake the console without Spotify Connect".to_string());
    };

    // Without a valid endpoint no request can be sent: fail now rather
    // than wait for a console that has no reason to wake.
    dev.endpoint_url()
        .map_err(|e| format!("cannot wake {}: {e}", describe(&console)))?;

    match dev.get_info() {
        Ok(body) if wake_forbidden(&body) => {
            warn_wake_forbidden(&console);
            return Err(format!("cannot wake {}", describe(&console)));
        }
        Ok(_) => {}
        // Not enough to give up: addUser may still work.
        Err(e) => eprintln!("warning: {e}"),
    }

    println!("Waking up {}...", describe(&console));
    // The console may answer with an error status since we send no
    // credentials, or drop the connection while waking: only the state
    // polled afterwards tells whether it worked.
    match dev.add_user() {
        Ok(Some(body)) => println!("  addUser  = {body}"),
        Ok(None) => {} // HTTP 500, expected
        Err(e) => eprintln!("warning: {e}"),
    }

    println!(
        "Waiting up to {:.0}s for the console to leave rest mode...",
        wait.as_secs_f64()
    );
    wait_awake(&console, wait)?;
    println!("{} is awake", console.name());
    Ok(())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Some(Command::FindConsole { timeout }) => {
            cmd_find_console(Duration::from_secs_f64(timeout))
        }
        Some(Command::WakeConsole(args)) => cmd_wake_console(&args),
        None => cmd_wake_console(&cli.wake),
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

    fn console(ip: &str, name: &str) -> ddp::Console {
        let answer = format!(
            "HTTP/1.1 620 Server Standby\nhost-id:9047482{name}\nhost-type:PS5\nhost-name:{name}\n"
        );
        ddp::parse_answer(ip.parse().unwrap(), answer.as_bytes()).unwrap()
    }

    #[test]
    fn probe_console_without_answer() {
        // TEST-NET-1 (RFC 5737): nothing answers there.
        let ip = "192.0.2.1".parse().unwrap();
        let err = probe_console(ip, Duration::from_millis(50)).err().unwrap();
        assert!(err.contains("192.0.2.1"), "{err}");
    }

    #[test]
    fn console_matching() {
        let c = console("192.168.1.10", "PS5-017");
        for name in ["PS5-017", "ps5-017", "192.168.1.10", "9047482PS5-017"] {
            assert!(matches(&c, name), "{name}");
        }
        for name in ["PS5-018", "192.168.1.11", "PS5"] {
            assert!(!matches(&c, name), "{name}");
        }
    }

    #[test]
    fn console_selection_ambiguous_name() {
        let a = console("192.168.1.10", "PS5-A");
        let b = console("192.168.1.11", "PS5-A");
        let consoles = vec![a, b];
        let err = select_console(consoles.clone(), &[], Some("PS5-A")).unwrap_err();
        assert!(
            err.contains("192.168.1.10") && err.contains("192.168.1.11"),
            "{err}"
        );
        assert!(select_console(consoles, &[], Some("192.168.1.11")).is_ok());
    }

    #[test]
    fn console_selection() {
        let a = console("192.168.1.10", "PS5-A");
        let b = console("192.168.1.11", "PS5-B");

        // A single console is picked without a name.
        let only = select_console(vec![a.clone()], &[], None).unwrap().unwrap();
        assert_eq!(only.name(), "PS5-A");
        // Several consoles require a name.
        let err = select_console(vec![a.clone(), b.clone()], &[], None).unwrap_err();
        assert!(err.contains("--console"), "{err}");
        let picked = select_console(vec![a.clone(), b.clone()], &[], Some("192.168.1.11"))
            .unwrap()
            .unwrap();
        assert_eq!(picked.name(), "PS5-B");
        let picked = select_console(vec![a.clone(), b.clone()], &[], Some("ps5-a"))
            .unwrap()
            .unwrap();
        assert_eq!(picked.name(), "PS5-A");
        assert!(select_console(vec![a.clone(), b.clone()], &[], Some("PS5-C")).is_err());

        // Nothing to wake: no console in rest mode, or the one asked for is
        // already awake. An unknown name is an error in any case.
        let awake = [b];
        assert!(select_console(vec![], &awake, None).unwrap().is_none());
        for sleeping in [vec![], vec![a]] {
            let picked = select_console(sleeping.clone(), &awake, Some("192.168.1.11"));
            assert!(picked.unwrap().is_none());
            let err = select_console(sleeping, &awake, Some("PS5-C")).unwrap_err();
            assert!(err.contains("PS5-B"), "{err}");
        }
    }

    #[test]
    fn default_command_is_wake_console() {
        use clap::CommandFactory;
        Cli::command().debug_assert();

        let cli = Cli::try_parse_from(["ps5-wakeup"]).unwrap();
        assert!(cli.command.is_none());
        assert_eq!(cli.wake.timeout, DEFAULT_SEARCH_TIMEOUT.as_secs_f64());

        let cli = Cli::try_parse_from(["ps5-wakeup", "-c", "PS5-A", "-w", "10"]).unwrap();
        assert!(cli.command.is_none());
        assert_eq!(cli.wake.console.as_deref(), Some("PS5-A"));
        assert_eq!(cli.wake.wait, 10.0);

        let cli = Cli::try_parse_from(["ps5-wakeup", "wake-console", "-c", "PS5-B"]).unwrap();
        assert!(
            matches!(cli.command, Some(Command::WakeConsole(ref a)) if a.console.as_deref() == Some("PS5-B"))
        );

        assert!(matches!(
            Cli::try_parse_from(["ps5-wakeup", "find-console"])
                .unwrap()
                .command,
            Some(Command::FindConsole { .. })
        ));
        // Top level options belong to wake-console only.
        assert!(Cli::try_parse_from(["ps5-wakeup", "-c", "PS5-A", "find-console"]).is_err());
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
