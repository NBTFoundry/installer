// SPDX-License-Identifier: GPL-3.0-or-later
use eframe::egui;
use nbt_installer_core::evo_ssh::display_check::{self, Status};
use std::{net::Ipv4Addr, sync::mpsc, time::Duration};

#[derive(Default)]
pub struct View {
    gateway: String,
    pending: Option<mpsc::Receiver<Status>>,
    result: Option<Status>,
}

fn message(status: Status) -> &'static str {
    match status {
        Status::Normal => {
            "Default session, normal energy (00), extended mode off. This does not confirm that the display works."
        }
        Status::FlashEnergy => {
            "Flash energy mode (03) on both reads. Leave any programming uninterrupted. Do not retry the unlock. Seek diagnostic assistance."
        }
        Status::NonDefault => {
            "The default diagnostic session was not confirmed. Leave programming uninterrupted."
        }
        Status::Other => {
            "Non-normal energy or extended mode active. Leave any programming uninterrupted."
        }
        Status::Changed => {
            "The two readings differed. The head unit may still be restarting. Wait for it to finish."
        }
        Status::Unconfirmed => {
            "No reliable result. Check the gateway address, cable and ignition after any programming has finished."
        }
    }
}

impl View {
    pub fn new(gateway: String) -> Self {
        Self {
            gateway,
            ..Self::default()
        }
    }

    fn start(&mut self, gateway: Ipv4Addr) {
        let (send, receive) = mpsc::channel();
        self.pending = Some(receive);
        std::thread::spawn(move || {
            let status = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map(|runtime| runtime.block_on(display_check::check(gateway)))
                .unwrap_or(Status::Unconfirmed);
            let _ = send.send(status);
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> bool {
        let mut close = false;
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("Black display check");
            ui.label("NBT EVO · Read only over ENET · No SSH");
            ui.separator();
            if let Some(receive) = &self.pending {
                self.result = Some(match receive.try_recv() {
                    Ok(status) => status,
                    Err(mpsc::TryRecvError::Disconnected) => Status::Unconfirmed,
                    Err(mpsc::TryRecvError::Empty) => {
                        ui.spinner();
                        ui.label("Reading session, energy and extended mode twice…");
                        ui.ctx().request_repaint_after(Duration::from_millis(100));
                        return;
                    }
                });
                self.pending = None;
            }
            if let Some(status) = self.result {
                ui.strong(message(status));
                ui.label("No changes requested.");
            } else {
                ui.label("Use only after programming has finished. This checks the diagnostic session, energy mode and extended mode twice, two seconds apart.");
                ui.label("ENET gateway IPv4 address");
                ui.text_edit_singleline(&mut self.gateway);
                let ip = super::parse_gateway(&self.gateway).flatten();
                if ui.add_enabled(ip.is_some(), egui::Button::new("Check display state")).clicked()
                    && let Some(ip) = ip {
                    self.start(ip);
                    ui.ctx().request_repaint();
                    return;
                }
            }
            ui.add_space(12.0);
            close = ui.button("Back to installer").clicked();
        });
        close
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_does_not_connect_and_a_lost_worker_is_inconclusive() {
        let mut view = View::default();
        egui::__run_test_ui(|ui| assert!(!view.show(ui)));
        assert!(view.pending.is_none());
        let (tx, rx) = mpsc::channel();
        view.pending = Some(rx);
        drop(tx);
        egui::__run_test_ui(|ui| assert!(!view.show(ui)));
        assert_eq!(view.result, Some(Status::Unconfirmed));
    }
}
