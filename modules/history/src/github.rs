use base64::{Engine, engine::general_purpose::STANDARD};
use cell_sdk::{
    Method, Response,
    http::{self, OutboundRequest, OutboundResponse},
};
use serde::de::DeserializeOwned;

use crate::{CONFIG, Error, Result, UPSTREAM};

/// Only the production adapter touches the network. Tests can inspect each request.
pub trait Transport {
    fn send(&self, request: OutboundRequest) -> impl Future<Output = Result<OutboundResponse>>;
    fn pack(&self, request: OutboundRequest) -> impl Future<Output = Result<Response>>;
}

pub struct Cell;

impl Transport for Cell {
    async fn send(&self, request: OutboundRequest) -> Result<OutboundResponse> {
        http::send(request).await.map_err(|_| UPSTREAM)
    }

    async fn pack(&self, request: OutboundRequest) -> Result<Response> {
        let result = http::send_stream(request).await.map_err(|_| UPSTREAM)?;
        if result.status() != 200
            || result.headers().get("content-type") != Some("application/x-git-upload-pack-result")
        {
            return Err(UPSTREAM);
        }
        Ok(result.forward(&["content-type", "content-length"]))
    }
}

pub struct Repository<T> {
    pub(crate) name: String,
    pub(crate) branch: String,
    pub(crate) token: String,
    pub(crate) workspace: String,
    pub(crate) member: String,
    pub(crate) transport: T,
}

fn component(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && !s.ends_with('.')
        && !s.to_ascii_lowercase().ends_with(".lock")
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

impl<T: Transport> Repository<T> {
    /// # Errors
    /// Reject deployment settings that can alter the upstream host, path or headers.
    pub fn new(
        name: String,
        branch: String,
        token: String,
        workspace: String,
        member: String,
        transport: T,
    ) -> Result<Self> {
        if name.split('/').count() != 2
            || !name.split('/').all(component)
            || !branch.split('/').all(component)
            || branch.starts_with('-')
            || !component(&member)
            || !component(&workspace)
            || token.is_empty()
            || !token.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(CONFIG);
        }
        Ok(Self {
            name,
            branch,
            token,
            workspace,
            member,
            transport,
        })
    }

    #[must_use]
    pub fn branch(&self) -> &str {
        &self.branch
    }

    #[must_use]
    pub fn member(&self) -> &str {
        &self.member
    }

    pub(crate) fn pack_request(&self) -> OutboundRequest {
        let basic = STANDARD.encode(format!("x-access-token:{}", self.token));
        OutboundRequest::post(format!(
            "https://github.com/{}.git/git-upload-pack",
            self.name
        ))
        .header("authorization", format!("Basic {basic}").into_bytes())
        .header("git-protocol", "version=2")
        .header("user-agent", "Team-Harness")
        .header("content-type", "application/x-git-upload-pack-request")
        .header("accept", "application/x-git-upload-pack-result")
        .timeout_ms(10_000)
    }

    /// Operate on a relative GitHub repository endpoint built by a business module.
    /// # Errors
    /// Reject redirects, error responses and malformed or undocumented payloads.
    pub async fn api<R: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Vec<u8>,
    ) -> Result<R> {
        self.api_with_timeout(method, path, body, 8000).await
    }

    /// Apply a caller's remaining budget to a repository request.
    /// # Errors
    /// Reject exhausted budgets and unverifiable upstream responses.
    pub async fn api_with_timeout<R: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Vec<u8>,
        timeout_ms: u64,
    ) -> Result<R> {
        if timeout_ms == 0 {
            return Err(UPSTREAM);
        }
        let request = OutboundRequest::new(
            method,
            format!("https://api.github.com/repos/{}/{path}", self.name),
        )
        .header(
            "authorization",
            format!("Bearer {}", self.token).into_bytes(),
        )
        .header("user-agent", "Team-Harness")
        .header("accept", "application/vnd.github+json")
        .header("content-type", "application/json")
        .timeout_ms(timeout_ms.min(8000))
        .body(body);
        let response = self.transport.send(request).await?;
        match response.status() {
            200 | 201 => response.json().map_err(|_| UPSTREAM),
            429 => Err(Error::new(
                429,
                "upstream_rate_limit",
                "The upstream request limit was reached.",
            )),
            _ => Err(UPSTREAM),
        }
    }
}
