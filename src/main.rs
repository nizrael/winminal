#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use eframe::egui;

fn main() -> eframe::Result {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1000.0, 640.0]).with_min_inner_size([480.0, 320.0]),
        // Ctrl+C and friends belong to the terminal; App restores them for text fields.
        clipboard_shortcuts: false,
        ..Default::default()
    };
    let handle = rt.handle().clone();
    eframe::run_native("Winminal", options, Box::new(|cc| Ok(Box::new(winminal::app::App::new(cc, handle)))))
}
