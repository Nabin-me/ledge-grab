#![cfg_attr(windows, windows_subsystem = "windows")]
//! Ledge Grab: screenshots that live on the ledge.
//!
//! Platform-neutral modules live here; `win` holds the Windows app and `linux`
//! the GNOME one. The platform module is re-exported at the crate root, so
//! `crate::capture`, `crate::App` and friends resolve to the current platform.
mod anim;
pub mod evidence_pack;
mod frame;
mod geom;
mod ocr;
mod paste_queue;
mod pdf;
mod pointer_timing;
mod redact;
mod redaction_presets;
#[cfg(any(windows, test))]
mod preset_config;
#[cfg(any(windows, test))]
mod export_redaction;
mod scroll_pdf_core;
mod secrets;
#[cfg(any(windows, test))]
mod search;
mod store;
// Installed only by the Windows app so far; the Linux build has no releases yet.
#[cfg_attr(not(windows), allow(dead_code))]
mod update;
mod vk;

#[cfg(windows)]
mod win;
#[cfg(windows)]
#[allow(unused_imports)]
pub use win::*;

#[cfg(not(windows))]
mod linux;
#[cfg(not(windows))]
#[allow(unused_imports)]
pub use linux::*;

/// Private launch mode: no registered shortcuts or copied-image monitoring.
pub fn scroll_pdf_preview() -> bool {
    static PREVIEW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PREVIEW.get_or_init(|| option_env!("LEDGE_GRAB_SCROLL_PDF_PREVIEW_BUILD").is_some()
        || std::env::var_os("LEDGE_GRAB_SCROLL_PDF_PREVIEW").is_some())
}

pub fn testing() -> bool {
    static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *T.get_or_init(|| std::env::var_os("LEDGE_GRAB_TEST").is_some())
}

/// Test-only fault injection: make background shot writes fail.
fn save_should_fail() -> bool {
    testing() && std::env::var_os("LEDGE_GRAB_FAIL_SAVES").is_some()
}

/// Timings, only when a test asks for them.
pub fn note(s: &str) {
    if let Some(p) = std::env::var_os("LEDGE_GRAB_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "{s}");
        }
    }
}

fn main() {
    #[cfg(windows)]
    {
        let mut args = std::env::args_os().skip(1);
        if args.next().is_some_and(|a| a == "--redact-pngs") {
            // The executable normally uses the Windows GUI subsystem. Attach to
            // the invoking terminal for CLI status, without creating a window.
            win::attach_parent_console();
            if let Err(err) = export_redaction::cli(args) {
                win::cli_line(err, true);
                win::cli_line("\n", true);
                std::process::exit(1);
            }
            return;
        }
    }
    #[cfg(windows)]
    win::run();
    #[cfg(not(windows))]
    linux::run();
}
