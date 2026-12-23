//! iperf3 throughput testing. Measurement stays in the external iperf3; the
//! core owns argv construction, the live stream, analysis and reports.

use axum::extract::State;
use axum::response::Response;
use serde_json::json;

use crate::body::{ok, JsonBody};
use crate::error::ApiResult;
use crate::ApiState;

pub async fn status() -> Response {
    ok(probex_iperf::status().await)
}

pub async fn run(JsonBody(body): JsonBody) -> ApiResult {
    Ok(ok(probex_iperf::run(&body).await?))
}

/// Live run as SSE. Closing the response (Stop) cancels the token, which kills
/// the iperf3 process tree.
pub async fn stream(JsonBody(body): JsonBody) -> ApiResult {
    let cancel = probex_iperf::CancellationToken::new();
    let mut events = probex_iperf::start_stream(body, cancel.clone()).await?;
    let (emit, response) = crate::sse::channel();
    tokio::spawn(async move {
        let _guard = cancel.clone().drop_guard();
        while let Some(event) = events.recv().await {
            if !emit.raw(probex_iperf::sse_frame(&event)).await {
                cancel.cancel();
                break;
            }
        }
    });
    Ok(response)
}

pub async fn stop(JsonBody(body): JsonBody) -> ApiResult {
    Ok(ok(probex_iperf::stop_request(&body)?))
}

pub async fn probe(JsonBody(body): JsonBody) -> ApiResult {
    Ok(ok(probex_iperf::probe_request(&body).await?))
}

pub async fn monitor_sample(JsonBody(body): JsonBody) -> ApiResult {
    Ok(ok(probex_iperf::monitor::sample_request(&body).await?))
}

pub async fn install_status() -> Response {
    ok(probex_iperf::install_status())
}

pub async fn install(JsonBody(body): JsonBody) -> ApiResult {
    Ok(ok(probex_iperf::install_request(&body)?))
}

pub async fn adb_devices() -> Response {
    ok(probex_iperf::adb_devices().await)
}

pub async fn report(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    Ok(ok(probex_iperf::report(&body, &state.ctx.user_data_dir)?))
}

pub async fn save_report(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let mut saved = probex_iperf::save_report(&body, &state.ctx.user_data_dir)?;
    if saved.get("ok").is_none() {
        saved["ok"] = json!(true);
    }
    Ok(ok(saved))
}
