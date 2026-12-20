// SPDX-License-Identifier: GPL-3.0-or-later
//! The Pair a phone window (original NBT, core pair.rs): the way the phone
//! reaches the head unit, then what NBT Manager's pairing shows while it runs
//! (the Wi-Fi code as a QR code and as text, a phone's request with Yes and
//! No), then how it ended. The Wi-Fi code holds the car's Wi-Fi key: it stays
//! in this window and is never logged.
use eframe::egui::{self, Color32, RichText};
use nbt_installer_core::pair::{self, Method, Step, WifiCode};

/// A phone's request.
struct Proposal {
    id: String,
    code: Option<String>,
    name: String,
    /// The answer went to the head unit.
    answered: bool,
}

/// What the window asks of the session.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Start(Method),
    Answer { id: String, yes: bool },
    Stop,
    Close,
}

pub struct View {
    method: Method,
    running: bool,
    /// Seconds left, when known.
    seconds: Option<u32>,
    code: Option<WifiCode>,
    no_code: bool,
    /// USB: a phone on the cable, and whether it is ready.
    usb: Option<bool>,
    proposal: Option<Proposal>,
    /// The request expired before an answer.
    expired: bool,
    /// The last pairing's end: whether the phone is paired, and what to do.
    result: Option<(bool, String)>,
}

impl Default for View {
    fn default() -> Self {
        Self {
            method: Method::Wifi,
            running: false,
            seconds: None,
            code: None,
            no_code: false,
            usb: None,
            proposal: None,
            expired: false,
            result: None,
        }
    }
}

impl View {
    /// A pairing was sent to the head unit.
    pub fn started(&mut self) {
        *self = Self {
            method: self.method,
            running: true,
            ..Self::default()
        };
    }

    pub fn step(&mut self, step: Step) {
        match step {
            Step::Started(seconds) | Step::Waiting(seconds) => self.seconds = Some(seconds),
            Step::Code(code) => self.code = Some(code),
            Step::NoCode => self.no_code = true,
            Step::Usb { ready } => self.usb = Some(ready),
            Step::Proposal { id, code, name } => {
                self.expired = false;
                self.proposal = Some(Proposal {
                    id,
                    code,
                    name,
                    answered: false,
                });
            }
            Step::Expired(id) => {
                if self
                    .proposal
                    .as_ref()
                    .is_some_and(|proposal| proposal.id == id)
                {
                    self.proposal = None;
                    self.expired = true;
                }
            }
        }
    }

    /// The pairing ended; the Wi-Fi code goes (wiped when dropped).
    pub fn finished(&mut self, ok: bool, message: String) {
        self.running = false;
        self.code = None;
        self.proposal = None;
        self.result = Some((ok, message));
    }

    /// `idle`: no other operation runs, so a pairing may start.
    pub fn show(&mut self, ctx: &egui::Context, idle: bool) -> Option<Action> {
        let mut action = None;
        egui::Window::new("Pair a phone")
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.set_max_width(440.0);
                if self.running {
                    self.show_running(ui, &mut action);
                } else {
                    self.show_choice(ui, idle, &mut action);
                }
            });
        action
    }

    fn show_choice(&mut self, ui: &mut egui::Ui, idle: bool, action: &mut Option<Action>) {
        if let Some((ok, message)) = &self.result {
            let text = RichText::new(message.as_str());
            ui.label(if *ok {
                text.strong()
            } else {
                text.color(ui.visuals().warn_fg_color)
            });
            ui.add_space(8.0);
        }
        ui.label("Pairs a phone with NBT Manager without the car screen. How does the phone reach the head unit?");
        ui.radio_value(&mut self.method, Method::Wifi, "Wi-Fi");
        ui.label("The head unit's Wi-Fi access point must be on in iDrive. The phone joins it with the QR code this window shows.");
        ui.radio_value(&mut self.method, Method::Usb, "USB cable (Android)");
        ui.label("Plug the Android phone into the car's USB port.");
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(idle, egui::Button::new("Start pairing"))
                .on_disabled_hover_text("Not during another operation.")
                .clicked()
            {
                *action = Some(Action::Start(self.method));
            }
            if ui.button("Close").clicked() {
                *action = Some(Action::Close);
            }
        });
    }

    fn show_running(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        ui.label("In the NBT Manager phone app, tap Pair a car.");
        if let Some(seconds) = self.seconds {
            ui.label(format!("Open for {seconds} s more."));
        }
        match self.method {
            Method::Wifi => match &self.code {
                Some(code) => {
                    ui.label(
                        "Scan this code with the phone app: the phone joins the head unit's Wi-Fi.",
                    );
                    qr(ui, code.as_str());
                    if let Some((name, key)) = pair::wifi_details(code.as_str()) {
                        egui::Grid::new("wifi").num_columns(2).show(ui, |ui| {
                            ui.label("Wi-Fi");
                            ui.add(
                                egui::Label::new(RichText::new(name).monospace()).selectable(true),
                            );
                            ui.end_row();
                            ui.label("Key");
                            ui.add(
                                egui::Label::new(RichText::new(key.as_str()).monospace())
                                    .selectable(true),
                            );
                            ui.end_row();
                        });
                    }
                }
                None if self.no_code => {
                    ui.label("The head unit's Wi-Fi name and key could not be read: join its Wi-Fi in the phone's settings, then tap Pair a car.");
                }
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Waiting for the head unit…");
                    });
                }
            },
            Method::Usb => {
                ui.label(match self.usb {
                    None => "Plug the Android phone into the car's USB port.",
                    Some(false) => "A phone is on the cable.",
                    Some(true) => "The phone on the cable is ready.",
                });
            }
        }
        if self.expired {
            ui.label("The phone's request expired: ask again from the phone.");
        }
        if let Some(proposal) = &mut self.proposal {
            ui.add_space(8.0);
            let name = if proposal.name.is_empty() {
                "A phone"
            } else {
                proposal.name.as_str()
            };
            ui.label(RichText::new(format!("{name} asks to pair.")).strong());
            if let Some(code) = &proposal.code {
                ui.label(format!(
                    "Code {code}: answer Yes only if the phone shows the same code."
                ));
            }
            if proposal.answered {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Answer sent…");
                });
            } else {
                ui.horizontal(|ui| {
                    for (label, yes) in [("Yes, pair", true), ("No", false)] {
                        if ui.button(label).clicked() {
                            proposal.answered = true;
                            *action = Some(Action::Answer {
                                id: proposal.id.clone(),
                                yes,
                            });
                        }
                    }
                });
            }
        }
        ui.add_space(8.0);
        if ui.button("Stop").clicked() {
            *action = Some(Action::Stop);
        }
    }

    /// The window offers the request again (its answer did not arrive).
    #[cfg(test)]
    fn asks(&self) -> Option<&str> {
        self.proposal
            .as_ref()
            .filter(|proposal| !proposal.answered)
            .map(|proposal| proposal.id.as_str())
    }
}

/// `text` as a QR code, dark on white with its quiet zone, drawn as squares.
fn qr(ui: &mut egui::Ui, text: &str) {
    use qrcodegen::{QrCode, QrCodeEcc};
    let Ok(code) = QrCode::encode_text(text, QrCodeEcc::Medium) else {
        ui.label("The code is too long to show.");
        return;
    };
    let modules = code.size() + 8;
    let side = 240.0_f32;
    let cell = side / modules as f32;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, Color32::WHITE);
    for y in 0..code.size() {
        for x in 0..code.size() {
            if code.get_module(x, y) {
                let min = rect.min + egui::vec2((x + 4) as f32 * cell, (y + 4) as f32 * cell);
                painter.rect_filled(
                    egui::Rect::from_min_size(min, egui::vec2(cell, cell)).expand(0.25),
                    0.0,
                    Color32::BLACK,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pairing_shows_its_steps_and_forgets_the_code() {
        let mut view = View::default();
        view.started();
        assert!(view.running);
        let code = match pair::parse("QR WIFI:T:WPA;S:car;P:key;;") {
            pair::Line::Code(code) => code,
            other => panic!("{other:?}"),
        };
        view.step(Step::Code(code));
        view.step(Step::Waiting(110));
        view.step(Step::Proposal {
            id: "9f00".into(),
            code: Some("123456".into()),
            name: "Pixel".into(),
        });
        assert_eq!((view.seconds, view.asks()), (Some(110), Some("9f00")));
        // Another request's end leaves this one.
        view.step(Step::Expired("9f01".into()));
        assert_eq!(view.asks(), Some("9f00"));
        view.step(Step::Expired("9f00".into()));
        assert!(view.asks().is_none() && view.expired);
        view.finished(true, "Paired with Pixel.".into());
        assert!(!view.running && view.code.is_none());
        assert_eq!(view.result, Some((true, "Paired with Pixel.".into())));
        // Again: the last way, nothing of the last run.
        view.method = Method::Usb;
        view.started();
        assert_eq!(
            (view.method, view.result.is_none(), view.expired),
            (Method::Usb, true, false)
        );
    }
}
