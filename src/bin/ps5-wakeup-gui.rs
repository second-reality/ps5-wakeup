//! ps5-wakeup-gui: show the PS5 consoles of the local network with their
//! status, and wake them up through Spotify Connect.
//!
//! This is only the window, see [`ps5_wakeup::session`] for the rest.

// Don't open a console next to the window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::net::Ipv4Addr;

use eframe::egui::{self, Color32, RichText};

use ps5_wakeup::config;
use ps5_wakeup::session::{Consoles, Row, Session, Status, WakeState};
use ps5_wakeup::spotify::ENABLE_WAKE_HELP;
use ps5_wakeup::wake::WakeError;

/// Title of the window, also shown at its top.
const TITLE: &str = "PS5 Wake Up";
/// Icon of the window, rendered from `icon.svg`.
const ICON: &[u8] = include_bytes!("../../assets/icon.png");
/// Height left for the messages when shown, however long the list of consoles is.
const MIN_MESSAGES_HEIGHT: f32 = 100.0;

const GREEN: Color32 = Color32::from_rgb(46, 160, 67);
const ORANGE: Color32 = Color32::from_rgb(214, 126, 24);
const RED: Color32 = Color32::from_rgb(218, 72, 72);

/// What the user asked for in the list.
enum Action {
    /// Wake up the console with this key.
    Wake(String),
    /// Forget an address added by the user.
    Remove(Ipv4Addr),
}

/// Show the list. Return what the user clicked on, if anything.
fn show_consoles(ui: &mut egui::Ui, consoles: &Consoles) -> Option<Action> {
    if let Some(e) = &consoles.error {
        ui.colored_label(RED, format!("Search failed: {e}"));
    }
    if consoles.rows.is_empty() && consoles.manual.is_empty() {
        if !consoles.searched {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Looking for PS5 consoles...");
            });
        } else if consoles.error.is_none() {
            ui.label("No PS5 console found on the network.");
        }
    }

    let mut action = None;
    for (key, row) in consoles.sorted() {
        let manual = consoles.is_manual(row);
        ui.group(|ui| action = show_row(ui, key, row, manual).or(action.take()));
    }
    for (ip, asked) in consoles.without_console() {
        ui.group(|ui| action = show_address(ui, ip, asked).or(action.take()));
    }
    action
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
                let status = row.status();
                let color = match status {
                    Status::On => GREEN,
                    Status::RestMode => ORANGE,
                    Status::NoAnswer | Status::Other(_) => Color32::GRAY,
                };
                ui.colored_label(color, status.text());
                ui.weak(row.console.ip.to_string());
            });
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let button = egui::Button::new("Wake up");
            if ui.add_enabled(row.can_wake(), button).clicked() {
                action = Some(Action::Wake(key.to_string()));
            }
            let remove = egui::Button::new("Remove");
            if manual && ui.add_enabled(row.can_remove(), remove).clicked() {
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
            ui.colored_label(
                RED,
                "This console does not allow being woken up from Spotify.",
            );
            ui.label(ENABLE_WAKE_HELP);
        }
        WakeState::Failed(WakeError::Failed(e)) => {
            ui.colored_label(RED, format!("Wake-up failed: {e}"));
        }
    }
    action
}

/// Show the messages in a text box, which follows the last one and fills the
/// rest of the window.
fn show_messages(ui: &mut egui::Ui, mut messages: &str) {
    egui::ScrollArea::vertical()
        .id_salt("messages")
        .auto_shrink(false)
        .stick_to_bottom(true)
        .show(ui, |ui| {
            // Read-only, but the text can be selected and copied.
            let text = egui::TextEdit::multiline(&mut messages)
                .font(egui::TextStyle::Small)
                .desired_width(f32::INFINITY);
            ui.add_sized(ui.available_size(), text);
        });
}

struct App {
    session: Session,
    /// Address being typed.
    address: String,
    /// Why the address typed could not be added.
    address_error: Option<String>,
    /// Whether to show the messages.
    show_log: bool,
}

impl App {
    fn new(ctx: &egui::Context) -> Self {
        let ctx = ctx.clone();
        Self {
            session: Session::new(config::path(), move || ctx.request_repaint()),
            address: String::new(),
            address_error: None,
            show_log: false,
        }
    }

    /// Show the field to add an address, and the choice to show the log next to it.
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
                match self.session.add(&self.address) {
                    Ok(()) => {
                        self.address.clear();
                        self.address_error = None;
                    }
                    Err(e) => self.address_error = Some(e),
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.checkbox(&mut self.show_log, "Show log");
            });
        });
        for e in [self.address_error.as_deref(), self.session.config_error()]
            .into_iter()
            .flatten()
        {
            ui.colored_label(RED, e);
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.session.update();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let action = egui::CentralPanel::default()
            .show(ui, |ui| {
                ui.vertical_centered(|ui| ui.heading(TITLE));
                ui.add_space(8.0);
                self.show_add_address(ui);
                ui.add_space(4.0);
                let messages_height = if self.show_log {
                    MIN_MESSAGES_HEIGHT
                } else {
                    0.0
                };
                let action = egui::ScrollArea::vertical()
                    .id_salt("consoles")
                    // As high as the list, so that the messages follow it.
                    .auto_shrink([false, true])
                    .max_height(ui.available_height() - messages_height)
                    .show(ui, |ui| show_consoles(ui, self.session.consoles()))
                    .inner;
                if self.show_log {
                    ui.add_space(4.0);
                    show_messages(ui, self.session.messages());
                }
                action
            })
            .inner;
        match action {
            Some(Action::Wake(key)) => self.session.wake(&key),
            Some(Action::Remove(ip)) => self.session.remove(ip),
            None => {}
        }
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

    #[test]
    fn icon_is_valid() {
        let icon = icon();
        assert_eq!((icon.width, icon.height), (256, 256));
    }
}
