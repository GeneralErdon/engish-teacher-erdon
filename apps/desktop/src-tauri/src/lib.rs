//! voice-tutor desktop shell: a native Tauri 2 window around the React UI in `../src`.
//!
//! Pure, unit-tested modules (`audio`, `permissions`, and `local`'s with the `local-backend`
//! feature) hold the logic; `shell` and `local`'s wiring connect them to Tauri.

pub mod audio;
#[cfg(feature = "local-backend")]
mod local;
mod permissions;
mod shell;

pub use shell::run;
