//! Serial port listing, USB topology and hardware info. Scans are cached
//! (with in-flight dedup) and invalidated by the hot-plug signature.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use probex_device::ports::DeviceApi;
use probex_device::usb::hwinfo::HwinfoOutput;
use probex_domain::ErrorCode;
use serde::Deserialize;
use serde_json::json;

use crate::body::{json_response, ok, text_response};
use crate::error::{ApiError, ApiResult};
use crate::ApiState;

#[derive(Default)]
pub struct DeviceCaches {
    pub api: DeviceApi,
}

#[derive(Deserialize)]
pub struct PortsQuery {
    enrich: Option<String>,
    force: Option<String>,
}

pub async fn serial_ports(State(state): State<ApiState>, Query(q): Query<PortsQuery>) -> ApiResult {
    // `enrich=0` is the fast first pass; the enriched pass follows.
    let enrich = q.enrich.as_deref() != Some("0");
    let force = q.force.as_deref() == Some("1");
    Ok(ok(state.ctx.caches.api.serial_ports(enrich, force).await?))
}

pub async fn usb_signature(State(state): State<ApiState>) -> Response {
    ok(state.ctx.caches.api.usb_signature())
}

#[derive(Deserialize)]
pub struct TreeQuery {
    node: Option<String>,
    force: Option<String>,
}

pub async fn usb_tree(State(state): State<ApiState>, Query(q): Query<TreeQuery>) -> ApiResult {
    let node = q.node.as_deref().map(str::trim).filter(|n| !n.is_empty());
    match state
        .ctx
        .caches
        .api
        .usb_tree(node, q.force.as_deref() == Some("1"))
        .await
    {
        Ok(payload) => Ok(ok(payload)),
        Err(err) if err.code == ErrorCode::NotFound => Err(ApiError(err)),
        Err(err) => Ok(json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": "usb tree failed", "message": err.message }),
        )),
    }
}

#[derive(Deserialize)]
pub struct HwinfoQuery {
    format: Option<String>,
}

pub async fn hwinfo(State(state): State<ApiState>, Query(q): Query<HwinfoQuery>) -> Response {
    let format = q.format.unwrap_or_else(|| "json".into());
    match state.ctx.caches.api.hwinfo(&format).await {
        Ok(HwinfoOutput::Json(value)) => ok(value),
        Ok(HwinfoOutput::Text(text)) => {
            text_response(StatusCode::OK, "text/markdown; charset=utf-8", text)
        }
        Err(err) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": "hwinfo failed", "message": err.message }),
        ),
    }
}

/// Hardware summary for AI prompts (best effort).
pub async fn hwinfo_markdown() -> Option<String> {
    let output = tokio::task::spawn_blocking(|| probex_device::usb::hwinfo("markdown"))
        .await
        .ok()?
        .ok()?;
    match output {
        HwinfoOutput::Text(text) => Some(text),
        HwinfoOutput::Json(_) => None,
    }
}
