//! Dictation client. Hold the hotkey (or tap it in toggle mode), talk, release. The clip goes to the
//! laptop and the text comes back.
//!
//! While idle this process is two blocked threads: no timers, no polling,
//! no open microphone. The mic is only open while the key is held.
//! It never listens on a port.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod overlay;
#[cfg(windows)]
mod rawkey;
#[cfg(windows)]
mod sound;
mod format;
mod theme;
#[cfg(windows)]
mod tray;

#[cfg(windows)]
fn main() {
    app::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("dictation-client only runs on Windows");
}
