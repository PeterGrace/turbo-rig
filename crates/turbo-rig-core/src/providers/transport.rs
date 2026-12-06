use std::future::Future;

use futures::StreamExt;
use rig_core::http_client::{
    self, Bytes, HttpClientExt, LazyBody, MultipartForm, Request, Response, StreamingResponse,
};

const MAX_LISTING_BYTES: usize = 2 * 1024 * 1024;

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

fn is_error_envelope(value: &serde_json::Value) -> bool {
    value.get("error").is_some_and(|error| !error.is_null())
        || value
            .get("type")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|kind| kind == "error" || kind == "response.failed")
        || value
            .get("response")
            .and_then(|response| response.get("error"))
            .is_some_and(|error| !error.is_null())
}

/// Strip response diagnostics before Rig can expose them as completion errors.
#[derive(Clone)]
pub(super) struct CompletionTransport {
    pub client: rig_reqwest::ReqwestClient,
    pub secret: Option<rig_core::wire::Secret>,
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

fn sanitize(error: http_client::Error) -> http_client::Error {
    if let Some(status) = error.non_success_status() {
        http_client::Error::non_success_with_details(status, Default::default(), String::new())
    } else {
        invalid("provider transport failed")
    }
}

impl HttpClientExt for CompletionTransport {
    fn send(
        &self,
        req: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        let sent = self.client.send(req);
        let secret = self.secret.clone();
        async move {
            let response = sent.await.map_err(sanitize)?;
            let (parts, body) = response.into_parts();
            let body: LazyBody = Box::pin(async move {
                let bytes = body.await.map_err(sanitize)?;
                if secret.as_ref().is_some_and(|secret| {
                    bytes
                        .windows(secret.expose().len())
                        .any(|window| window == secret.expose().as_bytes())
                }) {
                    return Err(invalid("provider response contained credential"));
                }
                if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes)
                    && is_error_envelope(&value)
                {
                    return Err(invalid("provider returned an error"));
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
        let (parts, stream) = response.into_parts();
        let secret = self.secret.clone();
        let stream: http_client::BoxedStream = Box::pin(async_stream::try_stream! {
            let mut stream = stream;
            let mut pending = Vec::new();
            let mut failed = false;
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(sanitize)?;
                pending.extend_from_slice(&chunk);
                if let Some(secret) = &secret {
                    let needle = secret.expose().as_bytes();
                    if pending.windows(needle.len()).any(|window| window == needle) {
                        failed = true;
                        break;
                    }
                    let emit = pending.len().saturating_sub(needle.len().saturating_sub(1));
                    if emit > 0 {
                        yield Bytes::from(pending.drain(..emit).collect::<Vec<_>>());
                    }
                } else {
                    yield Bytes::from(std::mem::take(&mut pending));
                }
            }
            if failed {
                Err(invalid("provider response contained credential"))?;
            }
            if !pending.is_empty() { yield Bytes::from(pending); }
        });
        Ok(Response::from_parts(parts, stream))
    }
}
