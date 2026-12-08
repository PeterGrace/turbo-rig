use std::future::Future;

use futures::StreamExt;
use rig_core::http_client::{
    self, Bytes, HttpClientExt, LazyBody, MultipartForm, Request, Response, StreamingResponse,
    framing::{NdjsonFramer, SseEvent, SseFramer},
};

const MAX_LISTING_BYTES: usize = 2 * 1024 * 1024;
const MAX_STREAM_FRAME: usize = 2 * 1024 * 1024;

/// Bounds listing replies and checks continuation information Rig otherwise drops.
#[derive(Clone)]
pub(super) struct ListingTransport {
    client: rig_reqwest::ReqwestClient,
    anthropic: bool,
}

impl ListingTransport {
    pub fn new(client: rig_reqwest::ReqwestClient, anthropic: bool) -> Self {
        Self { client, anthropic }
    }
}

impl HttpClientExt for ListingTransport {
    fn send(
        &self,
        req: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        let client = self.client.clone();
        let anthropic = self.anthropic;
        async move {
            let response = client.send_streaming(req).await?;
            let (parts, mut stream) = response.into_parts();
            let body: LazyBody = Box::pin(async move {
                let mut data = Vec::new();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk?;
                    if chunk.len() > MAX_LISTING_BYTES.saturating_sub(data.len()) {
                        return Err(invalid("listing response exceeds size limit"));
                    }
                    data.extend_from_slice(&chunk);
                }
                if anthropic {
                    let page: serde_json::Value =
                        serde_json::from_slice(&data).map_err(|_| invalid("invalid listing"))?;
                    if page.get("has_more").and_then(serde_json::Value::as_bool) == Some(true)
                        && !page
                            .get("last_id")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|cursor| !cursor.is_empty())
                    {
                        return Err(http_client::Error::permanent(InvalidContinuation));
                    }
                }
                Ok(Bytes::from(data))
            });
            Ok(Response::from_parts(parts, body))
        }
    }

    fn send_multipart(
        &self,
        req: Request<MultipartForm>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        self.client.send_multipart(req)
    }

    async fn send_streaming(&self, req: Request<Bytes>) -> http_client::Result<StreamingResponse> {
        self.client.send_streaming(req).await
    }
}

fn invalid(message: &'static str) -> http_client::Error {
    http_client::Error::permanent(std::io::Error::other(message))
}

#[derive(Debug)]
struct InvalidContinuation;

impl std::fmt::Display for InvalidContinuation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid listing continuation")
    }
}

impl std::error::Error for InvalidContinuation {}

pub(super) fn is_invalid_continuation(error: &http_client::Error) -> bool {
    matches!(error, http_client::Error::Permanent(source) if source.is::<InvalidContinuation>())
}

/// Strip provider diagnostics before Rig can log or return their contents.
#[derive(Clone)]
pub(super) struct CompletionTransport {
    pub client: rig_reqwest::ReqwestClient,
    pub format: CompletionFormat,
}

#[derive(Clone, Copy)]
pub(super) enum CompletionFormat {
    OpenAi,
    Anthropic,
    Gemini,
    Ollama,
}

fn sanitize(error: http_client::Error) -> http_client::Error {
    if let Some(status) = error.non_success_status() {
        http_client::Error::non_success_with_details(status, Default::default(), String::new())
    } else {
        invalid("provider transport failed")
    }
}

fn is_error(format: CompletionFormat, data: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(data) else {
        return false;
    };
    let error = value.get("error");
    let kind = value.get("type").and_then(serde_json::Value::as_str);
    match format {
        CompletionFormat::OpenAi => {
            let populated = error.is_some_and(|value| {
                value.is_object() || value.as_str().is_some_and(|s| !s.is_empty())
            });
            let choices = value
                .get("choices")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|v| !v.is_empty());
            (populated && !choices) || matches!(kind, Some("error" | "response.failed"))
        }
        CompletionFormat::Anthropic => kind == Some("error"),
        CompletionFormat::Gemini => {
            error.is_some_and(|value| !value.is_null())
                || value
                    .pointer("/promptFeedback/blockReason")
                    .is_some_and(|reason| match reason {
                        serde_json::Value::String(reason) => !matches!(
                            reason.as_str(),
                            "BLOCK_REASON_UNSPECIFIED" | "BLOCKED_REASON_UNSPECIFIED"
                        ),
                        serde_json::Value::Number(_) => true,
                        _ => false,
                    })
        }
        CompletionFormat::Ollama => error.is_some_and(|value| !value.is_null()),
    }
}

fn sse_bytes(event: &SseEvent) -> Bytes {
    let mut output = String::new();
    if event.event != "message" {
        output.push_str("event: ");
        output.push_str(&event.event);
        output.push('\n');
    }
    for line in event.data.split('\n') {
        output.push_str("data: ");
        output.push_str(line);
        output.push('\n');
    }
    output.push('\n');
    Bytes::from(output)
}

impl HttpClientExt for CompletionTransport {
    fn send(
        &self,
        req: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        let sent = self.client.send(req);
        let format = self.format;
        async move {
            let response = sent.await.map_err(sanitize)?;
            let (mut parts, body) = response.into_parts();
            let streaming_body = parts
                .headers
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| {
                    value
                        .split(';')
                        .next()
                        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"))
                });
            parts.headers.clear();
            if streaming_body {
                parts.headers.insert(
                    "content-type",
                    "text/event-stream"
                        .parse()
                        .map_err(|_| invalid("invalid content type"))?,
                );
            }
            let body: LazyBody = Box::pin(async move {
                let bytes = body.await.map_err(sanitize)?;
                if is_error(format, &bytes) {
                    return Err(invalid("provider returned an error"));
                }
                if streaming_body {
                    let mut framer = SseFramer::with_limit(MAX_STREAM_FRAME);
                    let mut sanitized = Vec::new();
                    for event in framer.push(&bytes) {
                        let event = event.map_err(|_| invalid("provider frame exceeds limit"))?;
                        if is_error(format, event.data.as_bytes()) {
                            return Err(invalid("provider returned an error"));
                        }
                        sanitized.extend_from_slice(&sse_bytes(&event));
                    }
                    return Ok(Bytes::from(sanitized));
                }
                Ok(bytes)
            });
            Ok(Response::from_parts(parts, body))
        }
    }

    fn send_multipart(
        &self,
        req: Request<MultipartForm>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        let sent = self.client.send_multipart(req);
        async move { sent.await.map_err(sanitize) }
    }

    async fn send_streaming(&self, req: Request<Bytes>) -> http_client::Result<StreamingResponse> {
        let response = self.client.send_streaming(req).await.map_err(sanitize)?;
        let (mut parts, mut stream) = response.into_parts();
        let content_type = parts.headers.get("content-type").cloned();
        parts.headers.clear();
        if let Some(value) = content_type.and_then(|value| {
            value
                .to_str()
                .ok()
                .and_then(|text| {
                    text.split(';').next().map(str::trim).filter(|mime| {
                        matches!(
                            *mime,
                            "text/event-stream" | "application/x-ndjson" | "application/json"
                        )
                    })
                })
                .and_then(|mime| mime.parse().ok())
        }) {
            parts.headers.insert("content-type", value);
        }
        let format = self.format;
        let boxed: http_client::BoxedStream = match format {
            CompletionFormat::Ollama => Box::pin(async_stream::try_stream! {
                let mut framer = NdjsonFramer::with_limit(MAX_STREAM_FRAME);
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(sanitize)?;
                    for frame in framer.push(&chunk) {
                        let frame = frame.map_err(|_| invalid("provider frame exceeds limit"))?;
                        if is_error(format, &frame) { Err(invalid("provider returned an error"))?; }
                        let mut frame = frame; frame.push(b'\n'); yield Bytes::from(frame);
                    }
                }
                if let Some(frame) = framer.finish() {
                    if is_error(format, &frame) { Err(invalid("provider returned an error"))?; }
                    yield Bytes::from(frame);
                }
            }),
            _ => Box::pin(async_stream::try_stream! {
                let mut framer = SseFramer::with_limit(MAX_STREAM_FRAME);
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(sanitize)?;
                    for event in framer.push(&chunk) {
                        let event = event.map_err(|_| invalid("provider frame exceeds limit"))?;
                        if is_error(format, event.data.as_bytes()) { Err(invalid("provider returned an error"))?; }
                        yield sse_bytes(&event);
                    }
                }
            }),
        };
        Ok(Response::from_parts(parts, boxed))
    }
}
