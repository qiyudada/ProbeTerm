//! iperf3 integration: argv building, execution, live streaming, analysis
//! and Markdown reports.
//!
//! A port of `app/desktop/iperf-model.js` plus the iperf section of
//! `app-server.js`. The `/api/iperf/*` routes map onto [`status`], [`run`],
//! [`start_stream`] (+ [`sse_frame`]), [`probe_request`], [`report`] and
//! [`save_report`]; every payload has the shape the Node server sent.

// Every route returns `probex_domain::Result`; its error type is shared by all
// crates and deliberately not boxed.
#![allow(clippy::result_large_err)]

pub mod install;
pub mod js;
pub mod model;
pub mod monitor;
pub mod runner;

pub use install::{
    install_request, install_status, prepare_managed_cygwin_runtime, MANAGED_VERSION,
};
pub use model::*;
pub use monitor::{adb_devices, MonitorSpec};
pub use runner::*;
