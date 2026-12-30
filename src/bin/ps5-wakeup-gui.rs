//! ps5-wakeup-gui: show the PS5 consoles of the local network with their
//! status, and wake them up through Spotify Connect.
//!
//! The network is only used from background threads, which send an [`Event`]
//! to the window: one looks for consoles every [`REFRESH_INTERVAL`], and one
//! is started for each wake-up.

// Don't open a console next to the window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};

use ps5_wakeup::config;
use ps5_wakeup::ddp::{self, Console};
use ps5_wakeup::spotify::ENABLE_WAKE_HELP;
use ps5_wakeup::wake::{DEFAULT_WAKE_WAIT, Progress, WakeError, wake};

/// Title of the window, also shown at its top.
const TITLE: &str = "PS5 Wake Up";
/// Icon of the window, rendered from `icon.svg`.
const ICON: &[u8] = include_bytes!("../../assets/icon.png");
/// Delay between the start of two searches.
const REFRESH_INTERVAL: Duration = Duration::from_secs(5);
/// How long consoles have to answer a search.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(2);

/// Number of messages kept.
const MAX_MESSAGES: usize = 500;
/// Longest message kept, in characters: consoles may answer anything.
const MAX_MESSAGE_LEN: usize = 2000;
/// Height left for the messages when shown, however long the list of consoles is.
const MIN_MESSAGES_HEIGHT: f32 = 100.0;

const GREEN: Color32 = Color32::from_rgb(46, 160, 67);
const ORANGE: Color32 = Color32::from_rgb(214, 126, 24);
const RED: Color32 = Color32::from_rgb(218, 72, 72);

/// What background threads tell the window. Consoles are designated by
/// their [`key`].
enum Event {
    /// A search, started at this time, ended.
    Found(Instant, SearchResult),
    /// A wake-up goes on.
    Waking(String, &'static str),
    /// A wake-up ended, at this time.
    WakeEnded(String, Instant, Result<Console, WakeError>),
    /// A message to show in verbose mode.
    Log(String),
}

/// Result of a search.
#[derive(Default)]
struct SearchResult {
    /// Consoles found on the network.
    consoles: Vec<Console>,
    /// Why the network could not be searched.
    error: Option<String>,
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
        let (consoles, error) = match ddp::search_all(SEARCH_TIMEOUT) {
            Ok(consoles) => (consoles, None),
            Err(e) => (Vec::new(), Some(e.to_string())),
        };
        // An address which cannot be asked is shown as not answering.
        let manual = queries
            .into_iter()
            .map(|(ip, query)| (ip, query.join().ok().and_then(Result::ok).flatten()))
            .collect();
        SearchResult {
            consoles,
            error,
            manual,
        }
    })
}

/// What the user asked for in the list.
enum Action {
    /// Wake up the console with this key.
    Wake(String),
    /// Forget an address added by the user.
    Remove(Ipv4Addr),
}

/// Wake-up of a console.
#[derive(Debug, PartialEq, Eq)]
enum WakeState {
    /// Never asked, or it worked.
    Idle,
    /// In progress, with the current step.
    Running(&'static str),
    Failed(WakeError),
}

/// A console of the list.
struct Row {
    /// Last known state.
    console: Console,
    /// Whether it answered the last search.
    answering: bool,
    wake: WakeState,
    /// When the last successful wake-up ended.
    woken: Option<Instant>,
}

impl Row {
    fn status(&self) -> (&str, Color32) {
        if !self.answering {
            ("No answer", Color32::GRAY)
        } else if self.console.is_on() {
            ("On", GREEN)
        } else if self.console.in_standby() {
            ("Rest mode", ORANGE)
        } else {
            (&self.console.status_text, Color32::GRAY)
        }
    }

    fn can_wake(&self) -> bool {
        self.answering && self.console.in_standby() && !matches!(self.wake, WakeState::Running(_))
    }
}

/// Identify a console: its host id, as its address may change.
fn key(console: &Console) -> String {
    console
        .field("host-id")
        .map_or_else(|| console.ip.to_string(), str::to_string)
}

/// Every console found since the start. Those which stop answering are kept:
/// this happens for a moment when a console wakes up.
#[derive(Default)]
struct Consoles {
    rows: BTreeMap<String, Row>,
    /// Addresses added by the user, and whether they were already asked.
    manual: BTreeMap<Ipv4Addr, bool>,
    /// Whether a first search ended.
    searched: bool,
    /// Why the last search failed.
    error: Option<String>,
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

    /// Record the state of a console which just answered.
    fn update(&mut self, key: String, console: Console) {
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
        let ip = text
            .parse()
            .map_err(|_| format!("\"{text}\" is not an IP address, like 192.168.1.10"))?;
        self.manual.entry(ip).or_insert(false);
        Ok(())
    }

    /// Forget an address added by the user, and the console found there. It
    /// comes back if the next search finds it on the network.
    fn remove_manual(&mut self, ip: Ipv4Addr) {
        self.manual.remove(&ip);
        self.rows.retain(|_, row| row.console.ip != ip);
    }

    /// Show the list. Return what the user clicked on, if anything.
    fn show(&self, ui: &mut egui::Ui) -> Option<Action> {
        if let Some(e) = &self.error {
            ui.colored_label(RED, format!("Search failed: {e}"));
        }
        if self.rows.is_empty() && self.manual.is_empty() {
            if !self.searched {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Looking for PS5 consoles...");
                });
            } else if self.error.is_none() {
                ui.label("No PS5 console found on the network.");
            }
        }

        let mut rows: Vec<_> = self.rows.iter().collect();
        rows.sort_by_key(|(_, row)| (row.console.name(), row.console.ip));
        let mut action = None;
        for (key, row) in &rows {
            let manual = self.manual.contains_key(&row.console.ip);
            ui.group(|ui| action = show_row(ui, key, row, manual).or(action.take()));
        }
        // Addresses where no console was found yet.
        for (&ip, &asked) in &self.manual {
            if !rows.iter().any(|(_, row)| row.console.ip == ip) {
                ui.group(|ui| action = show_address(ui, ip, asked).or(action.take()));
            }
        }
        action
    }
}

/// Show an address added by the user, where no console was found yet.
fn show_address(ui: &mut egui::Ui, ip: Ipv4Addr, asked: bool) -> Option<Action> {
    let mut action = None;
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(RichText::new(ip.to_string()).strong().size(16.0));
            ui.weak(if asked { "No answer" } else { "Contacting..." });
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Remove").clicked() {
                action = Some(Action::Remove(ip));
            }
        });
    });
    action
}

/// Show a console, whose address was added by the user if `manual`. Return
/// what was clicked on, if anything.
fn show_row(ui: &mut egui::Ui, key: &str, row: &Row, manual: bool) -> Option<Action> {
    let mut action = None;
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(RichText::new(row.console.name()).strong().size(16.0));
            ui.horizontal(|ui| {
                let (status, color) = row.status();
                ui.colored_label(color, status);
                ui.weak(row.console.ip.to_string());
            });
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let button = egui::Button::new("Wake up");
            if ui.add_enabled(row.can_wake(), button).clicked() {
                action = Some(Action::Wake(key.to_string()));
            }
            // Not during a wake-up, whose result would be lost.
            let removable = !matches!(row.wake, WakeState::Running(_));
            let remove = egui::Button::new("Remove");
            if manual && ui.add_enabled(removable, remove).clicked() {
                action = Some(Action::Remove(row.console.ip));
            }
        });
    });
    match &row.wake {
        WakeState::Idle => {}
        WakeState::Running(step) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(*step);
            });
        }
        WakeState::Failed(WakeError::Forbidden) => {
            ui.colored_label(RED, "This console does not allow wake up from Spotify.");
            ui.label(ENABLE_WAKE_HELP);
        }
        WakeState::Failed(WakeError::Failed(e)) => {
            ui.colored_label(RED, format!("Wake up failed: {e}"));
        }
    }
    action
}

/// Last messages logged, shown under the list of consoles in verbose mode.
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

    /// Show them in a text box, which follows the last one and fills the rest
    /// of the window.
    fn show(&self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("messages")
            .auto_shrink(false)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                // Read-only, but the text can be selected and copied.
                let mut text = self.text.trim_end();
                let text = egui::TextEdit::multiline(&mut text)
                    .font(egui::TextStyle::Small)
                    .desired_width(f32::INFINITY);
                ui.add_sized(ui.available_size(), text);
            });
    }
}

/// Send the messages logged by this application to the window.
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

struct App {
    consoles: Consoles,
    events: Receiver<Event>,
    /// Given to the background threads.
    sender: Sender<Event>,
    /// Give the addresses added by the user to the search thread, which then
    /// searches again at once.
    manual: Sender<Vec<Ipv4Addr>>,
    /// Address being typed.
    address: String,
    /// Why the address typed could not be added.
    address_error: Option<String>,
    /// Where to save the addresses added by the user, if possible.
    config: Option<PathBuf>,
    /// Why they could not be loaded or saved.
    config_error: Option<String>,
    messages: Messages,
    /// Whether to show the messages.
    verbose: bool,
}

impl App {
    fn new(ctx: &egui::Context) -> Self {
        let (sender, events) = channel();
        let logger = Logger {
            start: Instant::now(),
            notifier: Notifier::new(ctx, &sender),
        };
        // This only fails if there is already a logger.
        if log::set_boxed_logger(Box::new(logger)).is_ok() {
            log::set_max_level(log::LevelFilter::Debug);
        }

        let mut consoles = Consoles::default();
        let mut config = config::path();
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
        consoles.manual = addresses.iter().map(|&ip| (ip, false)).collect();

        let (manual, new_addresses) = channel();
        let notifier = Notifier::new(ctx, &sender);
        std::thread::spawn(move || {
            loop {
                let start = Instant::now();
                notifier.send(Event::Found(start, search(&addresses)));
                let pause = REFRESH_INTERVAL.saturating_sub(start.elapsed());
                match new_addresses.recv_timeout(pause) {
                    Ok(new) => addresses = new,
                    Err(RecvTimeoutError::Timeout) => {}
                    // The window is closed.
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        Self {
            consoles,
            events,
            sender,
            manual,
            address: String::new(),
            address_error: None,
            config,
            config_error,
            messages: Messages::default(),
            verbose: false,
        }
    }

    /// Save the addresses added by the user, and give them to the search
    /// thread. To call when they change.
    fn manual_changed(&mut self) {
        let addresses: Vec<_> = self.consoles.manual.keys().copied().collect();
        if let Some(path) = &self.config {
            self.config_error = config::save_addresses(path, &addresses)
                .err()
                .map(|e| format!("Cannot save {}: {e}", path.display()));
        }
        // The search thread only ends with the application.
        let _ = self.manual.send(addresses);
    }

    /// Show the field to add an address, and the verbose mode next to it.
    fn show_add_address(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let field = egui::TextEdit::singleline(&mut self.address)
                .hint_text("IP address of a console")
                .desired_width(180.0);
            let field = ui.add(field);
            let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("Add").clicked() || entered {
                // To fix a mistake or type another address.
                field.request_focus();
                match self.consoles.add_manual(&self.address) {
                    Ok(()) => {
                        self.address.clear();
                        self.address_error = None;
                        self.manual_changed();
                    }
                    Err(e) => self.address_error = Some(e),
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.checkbox(&mut self.verbose, "Verbose");
            });
        });
        for e in [&self.address_error, &self.config_error]
            .into_iter()
            .flatten()
        {
            ui.colored_label(RED, e);
        }
    }

    /// Wake up the console `key` in the background.
    fn wake(&mut self, ctx: &egui::Context, key: String) {
        let Some(row) = self.consoles.rows.get_mut(&key) else {
            return;
        };
        // Set now, so that the button cannot be clicked twice.
        row.wake = WakeState::Running("Contacting the console...");
        let console = row.console.clone();
        let notifier = Notifier::new(ctx, &self.sender);
        std::thread::spawn(move || {
            let result = wake(&console, DEFAULT_WAKE_WAIT, |progress| {
                let step = match progress {
                    Progress::Sending => "Sending the wake up request...",
                    Progress::Retrying(_) => "No answer to the request, retrying...",
                    Progress::Waiting => "Waiting for the console to be on...",
                    // Details: only the final result matters here.
                    Progress::Warning(_) | Progress::Answer(_) => return,
                };
                notifier.send(Event::Waking(key.clone(), step));
            });
            match &result {
                Ok(console) => log::debug!("{} is on", console.name()),
                Err(WakeError::Forbidden) => log::debug!("Wake up from Spotify is not allowed"),
                Err(WakeError::Failed(e)) => log::debug!("Wake up failed: {e}"),
            }
            notifier.send(Event::WakeEnded(key, Instant::now(), result));
        });
    }
}

impl eframe::App for App {
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Log(message) => self.messages.add(&message),
                event => self.consoles.handle(event),
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let action = egui::CentralPanel::default()
            .show(ui, |ui| {
                ui.vertical_centered(|ui| ui.heading(TITLE));
                ui.add_space(8.0);
                self.show_add_address(ui);
                ui.add_space(4.0);
                let messages_height = if self.verbose {
                    MIN_MESSAGES_HEIGHT
                } else {
                    0.0
                };
                let action = egui::ScrollArea::vertical()
                    .id_salt("consoles")
                    // As high as the list, so that the messages follow it.
                    .auto_shrink([false, true])
                    .max_height(ui.available_height() - messages_height)
                    .show(ui, |ui| self.consoles.show(ui))
                    .inner;
                if self.verbose {
                    ui.add_space(4.0);
                    self.messages.show(ui);
                }
                action
            })
            .inner;
        match action {
            Some(Action::Wake(key)) => self.wake(ui.ctx(), key),
            Some(Action::Remove(ip)) => {
                self.consoles.remove_manual(ip);
                self.manual_changed();
            }
            None => {}
        }
    }
}

/// Send events to the window from another thread.
struct Notifier {
    ctx: egui::Context,
    sender: Sender<Event>,
}

impl Notifier {
    fn new(ctx: &egui::Context, sender: &Sender<Event>) -> Self {
        Self {
            ctx: ctx.clone(),
            sender: sender.clone(),
        }
    }

    /// Send `event` and have the window drawn again.
    fn send(&self, event: Event) {
        // This only fails once the window is closed.
        let _ = self.sender.send(event);
        self.ctx.request_repaint();
    }
}

fn icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(ICON).expect("the icon is a valid PNG file")
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("ps5-wakeup-gui")
            .with_icon(icon())
            .with_inner_size([420.0, 320.0]),
        ..Default::default()
    };
    eframe::run_native(
        TITLE,
        options,
        Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx)))),
    )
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
    fn icon_is_valid() {
        let icon = icon();
        assert_eq!((icon.width, icon.height), (256, 256));
    }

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
        assert_eq!(list.rows["A"].status().0, "Rest mode");
        assert!(list.rows["A"].can_wake());
        assert_eq!(list.rows["B"].status().0, "On");
        assert!(!list.rows["B"].can_wake());

        // A changed address does not make a new console; B is gone.
        let a = console("A", "192.168.1.20", REST);
        list.handle(found(vec![a]));
        assert_eq!(list.rows.len(), 2);
        assert_eq!(list.rows["A"].console.ip.to_string(), "192.168.1.20");
        assert_eq!(list.rows["B"].status().0, "No answer");

        list.handle(Event::Found(
            Instant::now(),
            SearchResult {
                error: Some("no network".to_string()),
                ..Default::default()
            },
        ));
        assert!(!list.rows["A"].can_wake());
        assert!(list.error.is_some());
        list.handle(found(vec![]));
        assert!(list.error.is_none());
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
        for text in ["", "PS5-A", "192.168.1", "192.168.1.300", "fe80::1"] {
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
                    error: None,
                    manual: vec![(ip, answer)],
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
            assert_eq!(list.rows["A"].status().0, "On");
        }
        // The next ones are not.
        list.handle(Event::Found(later, result(REST)));
        assert_eq!(list.rows["A"].status().0, "Rest mode");
        list.handle(Event::Found(later, SearchResult::default()));
        assert_eq!(list.rows["A"].status().0, "No answer");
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
        assert_eq!(list.rows["A"].status().0, "On");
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
