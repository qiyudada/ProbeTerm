//! probeX analysis: pure-Rust port of the Python analysis pipeline.
//!
//! | module | Python / JS origin |
//! |---|---|
//! | [`purity`] | `src/purity.py` (+ [`provenance`]: `src/provenance.py`, `decode_raw`) |
//! | [`patterns`] | `src/failure_patterns.py` and `app/desktop/analysis-model.js` |
//! | [`context`] | `src/context_packer.py` |
//! | [`sms`] | `src/sms_pdu_codec.py` |
//! | [`observe`] | `src/observe_config.py` + `src/observe.py` |
//! | [`tracker`] | `src/log_tracker.py` + `src/tracking_report.py` |
//! | [`export`] | `src/ai_export.py` |
//! | [`skill_kb`] | `src/skill_kb.py` |
//! | [`quick_commands`] | `src/quick_commands.py` |
//! | [`models`] | `src/models.py` |
//! | [`api`] | the app-server.js routes that used to shell out to the CLI |
//!
//! Everything is synchronous and works on in-memory text; file I/O only
//! happens in the explicit path-taking helpers.

// `ProbeXError` is the crate-wide error contract (owned by probex-domain).
#![allow(clippy::result_large_err)]

pub mod api;
pub mod context;
pub mod doc_kb;
pub mod export;
pub mod models;
pub mod observe;
pub mod patterns;
pub mod provenance;
pub mod purity;
pub mod quick_commands;
pub mod skill_kb;
pub mod sms;
pub mod tracker;
pub mod util;

pub use models::*;
