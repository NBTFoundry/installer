// SPDX-License-Identifier: GPL-3.0-or-later
//! Dedicated desktop screen. While shown, no other installer controls run.
use eframe::egui::{self, RichText};
use nbt_installer_core::evo_ssh::recovery::{self, Checked};
use std::{sync::mpsc, time::Duration};
use zeroize::Zeroizing;

type Reply = Result<Option<Checked>, &'static str>;

#[derive(Default)]
pub struct View {
    ready: Option<Checked>,
    pending: Option<mpsc::Receiver<Reply>>,
    parked: bool,
    finished: bool,
    suffix: Zeroizing<String>,
    status: Option<&'static str>,
    done: bool,
}

impl View {
    fn start(&mut self, action: impl Future<Output = Reply> + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.status = None;
        std::thread::spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| "Could not start diagnostics.")
                .and_then(|runtime| runtime.block_on(action));
            let _ = tx.send(result);
        });
    }

    fn poll(&mut self) {
        let Some(rx) = &self.pending else { return };
        let result = match rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("Check interrupted. State unknown. Do not retry or reset.")
            }
            Ok(reply) => reply,
        };
        self.pending = None;
        match result {
            Ok(Some(checked)) => self.ready = Some(checked),
            Ok(None) => {
                self.done = true;
                self.status = Some(
                    "Normal energy mode verified twice. Check the factory display. If it is still black, seek qualified diagnostics.",
                );
            }
            Err(message) => self.status = Some(message),
        }
    }

    fn confirmed(&self) -> bool {
        self.parked
            && self.finished
            && self
                .ready
                .as_ref()
                .is_some_and(|check| check.fresh() && check.matches(&self.suffix))
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> bool {
        self.poll();
        let mut close = false;
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading("Black screen rescue");
                ui.label("BMW i3 · NBT EVO · Wired ENET only");
                ui.separator();
                if self.pending.is_some() {
                    if ui.ctx().input(|input| input.viewport().close_requested()) {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    }
                    ui.spinner();
                    ui.label("Keep the cable connected and power stable until this finishes.");
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
                    return;
                }
                if let Some(status) = self.status {
                    ui.label(RichText::new(status).strong());
                } else if self.ready.is_none() {
                    ui.label("Use only after a completed offline SSH attempt left the display black. This check reads the head unit without SSH. It makes no changes.");
                    ui.colored_label(ui.visuals().warn_fg_color, "Stop if programming may be active, interrupted or unverified. Changing modes during a write can damage the head unit.");
                    ui.checkbox(&mut self.parked, "The i3 is parked with ignition on, stable 12 V support and only one vehicle connected.");
                    ui.checkbox(&mut self.finished, "All other tools are closed. No programming or updates are running. No erase or flash write started, or the write was verified.");
                    if ui.add_enabled(self.parked && self.finished, egui::Button::new("Check head unit (read only)")).clicked() {
                        self.start(async { recovery::check().await.map(Some) });
                        ui.ctx().request_repaint();
                        return;
                    }
                } else {
                    ui.ctx().request_repaint_after(Duration::from_secs(1));
                    if !self.ready.as_ref().unwrap().fresh() {
                        self.ready = None;
                        self.suffix = Zeroizing::default();
                        self.status = Some("Check expired. Go back and start a new check.");
                        ui.ctx().request_repaint();
                    } else {
                        ui.strong("Flash energy mode (03) confirmed");
                        ui.label("The gateway and head unit match. The diagnostic session is normal and extended mode is off.");
                        ui.label("Experimental. Request normal energy mode once, then verify twice. No reboot, firmware write, SSH unlock or fault clearing.");
                        ui.colored_label(ui.visuals().warn_fg_color, "The installer cannot rule out other tools or incomplete writes from previous runs. Cancel if unsure.");
                        ui.label("Confirm the vehicle by entering the last 7 VIN characters. These are checked locally and never logged.");
                        let mut entry = egui::TextEdit::singleline(&mut *self.suffix)
                            .password(true)
                            .char_limit(7)
                            .hint_text("Last 7 characters")
                            .show(ui);
                        // Password mode masks the display, but the widget retains an undo stack.
                        entry.state.clear_undoer();
                        if self.suffix.len() >= 7 && !self.confirmed() {
                            ui.label("Vehicle confirmation does not match. Check the vehicle or cancel.");
                        }
                        if ui.add_enabled(self.confirmed(), egui::Button::new("Rescue display · Request normal mode once")).clicked() {
                            let checked = self.ready.take().unwrap();
                            let suffix = std::mem::take(&mut self.suffix);
                            self.start(async move { recovery::rescue(checked, &suffix).await.map(|()| None) });
                            ui.ctx().request_repaint();
                            return;
                        }
                    }
                }
                ui.add_space(12.0);
                if ui.button(if self.done || self.status.is_some() { "Back to installer" } else { "Cancel" }).clicked() {
                    close = true;
                }
            });
        });
        close
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safety_acknowledgements_alone_never_enable_a_change() {
        let mut view = View::default();
        egui::__run_test_ui(|ui| assert!(!view.show(ui)));
        assert!(view.pending.is_none());
        view.parked = true;
        view.finished = true;
        view.suffix.push_str("ABCDEFG");
        assert!(!view.confirmed());
        egui::__run_test_ui(|ui| assert!(!view.show(ui)));
        assert!(view.pending.is_none());
        assert!(view.ready.is_none());
    }

    #[test]
    fn lost_worker_never_reports_success_or_retries() {
        let (tx, rx) = mpsc::channel();
        let mut view = View {
            pending: Some(rx),
            ..View::default()
        };
        egui::__run_test_ui(|ui| assert!(!view.show(ui)));
        drop(tx);
        egui::__run_test_ui(|ui| assert!(!view.show(ui)));
        assert!(view.status.is_some());
        assert!(!view.done && !view.confirmed());
        assert!(view.pending.is_none());
    }
}
