//! The Oopsie desktop app.
//!
//! The same program also runs as the deep-search worker (`--carve-worker`) and, on Linux, as
//! the helper `pkexec` starts to open a drive (`--open-helper`).
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![windows_subsystem = "windows"]

use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args();
    match args.nth(1).as_deref() {
        Some(oopsie_recovery::carve::WORKER_FLAG) => {
            return ExitCode::from(oopsie_recovery::carve::worker_main().clamp(0, 255) as u8);
        }
        #[cfg(unix)]
        Some("--open-helper") => {
            let path = args.next().unwrap_or_default();
            return match oopsie_platform::run_open_helper(&path) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            };
        }
        _ => {}
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| "oopsie".into());
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Oopsie")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([980.0, 700.0])
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png"))
                    .unwrap_or_default(),
            ),
        ..Default::default()
    };
    std::thread::spawn(oopsie_ui::app::clean_old_work_dirs);
    let result = eframe::run_native(
        "Oopsie",
        options,
        Box::new(move |cc| {
            oopsie_ui::setup(&cc.egui_ctx);
            Ok(Box::new(oopsie_ui::App::new(
                exe,
                oopsie_recovery::scan::default_inspector(),
            )))
        }),
    );
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Oopsie couldn't open its window: {e}");
            ExitCode::FAILURE
        }
    }
}
