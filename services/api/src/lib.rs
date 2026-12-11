//! The voice-tutor api in Rust (docs/superpowers/specs/2026-12-10-rust-api-design.md).
//!
//! The layers are the Python api's: `domain` is pure, `ports` are traits, `adapters` reach the
//! outside world, `services` hold the use cases, and `http` serves them.

pub mod adapters;
pub mod app;
pub mod config;
pub mod container;
pub mod domain;
pub mod http;
pub mod lifeline;
pub mod logs;
pub mod ports;
pub mod pydantic_lax;
pub mod pydatetime;
pub mod pystr;
pub mod pyyaml;
pub mod realtime;
pub mod secret;
pub mod server;
pub mod services;
pub mod teacher;
