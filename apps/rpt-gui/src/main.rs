//! `rpt-gui` — a desktop front end for `rpt-render`.
//!
//! Pick a Crystal Reports `.rpt`, enter PostgreSQL connection details (and test them), fill in the
//! report's parameters, and export a PDF and/or an Excel workbook. The export itself is done by the
//! bundled `rpt-render` binary (see [`job`]); this app is the form around it.
//!
//! Built for macOS and Windows. On other platforms the binary only prints a notice — use `rpt-render`
//! directly there.

// A GUI on Windows must not open a console window of its own.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
mod conn;
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
mod job;

#[cfg(any(target_os = "macos", windows))]
mod app;

#[cfg(any(target_os = "macos", windows))]
fn main() -> std::process::ExitCode {
    match app::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rpt-gui: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn main() -> std::process::ExitCode {
    eprintln!(
        "rpt-gui is built for macOS and Windows; on this platform use `rpt-render` directly."
    );
    std::process::ExitCode::FAILURE
}
