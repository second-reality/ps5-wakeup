//! ps5-wakeup: wake up a PS5 in rest mode through Spotify Connect.
//!
//! Step 1: discover Spotify Connect devices on the local network via mDNS,
//! equivalent to `avahi-browse -rtp _spotify-connect._tcp`.

use std::collections::BTreeMap;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use mdns_sd::{ResolvedService, ServiceDaemon, ServiceEvent};

const SPOTIFY_CONNECT_SERVICE: &str = "_spotify-connect._tcp.local.";
/// mDNS hostname prefix advertised by PS5 consoles.
const PS5_HOSTNAME_PREFIX: &str = "PS5-";
const DEFAULT_BROWSE_TIMEOUT: Duration = Duration::from_secs(3);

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
    addresses: Vec<String>,
    port: u16,
    txt: Vec<(String, String)>,
}

impl SpotifyDevice {
    fn is_ps5(&self) -> bool {
        self.hostname.starts_with(PS5_HOSTNAME_PREFIX)
    }
}

impl From<&ResolvedService> for SpotifyDevice {
    fn from(svc: &ResolvedService) -> Self {
        let fullname = svc.get_fullname();
        let instance = fullname
            .strip_suffix(SPOTIFY_CONNECT_SERVICE)
            .map(|s| s.trim_end_matches('.'))
            .unwrap_or(fullname);
        let mut addresses: Vec<String> =
            svc.get_addresses().iter().map(|a| a.to_string()).collect();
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

fn cmd_find_console(timeout: Duration) -> ExitCode {
    eprintln!(
        "Browsing {SPOTIFY_CONNECT_SERVICE} for {:.1}s...",
        timeout.as_secs_f64()
    );
    let consoles: Vec<SpotifyDevice> = match discover_spotify_devices(timeout) {
        Ok(d) => d.into_iter().filter(SpotifyDevice::is_ps5).collect(),
        Err(e) => {
            eprintln!("error: mDNS browse failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    if consoles.is_empty() {
        eprintln!("No PS5 console found.");
        return ExitCode::FAILURE;
    }

    for dev in &consoles {
        println!("{}", dev.instance);
        println!("  hostname = {}", dev.hostname);
        println!("  address  = {}", dev.addresses.join(", "));
        println!("  port     = {}", dev.port);
        for (k, v) in &dev.txt {
            println!("  txt      = {k}={v}");
        }
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::FindConsole { timeout } => cmd_find_console(Duration::from_secs_f64(timeout)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
