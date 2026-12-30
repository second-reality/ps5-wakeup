//! Wake up a console through Spotify Connect.

use std::io;
use std::time::{Duration, Instant};

use crate::ddp::{self, Console};
use crate::spotify::{SpotifyDevice, is_sleeping, wake_forbidden};

/// How long to wait for a console to leave rest mode, from the first `addUser`.
pub const DEFAULT_WAKE_WAIT: Duration = Duration::from_secs(60);
/// Delay between two DDP polls while waiting for the console to wake.
const WAKE_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// How long to send the wake-up request again when it fails, to a sleeping
/// console: one which just entered rest mode may not answer yet.
const RETRY_TIME: Duration = Duration::from_secs(30);
/// Delay before trying again.
const RETRY_INTERVAL: Duration = Duration::from_secs(1);

/// Step of a wake-up, reported while it goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// Something failed, but the console may still wake up.
    Warning(String),
    /// The wake-up request is about to be sent.
    Sending,
    /// The console did not answer, and is about to be asked again.
    Retrying(String),
    /// The console answered the wake-up request.
    Answer(String),
    /// Waiting for the console to be on.
    Waiting,
}

/// Why a console could not be woken up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeError {
    /// The console does not allow being woken up from Spotify, see
    /// [`ENABLE_WAKE_HELP`](crate::spotify::ENABLE_WAKE_HELP).
    Forbidden,
    Failed(String),
}

/// Wake up `console`, and return its new state. `wait` is how long it has to
/// be on, from the first wake-up request.
///
/// A console which cannot be reached is not asked again: only one known to be
/// sleeping, from its getInfo answer, may be sent several wake-up requests.
pub fn wake(
    console: &Console,
    wait: Duration,
    report: impl FnMut(Progress),
) -> Result<Console, WakeError> {
    let dev = SpotifyDevice::find(console.ip)
        .map_err(|e| WakeError::Failed(format!("mDNS query failed: {e}")))?
        .ok_or_else(|| WakeError::Failed("no Spotify Connect service found".to_string()))?;
    wake_device(&dev, console, wait, report)
}

/// [`wake`] once the Spotify Connect device of `console` is known.
fn wake_device(
    dev: &SpotifyDevice,
    console: &Console,
    wait: Duration,
    mut report: impl FnMut(Progress),
) -> Result<Console, WakeError> {
    let info = dev.get_info().map_err(WakeError::Failed)?;
    if wake_forbidden(&info) {
        return Err(WakeError::Forbidden);
    }
    let retry = if is_sleeping(&info) {
        RETRY_TIME.min(wait)
    } else {
        Duration::ZERO
    };

    report(Progress::Sending);
    let deadline = Instant::now() + wait;
    if let Some(console) = send_request(dev, console, retry, &mut report) {
        return Ok(console);
    }

    report(Progress::Waiting);
    wait_awake(console, deadline, wait).map_err(WakeError::Failed)
}

/// Ask `console` for its state. Ignore the answer of another console, which
/// got its address meanwhile.
fn query_state(console: &Console) -> io::Result<Option<Console>> {
    let answer = ddp::query(console.ip, WAKE_POLL_INTERVAL)?;
    Ok(answer.filter(|answer| answer.may_be(console)))
}

/// Send the wake-up request to `console`, again for at most `retry` while it
/// fails. Return the state of the console if it is already on.
///
/// The console may answer with an error status since we send no credentials,
/// or drop the connection while waking: only its state tells whether it
/// worked.
fn send_request(
    dev: &SpotifyDevice,
    console: &Console,
    retry: Duration,
    report: &mut impl FnMut(Progress),
) -> Option<Console> {
    let deadline = Instant::now() + retry;
    loop {
        let error = match dev.add_user() {
            Ok(Some(body)) => {
                report(Progress::Answer(body));
                return None;
            }
            Ok(None) => return None, // HTTP 500, expected
            Err(e) => e,
        };
        // The request may have been received even without an answer.
        if let Ok(Some(console)) = query_state(console)
            && console.is_on()
        {
            return Some(console);
        }
        if Instant::now() + RETRY_INTERVAL >= deadline {
            report(Progress::Warning(error));
            return None;
        }
        report(Progress::Retrying(error));
        std::thread::sleep(RETRY_INTERVAL);
    }
}

/// Poll the console with DDP until it is on or `deadline`, which is `wait`
/// after the first request, and return its last state.
/// Missing answers are tolerated: the console may not answer while it wakes.
fn wait_awake(console: &Console, deadline: Instant, wait: Duration) -> Result<Console, String> {
    loop {
        let last = match query_state(console) {
            Ok(Some(c)) if c.is_on() => return Ok(c),
            Ok(Some(c)) => format!("{} {}", c.status, c.status_text),
            Ok(None) => "no answer".to_string(),
            Err(e) => e.to_string(),
        };
        if Instant::now() >= deadline {
            return Err(format!(
                "console did not wake up within {}s (last state: {last})",
                wait.as_secs_f64()
            ));
        }
        // query() returns early when the console answers: pace the polls.
        std::thread::sleep(
            WAKE_POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpListener};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn console() -> Console {
        ddp::parse_answer(
            Ipv4Addr::LOCALHOST,
            b"HTTP/1.1 620 Server Standby\nhost-id:A\nhost-type:PS5\n",
        )
        .unwrap()
    }

    /// Serve a Spotify Connect device which answers getInfo with `info`, or
    /// drops the connection if there is none, and drops the first `failures`
    /// addUser requests. Also return the number of connections, counted.
    fn serve(info: Option<&'static str>, failures: usize) -> (SpotifyDevice, Arc<AtomicUsize>) {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let dev = SpotifyDevice {
            hostname: "PS5.local".to_string(),
            addresses: vec![Ipv4Addr::LOCALHOST.into()],
            port: server.local_addr().unwrap().port(),
            txt: vec![("CPath".to_string(), "/zc".to_string())],
        };
        let connections = Arc::new(AtomicUsize::new(0));
        let counter = connections.clone();
        std::thread::spawn(move || {
            let mut requests = 0;
            for stream in server.incoming() {
                counter.fetch_add(1, Ordering::SeqCst);
                let mut stream = stream.unwrap();
                // Read the whole request, up to the last field of its form for
                // addUser: else closing the connection could discard the
                // answer.
                let mut request = Vec::new();
                let is_get = |request: &[u8]| request.starts_with(b"GET");
                while !request.ends_with(b"version=2.7.1")
                    && !(is_get(&request) && request.ends_with(b"\r\n\r\n"))
                {
                    let mut buf = [0; 4096];
                    let n = stream.read(&mut buf).unwrap();
                    assert_ne!(n, 0, "incomplete request");
                    request.extend_from_slice(&buf[..n]);
                }
                let answer = if is_get(&request) {
                    info
                } else {
                    requests += 1;
                    (requests > failures).then_some("ok")
                };
                if let Some(body) = answer {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            }
        });
        (dev, connections)
    }

    /// Wake up a device which never turns on: return the error and what was
    /// reported.
    fn wake_served(dev: &SpotifyDevice, wait: Duration) -> (WakeError, Vec<Progress>) {
        let mut reported = Vec::new();
        let result = wake_device(dev, &console(), wait, |progress| reported.push(progress));
        (result.unwrap_err(), reported)
    }

    const SLEEP: Option<&str> = Some(r#"{"availability":"SLEEP"}"#);

    #[test]
    fn sleeping_console_is_asked_again() {
        let (dev, _) = serve(SLEEP, 1);
        let (_, reported) = wake_served(&dev, Duration::from_secs(5));
        assert!(
            matches!(
                &reported[..],
                [Progress::Sending, Progress::Retrying(_), Progress::Answer(body), Progress::Waiting]
                    if body == "ok"
            ),
            "{reported:?}"
        );
    }

    #[test]
    fn other_console_is_asked_once() {
        let (dev, connections) = serve(Some(r#"{"availability":""}"#), usize::MAX);
        let (_, reported) = wake_served(&dev, Duration::from_secs(4));
        assert!(
            matches!(
                &reported[..],
                [Progress::Sending, Progress::Warning(_), Progress::Waiting]
            ),
            "{reported:?}"
        );
        // getInfo, then a single addUser.
        assert_eq!(connections.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn unreachable_console_is_not_asked_again() {
        let (dev, connections) = serve(None, 0);
        let (error, reported) = wake_served(&dev, Duration::from_secs(60));
        assert!(matches!(error, WakeError::Failed(_)));
        assert!(reported.is_empty(), "{reported:?}");
        assert_eq!(connections.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn forbidden_console_is_not_woken_up() {
        let (dev, connections) = serve(Some(r#"{"availability":"NOT-AUTHORIZED"}"#), 0);
        let (error, _) = wake_served(&dev, Duration::from_secs(60));
        assert_eq!(error, WakeError::Forbidden);
        assert_eq!(connections.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn wait_limits_retries() {
        let (dev, _) = serve(SLEEP, usize::MAX);
        let start = Instant::now();
        let (error, reported) = wake_served(&dev, Duration::from_secs(3));
        assert!(start.elapsed() < Duration::from_secs(10));
        assert!(matches!(error, WakeError::Failed(_)));
        assert!(
            matches!(
                &reported[..],
                [
                    Progress::Sending,
                    ..,
                    Progress::Warning(_),
                    Progress::Waiting
                ]
            ),
            "{reported:?}"
        );
    }
}
