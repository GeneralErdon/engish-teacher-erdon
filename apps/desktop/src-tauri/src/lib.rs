//! voice-tutor desktop shell: a native Tauri 2 window around the React UI in `../src`.
//!
//! Pure, unit-tested modules (`audio`, `permissions`, `backend`, `local`'s with the
//! `local-backend` feature and `embedded`'s with `embedded-backend`) hold the logic; `shell` and
//! the two backends' wiring connect them to Tauri.

pub mod audio;
#[cfg(any(feature = "local-backend", feature = "embedded-backend"))]
pub mod backend;
#[cfg(feature = "embedded-backend")]
pub mod embedded;
#[cfg(feature = "local-backend")]
mod local;
mod permissions;
mod shell;

pub use shell::run;
