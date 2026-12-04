// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// The drive back-end is Windows-only; on other platforms parts of it are unused.
#![cfg_attr(not(windows), allow(dead_code))]

mod cache;
mod config;
#[cfg(windows)]
mod fs;
mod logger;
mod mount;
mod remote;
mod secrets;
mod ui;

fn main() {
    logger::init();
    log::info!("DiskMountSFTP {} starting", env!("CARGO_PKG_VERSION"));
    ui::run();
}
