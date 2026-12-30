//! What the graphical applications do, without showing it: look for consoles
//! all the time, wake them up, and keep the addresses added by the user.
//! Shared by `ps5-wakeup-gui` and the Android application.
//!
//! The network is only used from background threads, which send an [`Event`]
//! to the [`Session`]: one looks for consoles every [`REFRESH_INTERVAL`], and
//! one is started for each wake-up.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use crate::config;
use crate::ddp::{self, Console};
use crate::wake::{DEFAULT_WAKE_WAIT, Progress, WakeError, wake};

/// Delay between the start of two searches.
const REFRESH_INTERVAL: Duration = Duration::from_secs(5);
/// How long consoles have to answer a search.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(2);

/// Number of messages kept.
const MAX_MESSAGES: usize = 500;
/// Longest message kept, in characters: consoles may answer anything.
const MAX_MESSAGE_LEN: usize = 2000;

/// What background threads tell the session. Consoles are designated by
/// their [`key`].
enum Event {
    /// A search, started at this time, ended.
    Found(Instant, SearchResult),
    /// A wake-up goes on.
    Waking(String, &'static str),
    /// A wake-up ended, at this time.
    WakeEnded(String, Instant, Result<Console, WakeError>),
    /// A message to show in the log.
    Log(String),
}

/// Result of a search.
#[derive(Default)]
struct SearchResult {
    /// Consoles found on the network.
    consoles: Vec<Console>,
    /// Why the network could not be searched.
    error: Option<String>,
    /// Network interfaces which could not be searched, and why.
    interface_errors: Vec<String>,
    /// Addresses added by the user, with the console found there.
    manual: Vec<(Ipv4Addr, Option<Console>)>,
}

/// Search the network, and ask the console at each address of `manual`, all
/// at the same time.
fn search(manual: &[Ipv4Addr]) -> SearchResult {
    std::thread::scope(|scope| {
        let queries: Vec<_> = manual
            .iter()
            .map(|&ip| (ip, scope.spawn(move || ddp::query(ip, SEARCH_TIMEOUT))))
            .collect();
        let (found, error) = match ddp::search_all(SEARCH_TIMEOUT) {
            Ok(found) => (found, None),
            Err(e) => (ddp::Found::default(), Some(e.to_string())),
        };
        let interface_errors = found
            .errors
            .iter()
            .map(|(ip, e)| format!("Cannot search from {ip}: {e}"))
            .collect();
        // An address which cannot be asked is shown as not answering.
        let manual = queries
            .into_iter()
            .map(|(ip, query)| (ip, query.join().ok().and_then(Result::ok).flatten()))
            .collect();
        SearchResult {
            consoles: found.consoles,
            error,
            interface_errors,
            manual,
        }
    })
}

/// State of a console, to show to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status<'a> {
    On,
    RestMode,
    /// It did not answer the last search.
    NoAnswer,
    /// Another state, with the name given by the console.
    Other(&'a str),
}

impl<'a> Status<'a> {
    pub fn text(self) -> &'a str {
        match self {
            Self::On => "On",
            Self::RestMode => "Rest mode",
            Self::NoAnswer => "No answer",
            Self::Other(text) => text,
        }
    }
}

/// Wake-up of a console.
#[derive(Debug, PartialEq, Eq)]
pub enum WakeState {
    /// Never asked, or it worked.
    Idle,
    /// In progress, with the current step.
    Running(&'static str),
    Failed(WakeError),
}

/// A console of the list.
pub struct Row {
    /// Last known state.
    pub console: Console,
    /// Whether it answered the last search.
    pub answering: bool,
    pub wake: WakeState,
    /// When the last successful wake-up ended.
    woken: Option<Instant>,
}

impl Row {
    pub fn status(&self) -> Status<'_> {
        if !self.answering {
            Status::NoAnswer
        } else if self.console.is_on() {
            Status::On
        } else if self.console.in_standby() {
            Status::RestMode
        } else {
            Status::Other(&self.console.status_text)
        }
    }

    /// Whether a wake-up can be asked. Also without an answer to the last
    /// search: it may only be missing for a moment.
    pub fn can_wake(&self) -> bool {
        matches!(self.status(), Status::RestMode | Status::NoAnswer)
            && !matches!(self.wake, WakeState::Running(_))
    }

    /// Whether the address can be removed: not during a wake-up, whose result
    /// would be lost.
    pub fn can_remove(&self) -> bool {
        !matches!(self.wake, WakeState::Running(_))
    }
}

/// Identify a console: its host id, as its address may change.
fn key(console: &Console) -> String {
    console
        .host_id()
        .map_or_else(|| console.ip.to_string(), str::to_string)
}

/// Every console found since the start. Those which stop answering are kept:
/// this happens for a moment when a console wakes up.
#[derive(Default)]
pub struct Consoles {
    pub rows: BTreeMap<String, Row>,
    /// Addresses added by the user, and whether they were already asked.
    pub manual: BTreeMap<Ipv4Addr, bool>,
    /// Whether a first search ended.
    pub searched: bool,
    /// Why the last search failed.
    pub error: Option<String>,
}

impl Consoles {
    fn handle(&mut self, event: Event) {
        match event {
            Event::Found(start, result) => {
                self.searched = true;
                self.error = result.error;
                // A search going on when a console woke up may have found it
                // still in rest mode: keep the state known since.
                let outdated = |row: &Row| row.woken.is_some_and(|woken| start < woken);
                for row in self.rows.values_mut().filter(|row| !outdated(row)) {
                    row.answering = false;
                }
                let mut consoles = result.consoles;
                for (ip, console) in result.manual {
                    // Ignore an address removed during the search.
                    if let Some(asked) = self.manual.get_mut(&ip) {
                        *asked = true;
                        consoles.extend(console);
                    }
                }
                for console in consoles.into_iter().filter(Console::is_ps5) {
                    let key = key(&console);
                    if !self.rows.get(&key).is_some_and(outdated) {
                        self.update(key, console);
                    }
                }
            }
            Event::Waking(key, step) => self.set_wake(&key, WakeState::Running(step)),
            Event::WakeEnded(key, time, Ok(console)) => {
                if let Some(row) = self.rows.get_mut(&key) {
                    row.wake = WakeState::Idle;
                    row.woken = Some(time);
                }
                self.update(key, console);
            }
            Event::WakeEnded(key, _, Err(e)) => self.set_wake(&key, WakeState::Failed(e)),
            Event::Log(_) => {}
        }
    }

    /// Record the state of a console which just answered. Forget the other
    /// ones which had its address: waking them up would wake this one.
    fn update(&mut self, key: String, console: Console) {
        self.rows.retain(|other, row| {
            *other == key
                || row.console.ip != console.ip
                // Its result would be lost. Forgotten after the next search.
                || matches!(row.wake, WakeState::Running(_))
        });
        let row = self.rows.entry(key).or_insert_with(|| Row {
            console: console.clone(),
            answering: true,
            wake: WakeState::Idle,
            woken: None,
        });
        // A past failure does not matter anymore once the console is on.
        if console.is_on() && matches!(row.wake, WakeState::Failed(_)) {
            row.wake = WakeState::Idle;
        }
        row.console = console;
        row.answering = true;
    }

    fn set_wake(&mut self, key: &str, wake: WakeState) {
        if let Some(row) = self.rows.get_mut(key) {
            row.wake = wake;
        }
    }

    /// Add an address typed by the user.
    fn add_manual(&mut self, text: &str) -> Result<(), String> {
        let text = text.trim();
        let ip: Ipv4Addr = text.parse().map_err(|_| {
            format!("\"{text}\" is not a valid IPv4 address (example: 192.168.1.10)")
        })?;
        if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() {
            return Err(format!("{ip} cannot be the address of a console"));
        }
        self.manual.entry(ip).or_insert(false);
        Ok(())
    }

    /// Forget an address added by the user, and the console found there. It
    /// comes back if the next search finds it on the network.
    fn remove_manual(&mut self, ip: Ipv4Addr) {
        self.manual.remove(&ip);
        self.rows.retain(|_, row| row.console.ip != ip);
    }

    /// Consoles in the order to show them, with their key.
    pub fn sorted(&self) -> Vec<(&String, &Row)> {
        let mut rows: Vec<_> = self.rows.iter().collect();
        rows.sort_by_key(|(_, row)| (row.console.name(), row.console.ip));
        rows
    }

    /// Whether the address of `row` was added by the user.
    pub fn is_manual(&self, row: &Row) -> bool {
        self.manual.contains_key(&row.console.ip)
    }

    /// Addresses added by the user where no console was found yet, and
    /// whether they were already asked.
    pub fn without_console(&self) -> impl Iterator<Item = (Ipv4Addr, bool)> {
        self.manual
            .iter()
            .map(|(&ip, &asked)| (ip, asked))
            .filter(|(ip, _)| !self.rows.values().any(|row| row.console.ip == *ip))
    }
}

/// Last messages logged, one per line.
#[derive(Default)]
struct Messages {
    /// One message per line.
    text: String,
    count: usize,
}

impl Messages {
    /// Add a message, and forget the oldest one if there are too many.
    fn add(&mut self, message: &str) {
        // Keep each message on a single line.
        let message = message.split_whitespace().collect::<Vec<_>>().join(" ");
        self.text.extend(message.chars().take(MAX_MESSAGE_LEN));
        self.text.push('\n');
        self.count += 1;
        if self.count > MAX_MESSAGES {
            let end = self.text.find('\n').map_or(0, |end| end + 1);
            self.text.drain(..end);
            self.count -= 1;
        }
    }
}

/// Send the messages logged by this application to the session.
struct Logger {
    start: Instant,
    notifier: Notifier,
}

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        // Not those of the crates it uses.
        metadata.target().starts_with("ps5_wakeup")
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let time = self.start.elapsed().as_secs_f64();
            let message = format!("{time:.1}s {}", record.args());
            self.notifier.send(Event::Log(message));
        }
    }

    fn flush(&self) {}
}

/// Called from any thread when there is something new, see
/// [`Session::update`].
type Notify = Arc<dyn Fn() + Send + Sync>;

/// Send events to the session from another thread.
struct Notifier {
    notify: Notify,
    sender: Sender<Event>,
}

impl Notifier {
    fn send(&self, event: Event) {
        // This only fails once the session is over.
        let _ = self.sender.send(event);
        (self.notify)();
    }
}

/// What the session asks the search thread.
enum Command {
    /// Also ask these addresses, added by the user.
    Addresses(Vec<Ipv4Addr>),
    /// Stop searching, or start again.
    Pause(bool),
}

/// Look for consoles with `search`, every `interval`, until the session is
/// over.
fn search_all_the_time(
    search: impl Fn(&[Ipv4Addr]) -> SearchResult,
    interval: Duration,
    mut addresses: Vec<Ipv4Addr>,
    commands: &Receiver<Command>,
    notifier: &Notifier,
) {
    let mut paused = false;
    let mut interface_errors = Vec::new();
    loop {
        let command = if paused {
            commands.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            let start = Instant::now();
            let result = search(&addresses);
            // Only when they change: searches are repeated all the time.
            if result.interface_errors != interface_errors {
                interface_errors.clone_from(&result.interface_errors);
                for error in &interface_errors {
                    log::debug!("{error}");
                }
            }
            notifier.send(Event::Found(start, result));
            commands.recv_timeout(interval.saturating_sub(start.elapsed()))
        };
        // Search again at once after a command.
        match command {
            Ok(Command::Addresses(new)) => addresses = new,
            Ok(Command::Pause(new)) => paused = new,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// State of a graphical application.
pub struct Session {
    consoles: Consoles,
    events: Receiver<Event>,
    /// Given to the background threads.
    sender: Sender<Event>,
    notify: Notify,
    commands: Sender<Command>,
    /// Where to save the addresses added by the user, if possible.
    config: Option<PathBuf>,
    /// Why they could not be loaded or saved.
    config_error: Option<String>,
    messages: Messages,
}

impl Session {
    /// Start looking for consoles. The addresses added by the user are saved
    /// in the file `config`, if any. `notify` is called from any thread when
    /// there is something new: then call [`Session::update`], from another
    /// function.
    pub fn new(mut config: Option<PathBuf>, notify: impl Fn() + Send + Sync + 'static) -> Self {
        let notify: Notify = Arc::new(notify);
        let (sender, events) = channel();
        let notifier = || Notifier {
            notify: notify.clone(),
            sender: sender.clone(),
        };
        let logger = Logger {
            start: Instant::now(),
            notifier: notifier(),
        };
        // This only fails if there is already a logger.
        if log::set_boxed_logger(Box::new(logger)).is_ok() {
            log::set_max_level(log::LevelFilter::Debug);
        }

        let mut config_error = None;
        let mut addresses = Vec::new();
        if let Some(path) = &config {
            match config::load_addresses(path) {
                Ok(saved) => addresses = saved,
                Err(e) => {
                    config_error = Some(format!("Cannot read {}: {e}", path.display()));
                    // Don't overwrite a file which may be repaired.
                    config = None;
                }
            }
        }
        let consoles = Consoles {
            manual: addresses.iter().map(|&ip| (ip, false)).collect(),
            ..Default::default()
        };

        let (commands, received) = channel();
        let search_notifier = notifier();
        std::thread::spawn(move || {
            search_all_the_time(
                search,
                REFRESH_INTERVAL,
                addresses,
                &received,
                &search_notifier,
            )
        });
        Self {
            consoles,
            events,
            sender,
            notify,
            commands,
            config,
            config_error,
            messages: Messages::default(),
        }
    }

    /// Take into account what happened in the background.
    pub fn update(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Log(message) => self.messages.add(&message),
                event => self.consoles.handle(event),
            }
        }
    }

    pub fn consoles(&self) -> &Consoles {
        &self.consoles
    }

    /// Why the addresses added by the user could not be loaded or saved.
    pub fn config_error(&self) -> Option<&str> {
        self.config_error.as_deref()
    }

    /// Details of what is going on, one message per line.
    pub fn messages(&self) -> &str {
        self.messages.text.trim_end()
    }

    /// Add an address typed by the user.
    pub fn add(&mut self, address: &str) -> Result<(), String> {
        self.consoles.add_manual(address)?;
        self.manual_changed();
        Ok(())
    }

    /// Forget an address added by the user.
    pub fn remove(&mut self, ip: Ipv4Addr) {
        self.consoles.remove_manual(ip);
        self.manual_changed();
    }

    /// Stop looking for consoles while nobody looks at the application, or
    /// start again. Wake-ups go on.
    pub fn pause(&self, paused: bool) {
        // The search thread only ends with the session.
        let _ = self.commands.send(Command::Pause(paused));
    }

    /// Save the addresses added by the user, and give them to the search
    /// thread. To call when they change.
    fn manual_changed(&mut self) {
        let addresses: Vec<_> = self.consoles.manual.keys().copied().collect();
        if let Some(path) = &self.config {
            self.config_error = config::save_addresses(path, &addresses)
                .err()
                .map(|e| format!("Cannot save {}: {e}", path.display()));
        } else if self.config_error.is_none() {
            self.config_error =
                Some("Addresses are not saved: no configuration folder found".to_string());
        }
        // The search thread only ends with the session.
        let _ = self.commands.send(Command::Addresses(addresses));
    }

    /// Wake up the console `key` in the background, if it can be.
    pub fn wake(&mut self, key: &str) {
        let Some(row) = self.consoles.rows.get_mut(key).filter(|row| row.can_wake()) else {
            return;
        };
        // Set now, so that it cannot be asked twice.
        row.wake = WakeState::Running("Contacting the console...");
        let console = row.console.clone();
        let key = key.to_string();
        let notifier = Notifier {
            notify: self.notify.clone(),
            sender: self.sender.clone(),
        };
        std::thread::spawn(move || {
            let result = wake(&console, DEFAULT_WAKE_WAIT, |progress| {
                let step = match progress {
                    Progress::Sending => "Sending the wake-up request...",
                    Progress::Retrying(_) => "No answer, retrying...",
                    Progress::Waiting => "Waiting for the console to turn on...",
                    // Details: only the final result matters here.
                    Progress::Warning(_) | Progress::Answer(_) => return,
                };
                notifier.send(Event::Waking(key.clone(), step));
            });
            match &result {
                Ok(console) => log::debug!("{} is on", console.name()),
                Err(WakeError::Forbidden) => log::debug!("Wake-up from Spotify is not allowed"),
                Err(WakeError::Failed(e)) => log::debug!("Wake-up failed: {e}"),
            }
            notifier.send(Event::WakeEnded(key, Instant::now(), result));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn console(id: &str, ip: &str, status: &str) -> Console {
        let answer =
            format!("HTTP/1.1 {status}\nhost-id:{id}\nhost-type:PS5\nhost-name:PS5-{id}\n");
        ddp::parse_answer(ip.parse().unwrap(), answer.as_bytes()).unwrap()
    }

    fn found(consoles: Vec<Console>) -> Event {
        Event::Found(
            Instant::now(),
            SearchResult {
                consoles,
                ..Default::default()
            },
        )
    }

    const REST: &str = "620 Server Standby";
    const ON: &str = "200 Ok";

    #[test]
    fn messages_are_limited() {
        let mut messages = Messages::default();
        messages.add("a\r\n  b\n");
        assert_eq!(messages.text, "a b\n");
        messages.add(&"é".repeat(MAX_MESSAGE_LEN + 1));
        assert_eq!(messages.text.chars().count(), 4 + MAX_MESSAGE_LEN + 1);
        for i in 0..MAX_MESSAGES {
            messages.add(&i.to_string());
        }
        assert_eq!(messages.text.lines().count(), MAX_MESSAGES);
        assert!(messages.text.starts_with("0\n1\n"));
    }

    #[test]
    fn list_follows_searches() {
        let mut list = Consoles::default();
        let a = console("A", "192.168.1.10", REST);
        let b = console("B", "192.168.1.11", ON);
        list.handle(found(vec![a, b]));
        assert_eq!(list.rows["A"].status().text(), "Rest mode");
        assert!(list.rows["A"].can_wake());
        assert_eq!(list.rows["B"].status().text(), "On");
        assert!(!list.rows["B"].can_wake());

        // A changed address does not make a new console; B is gone.
        let a = console("A", "192.168.1.20", REST);
        list.handle(found(vec![a]));
        assert_eq!(list.rows.len(), 2);
        assert_eq!(list.rows["A"].console.ip.to_string(), "192.168.1.20");
        assert_eq!(list.rows["B"].status().text(), "No answer");

        list.handle(Event::Found(
            Instant::now(),
            SearchResult {
                error: Some("no network".to_string()),
                ..Default::default()
            },
        ));
        assert_eq!(list.rows["A"].status().text(), "No answer");
        assert!(list.rows["A"].can_wake());
        assert!(list.error.is_some());
        list.handle(found(vec![]));
        assert!(list.error.is_none());
    }

    #[test]
    fn address_given_to_another_console() {
        let mut list = Consoles::default();
        let a = || console("A", "192.168.1.10", REST);
        let b = || console("B", "192.168.1.10", REST);
        list.handle(found(vec![a()]));
        list.handle(found(vec![b()]));
        assert!(list.rows.keys().eq(["B"]));

        // A console being woken up is kept until the end.
        list.handle(Event::Waking("B".to_string(), "step"));
        list.handle(found(vec![a()]));
        assert!(list.rows.keys().eq(["A", "B"]));
        let failed = Err(WakeError::Failed(String::new()));
        list.handle(Event::WakeEnded("B".to_string(), Instant::now(), failed));
        list.handle(found(vec![a()]));
        assert!(list.rows.keys().eq(["A"]));
    }

    #[test]
    fn other_consoles_are_ignored() {
        let mut list = Consoles::default();
        let mut ps4 = console("A", "192.168.1.10", REST);
        ps4.fields.retain(|(k, _)| k != "host-type");
        list.handle(found(vec![ps4]));
        assert!(list.searched && list.rows.is_empty());
    }

    #[test]
    fn manual_addresses() {
        let mut list = Consoles::default();
        for text in [
            "",
            "PS5-A",
            "192.168.1",
            "192.168.1.300",
            "fe80::1",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.251",
        ] {
            assert!(list.add_manual(text).is_err(), "{text}");
        }
        assert!(list.manual.is_empty());

        // Adding an address twice does nothing.
        let ip: Ipv4Addr = "192.168.1.10".parse().unwrap();
        list.add_manual(" 192.168.1.10 ").unwrap();
        assert!(!list.manual[&ip]);
        let a = || console("A", "192.168.1.10", REST);
        let search = |consoles, answer| {
            Event::Found(
                Instant::now(),
                SearchResult {
                    consoles,
                    manual: vec![(ip, answer)],
                    ..Default::default()
                },
            )
        };
        list.handle(search(vec![], None));
        assert!(list.manual[&ip] && list.rows.is_empty());
        list.add_manual("192.168.1.10").unwrap();
        assert!(list.manual[&ip]);

        // Found both on the network and at its address: a single console.
        list.handle(search(vec![a()], Some(a())));
        assert_eq!(list.rows.len(), 1);
        assert!(list.rows["A"].can_wake());

        // Removed during a search: its answer does not add it back...
        list.remove_manual(ip);
        assert!(list.manual.is_empty() && list.rows.is_empty());
        list.handle(search(vec![], Some(a())));
        assert!(list.manual.is_empty() && list.rows.is_empty());
        // ... unless it is found on the network.
        list.handle(search(vec![a()], Some(a())));
        assert_eq!(list.rows.len(), 1);
    }

    #[test]
    fn addresses_not_saved_are_reported() {
        let (sender, events) = channel();
        let (commands, received) = channel();
        let mut session = Session {
            consoles: Consoles::default(),
            events,
            sender,
            notify: Arc::new(|| {}),
            commands,
            config: None,
            config_error: None,
            messages: Messages::default(),
        };
        assert!(session.add("PS5-A").is_err());
        assert!(session.config_error().is_none());
        session.add("192.168.1.10").unwrap();
        assert!(session.config_error().unwrap().contains("not saved"));
        // Still used until the end.
        assert!(matches!(received.try_recv(), Ok(Command::Addresses(ips)) if ips.len() == 1));

        // Why the file could not be read is more useful.
        session.config_error = Some("Cannot read".to_string());
        session.add("192.168.1.11").unwrap();
        assert_eq!(session.config_error(), Some("Cannot read"));
    }

    #[test]
    fn search_during_wake_up() {
        let mut list = Consoles::default();
        let result = |status| SearchResult {
            consoles: vec![console("A", "192.168.1.10", status)],
            ..Default::default()
        };
        let start = Instant::now();
        let woken = start + Duration::from_secs(1);
        let later = start + Duration::from_secs(2);
        list.handle(Event::Found(start, result(REST)));
        let on = console("A", "192.168.1.10", ON);
        list.handle(Event::WakeEnded("A".to_string(), woken, Ok(on)));

        // Started before the end of the wake-up: outdated.
        for outdated in [result(REST), SearchResult::default()] {
            list.handle(Event::Found(start, outdated));
            assert_eq!(list.rows["A"].status().text(), "On");
        }
        // The next ones are not.
        list.handle(Event::Found(later, result(REST)));
        assert_eq!(list.rows["A"].status().text(), "Rest mode");
        list.handle(Event::Found(later, SearchResult::default()));
        assert_eq!(list.rows["A"].status().text(), "No answer");
    }

    #[test]
    fn searches_can_be_paused() {
        let (sender, events) = channel();
        let (commands, received) = channel();
        let notifier = Notifier {
            notify: Arc::new(|| {}),
            sender,
        };
        let search = std::thread::spawn(move || {
            let search = |_: &[Ipv4Addr]| SearchResult::default();
            let interval = Duration::from_millis(1);
            search_all_the_time(search, interval, vec![], &received, &notifier)
        });
        let long = Duration::from_secs(10);
        for _ in 0..3 {
            assert!(events.recv_timeout(long).is_ok());
        }
        commands.send(Command::Pause(true)).unwrap();
        // The searches done before it was received.
        std::thread::sleep(Duration::from_millis(100));
        while events.try_recv().is_ok() {}
        assert!(events.recv_timeout(Duration::from_millis(100)).is_err());
        commands.send(Command::Pause(false)).unwrap();
        assert!(events.recv_timeout(long).is_ok());

        drop(commands);
        search.join().unwrap();
    }

    #[test]
    fn wake_up_states() {
        let mut list = Consoles::default();
        let rest = || console("A", "192.168.1.10", REST);
        let on = || console("A", "192.168.1.10", ON);
        list.handle(found(vec![rest()]));

        // Searches going on meanwhile do not interrupt a wake-up.
        list.handle(Event::Waking("A".to_string(), "step"));
        list.handle(found(vec![]));
        list.handle(found(vec![rest()]));
        assert_eq!(list.rows["A"].wake, WakeState::Running("step"));
        assert!(!list.rows["A"].can_wake());

        // Shown as on at once, without waiting for the next search.
        list.handle(Event::WakeEnded("A".to_string(), Instant::now(), Ok(on())));
        assert_eq!(list.rows["A"].status().text(), "On");
        assert_eq!(list.rows["A"].wake, WakeState::Idle);

        // A failure can be retried, and is forgotten once the console is on.
        list.handle(found(vec![rest()]));
        list.handle(Event::WakeEnded(
            "A".to_string(),
            Instant::now(),
            Err(WakeError::Forbidden),
        ));
        list.handle(found(vec![rest()]));
        assert_eq!(list.rows["A"].wake, WakeState::Failed(WakeError::Forbidden));
        assert!(list.rows["A"].can_wake());
        list.handle(found(vec![on()]));
        assert_eq!(list.rows["A"].wake, WakeState::Idle);
    }
}
