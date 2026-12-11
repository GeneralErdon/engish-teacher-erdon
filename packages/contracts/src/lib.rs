//! The HTTP bodies and WebSocket events shared by the api and the UI.
//!
//! One Rust type per pydantic model of the Python `vt_contracts`, with the same names and the same
//! JSON. The UI's TypeScript types come from `apps/desktop/openapi.json`, the contract these types
//! are tested against. Request bodies are checked by [`validate::FromJson`], which reports problems
//! with pydantic's `loc`, `type` and `msg`, because the UI shows `msg`.

#[macro_use]
mod macros;

pub mod audio;
pub mod datetime;
pub mod health;
pub mod learner;
pub mod library;
pub mod llm;
pub mod local;
pub mod notebook;
pub mod python;
pub mod speech;
pub mod validate;
pub mod ws;
