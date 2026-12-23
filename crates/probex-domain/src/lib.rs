//! probeX domain model.
//!
//! Every other crate speaks in these types. Nothing here knows about Tauri,
//! HTTP, MCP or a concrete device: the domain layer is the contract shared by
//! the UI bridge, the compatibility API, the MCP server and the CLI.

pub mod error;
pub mod events;
pub mod model;

pub use error::{ErrorCode, ProbeXError, Result};
pub use events::CoreEvent;
pub use model::*;

/// Version of the probeX core. Single source of truth for the Rust side.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const APP_NAME: &str = "ProbeTerm";
