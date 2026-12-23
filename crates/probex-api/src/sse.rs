//! Server-Sent Events in the exact framing `beginSse` produced.

use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::Response;
use futures_util::StreamExt;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

/// `event: X\ndata: JSON\n\n`
pub fn frame(event: &str, data: &Value) -> String {
    format!(
        "event: {event}\ndata: {}\n\n",
        serde_json::to_string(data).unwrap_or_else(|_| "null".into())
    )
}

/// An emitter plus the streaming response. When the client goes away the
/// receiver is dropped and `Emitter::send` starts failing, which is the
/// producer's cancellation signal.
pub fn channel() -> (Emitter, Response) {
    let (tx, rx) = mpsc::channel::<String>(256);
    let stream =
        ReceiverStream::new(rx).map(|chunk| Ok::<_, std::convert::Infallible>(chunk.into_bytes()));
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(stream))
        .unwrap();
    crate::body::add_cors(response.headers_mut());
    (Emitter { tx }, response)
}

#[derive(Clone)]
pub struct Emitter {
    tx: mpsc::Sender<String>,
}

impl Emitter {
    /// Returns false once the client has gone away.
    pub async fn emit(&self, event: &str, data: Value) -> bool {
        self.tx.send(frame(event, &data)).await.is_ok()
    }

    pub async fn raw(&self, chunk: String) -> bool {
        self.tx.send(chunk).await.is_ok()
    }

    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }

    /// Resolves when the client has gone away.
    pub async fn closed(&self) {
        self.tx.closed().await;
    }
}
