#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod audio;
mod loader;
mod media;
mod theme;
mod video;
mod widgets;

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui;

fn main() -> eframe::Result<()> {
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
