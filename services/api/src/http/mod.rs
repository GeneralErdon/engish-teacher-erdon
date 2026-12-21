//! The HTTP API: routes, request bodies, errors, the contract and the middleware, as the Python
//! api's `FastAPI` app served them.

pub mod body;
pub mod cors;
pub mod errors;
pub mod health;
pub mod hosts;
pub mod learner;
pub mod library;
pub mod llm;
pub mod local;
pub mod notebook;
pub mod openapi;
pub mod speech;
pub mod static_ui;
pub(crate) mod token;
pub mod ws;
