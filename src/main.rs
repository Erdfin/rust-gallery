#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod audio;
mod loader;
mod media;
mod theme;
mod thumb_cache;
mod video;
mod widgets;

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use eframe::egui;

static ERROR_DIALOG_SHOWN: AtomicBool = AtomicBool::new(false);

fn main() {
    install_panic_hook();
    append_log("info", "Lumen Gallery starting");

    if let Err(error) = run_app() {
        let message = format!(
            "Lumen Gallery could not start.\n\n{error:?}\n\n\
             If this is a virtual machine or remote desktop session, update the graphics driver \
             or run the app on a machine with OpenGL support.\n\nLog: {}",
            log_path().display()
        );
        append_log("fatal", &message);
        show_error_dialog("Lumen Gallery startup error", &message);
    }
}

fn run_app() -> eframe::Result<()> {
    let initial = std::env::args_os().nth(1).map(PathBuf::from);
    let icon = load_icon();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([980.0, 640.0])
            .with_title("Lumen Gallery")
            .with_app_id("LumenGallery")
            .with_icon(icon),
        vsync: true,
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        "Lumen Gallery",
        options,
        Box::new(move |cc| Ok(Box::new(app::GalleryApp::new(cc, initial)))),
    )
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let message = format!(
            "Lumen Gallery crashed at startup.\n\n{info}\n\nLog: {}",
            log_path().display()
        );
        append_log("panic", &message);
        show_error_dialog("Lumen Gallery crash", &message);
    }));
}

fn log_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("APPDATA"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("LumenGallery").join("startup.log")
}

fn append_log(level: &str, message: &str) {
    let path = log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "[{level}] {message}");
    }
}

fn show_error_dialog(title: &str, message: &str) {
    if ERROR_DIALOG_SHOWN.swap(true, Ordering::SeqCst) {
        return;
    }
    append_log("dialog", message);
    message_box(title, message);
}

#[cfg(windows)]
fn message_box(title: &str, message: &str) {
    use std::os::windows::ffi::OsStrExt;

    let title: Vec<u16> = OsStr::new(title)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let message: Vec<u16> = OsStr::new(message)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    const MB_OK: u32 = 0x0000_0000;
    const MB_ICONERROR: u32 = 0x0000_0010;

    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(
            hwnd: *mut core::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            utype: u32,
        ) -> i32;
    }

    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            message.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(not(windows))]
fn message_box(_title: &str, message: &str) {
    eprintln!("{message}");
}

fn load_icon() -> Arc<egui::IconData> {
    match image::load_from_memory(include_bytes!("../assets/icon.png")) {
        Ok(image) => {
            let image = image.to_rgba8();
            Arc::new(egui::IconData {
                width: image.width(),
                height: image.height(),
                rgba: image.into_raw(),
            })
        }
        Err(_) => Arc::new(egui::IconData {
            width: 1,
            height: 1,
            rgba: vec![10, 12, 15, 255],
        }),
    }
}
