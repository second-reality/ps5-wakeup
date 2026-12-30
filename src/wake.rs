//! Wake up a console through Spotify Connect.

use std::time::{Duration, Instant};

use crate::ddp::{self, Console};
use crate::spotify::{SpotifyDevice, wake_forbidden};

/// How long to wait for a console to leave rest mode after `addUser`.
pub const DEFAULT_WAKE_WAIT: Duration = Duration::from_secs(60);
/// Delay between two DDP polls while waiting for the console to wake.
const WAKE_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Step of a wake-up, reported while it goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// Something failed, but the console may still wake up.
    Warning(String),
    /// The wake-up request is about to be sent.
    Sending,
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
    let dev = SpotifyDevice::find(console.ip)
        .map_err(|e| WakeError::Failed(format!("mDNS query failed: {e}")))?
        .ok_or_else(|| WakeError::Failed("no Spotify Connect service found".to_string()))?;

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
    // The console may answer with an error status since we send no
    // credentials, or drop the connection while waking: only the state
    // polled afterwards tells whether it worked.
    match dev.add_user() {
        Ok(Some(body)) => report(Progress::Answer(body)),
        Ok(None) => {} // HTTP 500, expected
        Err(e) => report(Progress::Warning(e)),
    }

    report(Progress::Waiting);
    wait_awake(console, wait).map_err(WakeError::Failed)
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
