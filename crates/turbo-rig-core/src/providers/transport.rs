use std::future::Future;

use futures::StreamExt;
use rig_core::http_client::{
    self, Bytes, HttpClientExt, LazyBody, MultipartForm, Request, Response, StreamingResponse,
};

const MAX_LISTING_BYTES: usize = 2 * 1024 * 1024;

/// A Rig transport that bounds successful unary listing bodies before decoding.
#[derive(Clone)]
pub(super) struct ListingTransport(pub rig_reqwest::ReqwestClient);

impl HttpClientExt for ListingTransport {
    fn send(
        &self,
        req: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        let client = self.0.clone();
        async move {
            let response = client.send_streaming(req).await?;
            let (parts, mut stream) = response.into_parts();
            let body: LazyBody = Box::pin(async move {
                let mut data = Vec::new();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk?;
                    if chunk.len() > MAX_LISTING_BYTES.saturating_sub(data.len()) {
                        return Err(http_client::Error::permanent(std::io::Error::other(
                            "listing response exceeds size limit",
                        )));
                    }
                    data.extend_from_slice(&chunk);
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
        self.0.send_multipart(req)
    }

    async fn send_streaming(&self, req: Request<Bytes>) -> http_client::Result<StreamingResponse> {
        self.0.send_streaming(req).await
    }
}
