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
    // `--check-winfsp`: exit with 0 if drives can be mounted, 1 if not (the
    // reason goes to the log). The installer test in CI uses it.
    if std::env::args().any(|a| a == "--check-winfsp") {
        let problem = mount::platform_check();
        match &problem {
            None => log::info!("WinFsp check: OK"),
            Some(msg) => log::error!("WinFsp check failed: {msg}"),
        }
        std::process::exit(i32::from(problem.is_some()));
    }
    ui::run();
}
