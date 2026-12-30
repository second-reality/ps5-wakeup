//! ps5-wakeup: wake up a PS5 in rest mode through Spotify Connect.
//!
//! 1. Find PS5 consoles in rest mode with the PlayStation Device Discovery
//!    Protocol (see [`ps5_wakeup::ddp`]): they answer `620 Server Standby`. A console
//!    given by its IP address is asked directly, without a search.
//! 2. Ask each of those consoles for its Spotify Connect service, with an
//!    mDNS query sent directly to it (see [`ps5_wakeup::mdns`]).
//! 3. To wake a console, check with a `getInfo` request to its Spotify
//!    Connect (ZeroConf) endpoint that it allows it, then send an `addUser`
//!    request, as a Spotify client does when it selects the
//!    console, then poll the console with DDP until it is on.

use std::net::{IpAddr, Ipv4Addr};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};

use ps5_wakeup::ddp;
use ps5_wakeup::spotify::{
    AVAILABILITY_NOT_AUTHORIZED, ENABLE_WAKE_HELP, SpotifyDevice, wake_forbidden,
};
use ps5_wakeup::wake::{DEFAULT_WAKE_WAIT, Progress, WakeError, wake};

/// How long to wait for consoles to answer the DDP search, by default.
const DEFAULT_SEARCH_TIMEOUT: Duration = Duration::from_secs(2);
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

/// Warn that `console` does not allow being woken up from Spotify, and tell
/// how to enable it.
fn warn_wake_forbidden(console: &ddp::Console) {
    eprintln!(
        "warning: {} does not allow being woken up from Spotify ({AVAILABILITY_NOT_AUTHORIZED})",
        describe(console)
    );
    eprintln!("{ENABLE_WAKE_HELP}");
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
            .host_id()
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
    let found = ddp::search_all(timeout).map_err(|e| format!("console search failed: {e}"))?;
    // Even if consoles are found: the one wanted may be on this interface.
    for (ip, e) in &found.errors {
        eprintln!("warning: cannot search from {ip}: {e}");
    }
    let consoles: Vec<ddp::Console> = found
        .consoles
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
        Ok(None) => Err(format!("no PS5 console answered at {ip}")),
        Err(e) => Err(format!("cannot query the console at {ip}: {e}")),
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
            println!("{} is not in rest mode, skipping it", describe(&console));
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
        match SpotifyDevice::find(console.ip) {
            Ok(Some(dev)) => found.push((console, dev)),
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
    /// With an IP address, the console is queried directly, without a search.
    #[arg(short, long, value_name = "NAME|IP")]
    console: Option<String>,
    /// How long to wait for the console to leave rest mode once the wake-up
    /// request is sent, in seconds.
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

    let result = wake(&console, wait, |progress| match progress {
        Progress::Warning(e) => eprintln!("warning: {e}"),
        Progress::Retrying(e) => eprintln!("warning: {e}, retrying"),
        Progress::Sending => println!("Waking up {}...", describe(&console)),
        Progress::Answer(body) => println!("  addUser  = {body}"),
        Progress::Waiting => println!(
            "Waiting up to {}s for the console to leave rest mode...",
            wait.as_secs_f64()
        ),
    });
    match result {
        Ok(_) => {
            println!("{} is awake", console.name());
            Ok(())
        }
        Err(WakeError::Forbidden) => {
            warn_wake_forbidden(&console);
            Err(format!("cannot wake {}", describe(&console)))
        }
        Err(WakeError::Failed(e)) => Err(format!("cannot wake {}: {e}", describe(&console))),
    }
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
