//! Lightweight Tauri desktop shell for WB Code.
#![forbid(unsafe_code)]

#[cfg(feature = "desktop")]
mod desktop;

#[cfg(feature = "desktop")]
pub use desktop::run;
