//! ps5-wakeup-gui: show the PS5 consoles of the local network with their
//! status, and wake them up through Spotify Connect.
//!
//! The network is only used from background threads, which send an [`Event`]
//! to the window: one looks for consoles every [`REFRESH_INTERVAL`], and one
//! is started for each wake-up.

// Don't open a console next to the window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};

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

const GREEN: Color32 = Color32::from_rgb(46, 160, 67);
const ORANGE: Color32 = Color32::from_rgb(214, 126, 24);
const RED: Color32 = Color32::from_rgb(218, 72, 72);

/// What background threads tell the window. Consoles are designated by
/// their [`key`].
enum Event {
    /// Result of a search.
    Found(Result<Vec<Console>, String>),
    /// A wake-up goes on.
    Waking(String, &'static str),
    /// A wake-up ended.
    WakeEnded(String, Result<Console, WakeError>),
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
    /// Whether a first search ended.
    searched: bool,
    /// Why the last search failed.
    error: Option<String>,
}

impl Consoles {
    fn handle(&mut self, event: Event) {
        match event {
            Event::Found(result) => {
                self.searched = true;
                for row in self.rows.values_mut() {
                    row.answering = false;
                }
                match result {
                    Ok(consoles) => {
                        self.error = None;
                        for console in consoles.into_iter().filter(Console::is_ps5) {
                            self.update(key(&console), console);
                        }
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            Event::Waking(key, step) => self.set_wake(&key, WakeState::Running(step)),
            Event::WakeEnded(key, Ok(console)) => {
                self.set_wake(&key, WakeState::Idle);
                self.update(key, console);
            }
            Event::WakeEnded(key, Err(e)) => self.set_wake(&key, WakeState::Failed(e)),
        }
    }

    /// Record the state of a console which just answered.
    fn update(&mut self, key: String, console: Console) {
        let row = self.rows.entry(key).or_insert_with(|| Row {
            console: console.clone(),
            answering: true,
            wake: WakeState::Idle,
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

    /// Show the list. Return the key of the console to wake up, if its
    /// button was clicked.
    fn show(&self, ui: &mut egui::Ui) -> Option<String> {
        if let Some(e) = &self.error {
            ui.colored_label(RED, format!("Search failed: {e}"));
        }
        if self.rows.is_empty() {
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
        let mut clicked = None;
        for (key, row) in rows {
            ui.group(|ui| {
                if show_row(ui, row) {
                    clicked = Some(key.clone());
                }
            });
        }
        clicked
    }
}

/// Show a console. Return whether its button was clicked.
fn show_row(ui: &mut egui::Ui, row: &Row) -> bool {
    let mut clicked = false;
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
            clicked = ui.add_enabled(row.can_wake(), button).clicked();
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
    clicked
}

struct App {
    consoles: Consoles,
    events: Receiver<Event>,
    /// Given to the background threads.
    sender: Sender<Event>,
}

impl App {
    fn new(ctx: &egui::Context) -> Self {
        let (sender, events) = channel();
        let search = Notifier::new(ctx, &sender);
        std::thread::spawn(move || {
            loop {
                let start = Instant::now();
                let result = ddp::search_all(SEARCH_TIMEOUT).map_err(|e| e.to_string());
                if !search.send(Event::Found(result)) {
                    return;
                }
                std::thread::sleep(REFRESH_INTERVAL.saturating_sub(start.elapsed()));
            }
        });
        Self {
            consoles: Consoles::default(),
            events,
            sender,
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
                    Progress::Waiting => "Waiting for the console to be on...",
                    // Details: only the final result matters here.
                    Progress::Warning(_) | Progress::Answer(_) => return,
                };
                notifier.send(Event::Waking(key.clone(), step));
            });
            notifier.send(Event::WakeEnded(key, result));
        });
    }
}

impl eframe::App for App {
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(event) = self.events.try_recv() {
            self.consoles.handle(event);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let clicked = egui::CentralPanel::default()
            .show(ui, |ui| {
                ui.vertical_centered(|ui| ui.heading(TITLE));
                ui.add_space(8.0);
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| self.consoles.show(ui))
                    .inner
            })
            .inner;
        if let Some(key) = clicked {
            self.wake(ui.ctx(), key);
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

    /// Send `event` and have the window drawn again. Return false if the
    /// window is closed.
    fn send(&self, event: Event) -> bool {
        let sent = self.sender.send(event).is_ok();
        self.ctx.request_repaint();
        sent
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

    const REST: &str = "620 Server Standby";
    const ON: &str = "200 Ok";

    #[test]
    fn icon_is_valid() {
        let icon = icon();
        assert_eq!((icon.width, icon.height), (256, 256));
    }

    #[test]
    fn list_follows_searches() {
        let mut list = Consoles::default();
        let a = console("A", "192.168.1.10", REST);
        let b = console("B", "192.168.1.11", ON);
        list.handle(Event::Found(Ok(vec![a, b])));
        assert_eq!(list.rows["A"].status().0, "Rest mode");
        assert!(list.rows["A"].can_wake());
        assert_eq!(list.rows["B"].status().0, "On");
        assert!(!list.rows["B"].can_wake());

        // A changed address does not make a new console; B is gone.
        let a = console("A", "192.168.1.20", REST);
        list.handle(Event::Found(Ok(vec![a])));
        assert_eq!(list.rows.len(), 2);
        assert_eq!(list.rows["A"].console.ip.to_string(), "192.168.1.20");
        assert_eq!(list.rows["B"].status().0, "No answer");

        list.handle(Event::Found(Err("no network".to_string())));
        assert!(!list.rows["A"].can_wake());
        assert!(list.error.is_some());
        list.handle(Event::Found(Ok(vec![])));
        assert!(list.error.is_none());
    }

    #[test]
    fn other_consoles_are_ignored() {
        let mut list = Consoles::default();
        let mut ps4 = console("A", "192.168.1.10", REST);
        ps4.fields.retain(|(k, _)| k != "host-type");
        list.handle(Event::Found(Ok(vec![ps4])));
        assert!(list.searched && list.rows.is_empty());
    }

    #[test]
    fn wake_up_states() {
        let mut list = Consoles::default();
        let rest = || console("A", "192.168.1.10", REST);
        let on = || console("A", "192.168.1.10", ON);
        list.handle(Event::Found(Ok(vec![rest()])));

        // Searches going on meanwhile do not interrupt a wake-up.
        list.handle(Event::Waking("A".to_string(), "step"));
        list.handle(Event::Found(Ok(vec![])));
        list.handle(Event::Found(Ok(vec![rest()])));
        assert_eq!(list.rows["A"].wake, WakeState::Running("step"));
        assert!(!list.rows["A"].can_wake());

        // Shown as on at once, without waiting for the next search.
        list.handle(Event::WakeEnded("A".to_string(), Ok(on())));
        assert_eq!(list.rows["A"].status().0, "On");
        assert_eq!(list.rows["A"].wake, WakeState::Idle);

        // A failure can be retried, and is forgotten once the console is on.
        list.handle(Event::Found(Ok(vec![rest()])));
        list.handle(Event::WakeEnded("A".to_string(), Err(WakeError::Forbidden)));
        list.handle(Event::Found(Ok(vec![rest()])));
        assert_eq!(list.rows["A"].wake, WakeState::Failed(WakeError::Forbidden));
        assert!(list.rows["A"].can_wake());
        list.handle(Event::Found(Ok(vec![on()])));
        assert_eq!(list.rows["A"].wake, WakeState::Idle);
    }
}
