//! A Streamable HTTP client that puts a current OAuth access token on every request.
//!
//! The token is asked for per request, so a long-lived connection keeps working across a
//! refresh. A request the server refuses with 401 is retried once, with a refreshed token, only
//! because a 401 means the call was rejected before it ran; the retry is never a replay of a
//! call that may have executed.

use std::{collections::HashMap, future::Future, sync::Arc};

use futures::stream::BoxStream;
use http::{HeaderName, HeaderValue};
use rmcp::{
    model::ClientJsonRpcMessage,
    transport::{
        auth::AuthError,
        streamable_http_client::{
            AuthRequiredError, StreamableHttpClient, StreamableHttpError,
            StreamableHttpPostResponse,
        },
    },
};
use secrecy::{ExposeSecret, SecretString};
use sse_stream::{Error as SseError, Sse};

use super::{AccessTokens, McpErrorKind};

type Reqwest = reqwest::Client;
type Failure = StreamableHttpError<<Reqwest as StreamableHttpClient>::Error>;

#[derive(Clone)]
pub(super) struct BearerClient {
    inner: Reqwest,
    tokens: Arc<dyn AccessTokens>,
}

fn challenge() -> Failure {
    StreamableHttpError::AuthRequired(AuthRequiredError::new("Bearer".to_owned()))
}

impl BearerClient {
    pub(super) fn new(tokens: Arc<dyn AccessTokens>) -> Self {
        Self {
            inner: Reqwest::new(),
            tokens,
        }
    }

    fn unavailable(error: super::McpError) -> Failure {
        if error.kind() == McpErrorKind::Authentication {
            challenge()
        } else {
            StreamableHttpError::Auth(AuthError::TokenRefreshFailed(
                "the saved sign-in could not be refreshed".into(),
            ))
        }
    }

    async fn call<T, F, Fut>(&self, send: F) -> Result<T, Failure>
    where
        F: Fn(Option<String>) -> Fut,
        Fut: Future<Output = Result<T, Failure>>,
    {
        let token: SecretString = self
            .tokens
            .access_token()
            .await
            .map_err(Self::unavailable)?
            .ok_or_else(challenge)?;
        match send(Some(token.expose_secret().to_owned())).await {
            Err(StreamableHttpError::AuthRequired(rejected)) => {
                match self
                    .tokens
                    .refresh_rejected(&token)
                    .await
                    .map_err(Self::unavailable)?
                {
                    Some(fresh) => send(Some(fresh.expose_secret().to_owned())).await,
                    None => Err(StreamableHttpError::AuthRequired(rejected)),
                }
            }
            other => other,
        }
    }
}

impl StreamableHttpClient for BearerClient {
    type Error = <Reqwest as StreamableHttpClient>::Error;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<StreamableHttpPostResponse, Failure> {
        self.call(|token| {
            self.inner.post_message(
                uri.clone(),
                message.clone(),
                session_id.clone(),
                token,
                custom_headers.clone(),
            )
        })
        .await
    }

    async fn post_message_with_max_sse_event_size(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        max_sse_event_size: usize,
    ) -> Result<StreamableHttpPostResponse, Failure> {
        self.call(|token| {
            self.inner.post_message_with_max_sse_event_size(
                uri.clone(),
                message.clone(),
                session_id.clone(),
                token,
                custom_headers.clone(),
                max_sse_event_size,
            )
        })
        .await
    }

    async fn delete_session(
        &self,
        uri: Arc<str>,
        session_id: Arc<str>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<(), Failure> {
        self.call(|token| {
            self.inner.delete_session(
                uri.clone(),
                session_id.clone(),
                token,
                custom_headers.clone(),
            )
        })
        .await
    }

    async fn get_stream(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, Failure> {
        self.call(|token| {
            self.inner.get_stream(
                uri.clone(),
                session_id.clone(),
                last_event_id.clone(),
                token,
                custom_headers.clone(),
            )
        })
        .await
    }

    async fn get_stream_with_max_sse_event_size(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        max_sse_event_size: usize,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, Failure> {
        self.call(|token| {
            self.inner.get_stream_with_max_sse_event_size(
                uri.clone(),
                session_id.clone(),
                last_event_id.clone(),
                token,
                custom_headers.clone(),
                max_sse_event_size,
            )
        })
        .await
    }
}
