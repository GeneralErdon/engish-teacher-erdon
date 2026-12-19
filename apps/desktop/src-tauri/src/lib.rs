//! voice-tutor desktop shell: a native Tauri 2 window around the React UI in `../src`.
//!
//! Pure, unit-tested modules (`audio`, `permissions`, `backend`, and `local`'s with the
//! `local-backend` feature) hold the logic; `shell` and `local`'s wiring connect them to Tauri.

pub mod audio;
#[cfg(any(feature = "local-backend", feature = "embedded-backend"))]
pub mod backend;
#[cfg(feature = "local-backend")]
mod local;
mod permissions;
mod shell;

pub use shell::run;
