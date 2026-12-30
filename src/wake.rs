//! Wake up a console through Spotify Connect.

use std::io;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use crate::ddp::{self, Console};
use crate::spotify::{SpotifyDevice, wake_forbidden};

/// How long to wait for a console to leave rest mode after `addUser`.
pub const DEFAULT_WAKE_WAIT: Duration = Duration::from_secs(60);
/// Delay between two DDP polls while waiting for the console to wake.
const WAKE_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// How long to ask for the Spotify Connect service, then to send the wake-up
/// request, again when it fails: a console which just entered rest mode does
/// not answer yet.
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

/// Wake up `console`, waiting for it to be on for at most `wait`. Return its
/// new state.
pub fn wake(
    console: &Console,
    wait: Duration,
    mut report: impl FnMut(Progress),
) -> Result<Console, WakeError> {
    let find = || SpotifyDevice::find(console.ip);
    let dev = find_device(find, RETRY_TIME, &mut report).map_err(WakeError::Failed)?;

    // Without a valid endpoint no request can be sent: fail now rather
    // than wait for a console that has no reason to wake.
    dev.endpoint_url().map_err(WakeError::Failed)?;

    match dev.get_info() {
        Ok(body) if wake_forbidden(&body) => return Err(WakeError::Forbidden),
        Ok(_) => {}
        // Not enough to give up: addUser may still work.
        Err(e) => report(Progress::Warning(e)),
    }

    report(Progress::Sending);
    if let Some(console) = send_request(&dev, console.ip, RETRY_TIME, &mut report) {
        return Ok(console);
    }

    report(Progress::Waiting);
    wait_awake(console, wait).map_err(WakeError::Failed)
}

/// Get the Spotify Connect device with `find`, again for at most `retry`
/// while there is none.
fn find_device(
    find: impl Fn() -> io::Result<Option<SpotifyDevice>>,
    retry: Duration,
    report: &mut impl FnMut(Progress),
) -> Result<SpotifyDevice, String> {
    let deadline = Instant::now() + retry;
    loop {
        let error = match find() {
            Ok(Some(dev)) => return Ok(dev),
            Ok(None) => "no Spotify Connect service found".to_string(),
            Err(e) => format!("mDNS query failed: {e}"),
        };
        if Instant::now() + RETRY_INTERVAL >= deadline {
            return Err(error);
        }
        report(Progress::Retrying(error));
        std::thread::sleep(RETRY_INTERVAL);
    }
}

/// Send the wake-up request to the console at `ip`, again for at most `retry`
/// while it fails. Return the state of the console if it is already on.
///
/// The console may answer with an error status since we send no credentials,
/// or drop the connection while waking: only its state tells whether it
/// worked.
fn send_request(
    dev: &SpotifyDevice,
    ip: Ipv4Addr,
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
        if let Ok(Some(console)) = ddp::query(ip, WAKE_POLL_INTERVAL)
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

/// Poll the console with DDP until it is on or `wait` expires, and return
/// its last state.
/// Missing answers are tolerated: the console may not answer while it wakes.
fn wait_awake(console: &Console, wait: Duration) -> Result<Console, String> {
    let deadline = Instant::now() + wait;
    loop {
        let last = match ddp::query(console.ip, WAKE_POLL_INTERVAL) {
            Ok(Some(c)) if c.is_on() => return Ok(c),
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

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    /// Send a request to a server which drops the first `failures`
    /// connections, and return what was reported.
    fn send_to_server(failures: usize, retry: Duration) -> Vec<Progress> {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let ip = Ipv4Addr::LOCALHOST;
        let dev = SpotifyDevice {
            hostname: "PS5.local".to_string(),
            addresses: vec![ip.into()],
            port: server.local_addr().unwrap().port(),
            txt: vec![("CPath".to_string(), "/zc".to_string())],
        };
        std::thread::spawn(move || {
            for (i, stream) in server.incoming().enumerate() {
                let mut stream = stream.unwrap();
                // Read the whole request, up to the last field of its form:
                // else closing the connection could discard the answer.
                let mut request = Vec::new();
                while !request.ends_with(b"version=2.7.1") {
                    let mut buf = [0; 4096];
                    let n = stream.read(&mut buf).unwrap();
                    assert_ne!(n, 0, "incomplete request");
                    request.extend_from_slice(&buf[..n]);
                }
                if i >= failures {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                }
            }
        });
        let mut reported = Vec::new();
        let console = send_request(&dev, ip, retry, &mut |progress| reported.push(progress));
        assert!(console.is_none());
        reported
    }

    /// Look for a device missing the first `failures` times, and return the
    /// result with the number of retries reported.
    fn find_after(failures: usize, retry: Duration) -> (Result<SpotifyDevice, String>, usize) {
        let calls = std::cell::Cell::new(0);
        let find = || {
            calls.set(calls.get() + 1);
            Ok((calls.get() > failures).then(|| SpotifyDevice {
                hostname: "PS5.local".to_string(),
                addresses: vec![Ipv4Addr::LOCALHOST.into()],
                port: 1,
                txt: vec![],
            }))
        };
        let mut retries = 0;
        let result = find_device(find, retry, &mut |progress| {
            assert!(matches!(progress, Progress::Retrying(_)));
            retries += 1;
        });
        (result, retries)
    }

    #[test]
    fn missing_device_is_searched_again() {
        let (result, retries) = find_after(1, Duration::from_secs(20));
        assert!(result.is_ok());
        assert_eq!(retries, 1);

        let (result, retries) = find_after(usize::MAX, Duration::ZERO);
        assert!(result.is_err());
        assert_eq!(retries, 0);
    }

    #[test]
    fn failed_request_is_sent_again() {
        let reported = send_to_server(1, Duration::from_secs(20));
        assert!(
            matches!(&reported[..], [Progress::Retrying(_), Progress::Answer(body)] if body == "ok"),
            "{reported:?}"
        );
    }

    #[test]
    fn retries_are_limited() {
        let reported = send_to_server(usize::MAX, Duration::ZERO);
        assert!(
            matches!(&reported[..], [Progress::Warning(_)]),
            "{reported:?}"
        );
    }
}
