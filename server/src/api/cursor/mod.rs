//! Wires the Cursor-facing API routes.

pub mod account;
pub mod analytics;
pub mod bidi;
pub mod catalog;
pub mod commit_message;
mod handlers;
pub mod http;
pub mod knowledge;
pub mod proxy;
mod run_sse;
pub mod state;

pub use handlers::router;
pub use state::CursorApiState;
