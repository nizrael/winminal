#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use eframe::egui;

fn main() -> eframe::Result {
    // Its own button on the taskbar, whoever has started it.
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(windows_sys::w!("Winminal"));
    }
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1000.0, 640.0]).with_min_inner_size([580.0, 520.0]).with_transparent(true).with_icon(eframe::egui::IconData::default()),
        // Ctrl+C and friends belong to the terminal; App restores them for text fields.
        clipboard_shortcuts: false,
        ..Default::default()
    };
    let handle = rt.handle().clone();
    // Starting takes much more memory than running, mostly in the graphics driver.
    handle.spawn(async {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        winminal::look::release_memory();
    });
    eframe::run_native("Winminal", options, Box::new(|cc| Ok(Box::new(winminal::app::App::new(cc, handle)))))
}
