#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod app;
mod dialogs;
mod i18n;
mod icons;
mod media_workers;
mod panels;
mod shortcuts;
mod theme;
mod workspace;

use app::{CliOptions, KadrApp};
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

fn parse_cli() -> CliOptions {
    let mut args = std::env::args().skip(1);
    let mut open_project = None;
    let mut seek_secs = None;
    let mut screenshot_path = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--open" => open_project = args.next().map(PathBuf::from),
            "--seek" => seek_secs = args.next().and_then(|s| s.parse::<f64>().ok()),
            "--screenshot" => screenshot_path = args.next().map(PathBuf::from),
            _ if !arg.starts_with('-') && open_project.is_none() => {
                open_project = Some(PathBuf::from(arg));
            }
            _ => {}
        }
    }

    CliOptions {
        open_project,
        seek_secs,
        screenshot_path,
    }
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,wgpu=warn")),
        )
        .init();

    kadr_media::init();
    let cli = parse_cli();

    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default()
            .with_title("Kadr — Video Editor")
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([960.0, 640.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Kadr",
        options,
        Box::new(move |cc| Ok(Box::new(KadrApp::new(cc, cli)))),
    )
    .map_err(|e| anyhow::anyhow!("eframe error: {e}"))?;

    Ok(())
}
