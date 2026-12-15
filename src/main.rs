#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use std::path::PathBuf;
use tiny_csv::ui::app::{App, Script};

/// Velopack legt in der portablen Version eine `.portable`-Datei neben das Programm.
/// Dann bleiben auch die Einstellungen in diesem Ordner.
fn portable_settings() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let root = exe.ancestors().skip(1).take(2).find(|d| d.join(".portable").exists())?;
    Some(root.join("einstellungen.ron"))
}

fn main() -> eframe::Result {
    // Muss zuerst laufen: erledigt Installation, Update und Deinstallation.
    velopack::VelopackApp::build().run();

    let mut files = vec![];
    let mut script = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        if a == "--foto" {
            let mode = args.next().unwrap_or_default().to_string_lossy().into_owned();
            let out = args.next().unwrap_or_default().into();
            script = Some(Script { out, mode, frames: 0, later: None });
        } else {
            files.push(PathBuf::from(a));
        }
    }
    let icon = image::load_from_memory(include_bytes!("../assets/icon.png")).expect("Symbol").into_rgba8();
    let icon = egui::IconData { width: icon.width(), height: icon.height(), rgba: icon.into_raw() };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("tiny_csv")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([760.0, 480.0])
            .with_icon(icon),
        renderer: eframe::Renderer::Wgpu,
        persistence_path: portable_settings(),
        ..Default::default()
    };
    eframe::run_native("tiny_csv", options, Box::new(|cc| Ok(Box::new(App::new(cc, files, script)))))
}
