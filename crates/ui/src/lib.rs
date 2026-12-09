//! Oopsie's screens. The guided path asks one thing per screen in plain words; expert tools
//! sit behind More options (`AGENTS.md §2.3`).
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![forbid(unsafe_code)]

pub mod app;
pub mod screens;
pub mod thumbs;
pub mod words;

pub use app::App;
use eframe::egui;

impl eframe::App for App {
    fn on_exit(&mut self) {
        self.quit();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if !fonts_ready(ui.ctx()) {
            // Fonts set this frame take effect on the next; draw nothing until then.
            setup(ui.ctx());
            ui.ctx().request_repaint();
            return;
        }
        let busy = self.tick();
        let uploaded = self.thumbs.upload(ui.ctx());
        let t = oopsie_ui_kit::theme::current(ui.ctx());
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(t.window))
            .show(ui, |ui| screens::show(self, ui));
        if busy || uploaded {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

/// True once the named font families are in place.
pub fn fonts_ready(ctx: &egui::Context) -> bool {
    let probe = oopsie_ui_kit::fonts::family(oopsie_ui_kit::fonts::Weight::Bold, 40.0);
    ctx.fonts(|f| f.definitions().families.contains_key(&probe))
}

/// Sets up fonts and the theme on a new context.
pub fn setup(ctx: &egui::Context) -> String {
    let line = oopsie_ui_kit::fonts::install(ctx);
    oopsie_ui_kit::theme::set_current(ctx, &oopsie_ui_kit::theme::Theme::default());
    line
}
