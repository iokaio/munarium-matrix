// SPDX-License-Identifier: Apache-2.0
//! Bounded HTTP reads. Redirects are explicit so a connector can validate a
//! download locator and follow it without forwarding the source credential.

use std::{
    fmt,
    net::IpAddr,
    sync::Arc,
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, RETRY_AFTER},
    Method, Request, RequestBuilder, StatusCode, Url,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use tokio::{sync::Mutex, time::Instant};

use crate::{DocError, Result};

#[derive(Debug, Clone)]
pub struct EgressPolicy {
    allow_hosts: Vec<String>,
}

impl EgressPolicy {
    pub fn new(allow_hosts: Vec<String>) -> Self {
        Self { allow_hosts }
    }

    pub fn check(&self, url: &Url) -> Result<()> {
        let host = url.host_str().ok_or(DocError::OutOfScope)?;
        let loopback = host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
        if !url.username().is_empty()
            || url.password().is_some()
            || !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
            || !self.allow_hosts.iter().any(|allowed| {
                allowed
                    .trim_matches(['[', ']'])
                    .eq_ignore_ascii_case(host.trim_matches(['[', ']']))
            })
        {
            return Err(DocError::OutOfScope);
        }
        Ok(())
    }
}

/// OAuth access material. Debug and HTTP header debug both redact it.
#[derive(Clone)]
pub struct AccessToken {
    bearer: HeaderValue,
    expires_at: DateTime<Utc>,
}

impl AccessToken {
    pub fn new(value: &str, expires_at: DateTime<Utc>) -> Result<Self> {
        if value.is_empty() || value.bytes().any(|byte| byte.is_ascii_whitespace()) {
            return Err(DocError::Invalid);
        }
        let mut bearer: HeaderValue = format!("Bearer {value}")
            .parse()
            .map_err(|_| DocError::Invalid)?;
        bearer.set_sensitive(true);
        Ok(Self { bearer, expires_at })
    }
}

impl fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccessToken([redacted])")
    }
}

/// Supply a newly obtained access token when called. Use a separate,
/// unauthenticated HttpClient with the asset's egress rules for token HTTP.
#[async_trait]
pub trait TokenProvider: Send + Sync {
    async fn refresh(&self) -> Result<AccessToken>;
}

#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    pub max_retries: u8,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            initial_backoff: Duration::from_millis(250),
            max_backoff: Duration::from_secs(10),
        }
    }
}

impl RetryPolicy {
    fn backoff(self, attempt: u8) -> Duration {
        self.initial_backoff
            .saturating_mul(1_u32 << attempt.min(31))
            .min(self.max_backoff)
    }
}

struct Auth {
    origin: reqwest::Url,
    provider: Arc<dyn TokenProvider>,
    cached: Mutex<Option<(u64, AccessToken)>>,
}

impl Auth {
    async fn token(&self, rejected: Option<u64>) -> Result<(u64, AccessToken)> {
        let mut slot = self.cached.lock().await;
        let generation = match slot.as_ref() {
            Some((generation, token))
                if Some(*generation) != rejected && token.expires_at > Utc::now() =>
            {
                return Ok((*generation, token.clone()));
            }
            Some((generation, _)) => generation.wrapping_add(1),
            None => 0,
        };
        let token = self.provider.refresh().await?;
        if token.expires_at <= Utc::now() {
            return Err(DocError::Denied);
        }
        *slot = Some((generation, token.clone()));
        Ok((generation, token))
    }
}

#[derive(Clone)]
pub struct HttpClient {
    client: reqwest::Client,
    egress: EgressPolicy,
    retry: RetryPolicy,
    auth: Option<Arc<Auth>>,
}

/// A request whose debug output omits URLs, headers and bodies. URLs may
/// contain signed download locators or vendor cursor tokens.
pub struct HttpRequest {
    builder: RequestBuilder,
    read_only: bool,
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequest").finish_non_exhaustive()
    }
}

impl HttpRequest {
    /// Mark a vendor-documented read endpoint that uses POST, such as a
    /// document listing. Only enable replaying requests with no writes.
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    pub fn header(mut self, name: HeaderName, mut value: HeaderValue) -> Self {
        value.set_sensitive(true);
        self.builder = self.builder.header(name, value);
        self
    }

    pub fn query(mut self, query: &impl Serialize) -> Self {
        self.builder = self.builder.query(query);
        self
    }

    pub fn json(mut self, body: &impl Serialize) -> Self {
        self.builder = self.builder.json(body);
        self
    }

    pub fn form(mut self, body: &impl Serialize) -> Self {
        self.builder = self.builder.form(body);
        self
    }
}

impl fmt::Debug for HttpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpClient").finish_non_exhaustive()
    }
}

impl HttpClient {
    pub fn new(egress: EgressPolicy, retry: RetryPolicy) -> Result<Self> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .referer(false)
            .no_proxy()
            .build()
            .map_err(|_| DocError::Invalid)?;
        Ok(Self {
            client,
            egress,
            retry,
            auth: None,
        })
    }

    pub fn with_token_provider(
        mut self,
        origin: Url,
        provider: Arc<dyn TokenProvider>,
    ) -> Result<Self> {
        self.egress.check(&origin)?;
        self.auth = Some(Arc::new(Auth {
            origin,
            provider,
            cached: Mutex::new(None),
        }));
        Ok(self)
    }

    pub fn request(&self, method: Method, url: Url) -> HttpRequest {
        let read_only = matches!(method, Method::GET | Method::HEAD);
        HttpRequest {
            builder: self.client.request(method, url),
            read_only,
        }
    }

    /// Read with the cached bearer if configured. The bearer is bound to
    /// the configured origin, including its port. A 401 can refresh once.
    pub async fn send(&self, request: HttpRequest, timeout: Duration) -> Result<HttpResponse> {
        self.send_inner(request, timeout, self.auth.as_deref())
            .await
    }

    /// Follow a vendor download locator or call an auth endpoint with no
    /// implicit bearer. Each request still checks egress.
    pub async fn send_without_token(
        &self,
        request: HttpRequest,
        timeout: Duration,
    ) -> Result<HttpResponse> {
        self.send_inner(request, timeout, None).await
    }

    async fn send_inner(
        &self,
        request: HttpRequest,
        timeout: Duration,
        auth: Option<&Auth>,
    ) -> Result<HttpResponse> {
        let HttpRequest { builder, read_only } = request;
        let mut request = builder.build().map_err(|_| DocError::Invalid)?;
        self.egress.check(request.url())?;
        if auth.is_some_and(|a| a.origin.origin() != request.url().origin()) {
            return Err(DocError::OutOfScope);
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(DocError::Invalid)?;
        if let Some(value) = request.headers_mut().get_mut(AUTHORIZATION) {
            value.set_sensitive(true);
        }
        tokio::time::timeout_at(deadline, self.attempt(&request, deadline, auth, read_only))
            .await
            .map_err(|_| DocError::Unavailable)?
    }

    async fn attempt(
        &self,
        request: &Request,
        deadline: Instant,
        auth: Option<&Auth>,
        read_only: bool,
    ) -> Result<HttpResponse> {
        let mut token = match auth {
            Some(auth) => Some(auth.token(None).await?),
            None => None,
        };
        let mut refreshed = false;
        let mut retries = 0;
        loop {
            if let (Some(auth), Some((_, cached))) = (auth, &token) {
                if cached.expires_at <= Utc::now() {
                    token = Some(auth.token(None).await?);
                }
            }
            let mut request = request.try_clone().ok_or(DocError::Invalid)?;
            if let Some((_, token)) = &token {
                request
                    .headers_mut()
                    .insert(AUTHORIZATION, token.bearer.clone());
            }
            *request.timeout_mut() = Some(deadline.saturating_duration_since(Instant::now()));
            let backoff = self.retry.backoff(retries);
            let (error, delay) = match self.client.execute(request).await {
                Ok(mut response) => match response.status() {
                    status if status.is_success() || status.is_redirection() => {
                        // A signed Location or vendor-specific cursor header
                        // remains available to callers but redacted in Debug.
                        for (_, value) in response.headers_mut() {
                            value.set_sensitive(true);
                        }
                        return Ok(HttpResponse(response));
                    }
                    StatusCode::UNAUTHORIZED => match (auth, &token, refreshed) {
                        (Some(auth), Some((generation, _)), false) => {
                            token = Some(auth.token(Some(*generation)).await?);
                            refreshed = true;
                            continue;
                        }
                        _ => return Err(DocError::Denied),
                    },
                    StatusCode::FORBIDDEN => return Err(DocError::Denied),
                    StatusCode::PRECONDITION_FAILED => return Err(DocError::VersionChanged),
                    StatusCode::PAYLOAD_TOO_LARGE => return Err(DocError::TooLarge),
                    StatusCode::UNSUPPORTED_MEDIA_TYPE => return Err(DocError::UnsupportedMedia),
                    status @ (StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE) => {
                        let retry_after = parse_retry_after(response.headers()).unwrap_or(backoff);
                        let error = if status == StatusCode::TOO_MANY_REQUESTS
                            || response.headers().contains_key(RETRY_AFTER)
                        {
                            DocError::Throttled { retry_after }
                        } else {
                            DocError::Unavailable
                        };
                        (error, retry_after)
                    }
                    status if status.is_server_error() => (DocError::Unavailable, backoff),
                    _ => return Err(DocError::Invalid),
                },
                Err(_) => (DocError::Unavailable, backoff),
            };
            if !read_only
                || retries == self.retry.max_retries
                || delay > self.retry.max_backoff
                || delay >= deadline.saturating_duration_since(Instant::now())
            {
                return Err(error);
            }
            tokio::time::sleep(delay).await;
            retries += 1;
        }
    }
}

fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse() {
        return Some(Duration::from_secs(seconds));
    }
    let at = httpdate::parse_http_date(value).ok()?;
    Some(at.duration_since(SystemTime::now()).unwrap_or_default())
}

pub struct HttpResponse(reqwest::Response);

impl fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status())
            .finish_non_exhaustive()
    }
}

impl HttpResponse {
    pub fn status(&self) -> StatusCode {
        self.0.status()
    }

    pub fn headers(&self) -> &HeaderMap {
        self.0.headers()
    }

    pub async fn bytes(mut self, max_bytes: u64) -> Result<Vec<u8>> {
        if self.0.content_length().is_some_and(|size| size > max_bytes) {
            return Err(DocError::TooLarge);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = self.0.chunk().await.map_err(|_| DocError::Unavailable)? {
            if (bytes.len() as u64).saturating_add(chunk.len() as u64) > max_bytes {
                return Err(DocError::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    pub async fn json<T: DeserializeOwned>(self, max_bytes: u64) -> Result<T> {
        serde_json::from_slice(&self.bytes(max_bytes).await?).map_err(|_| DocError::Invalid)
    }
}

/// Resolve a vendor-supplied next URL on the same API origin. Send it with
/// HttpClient to apply the configured egress check as well.
pub fn next_url(current: &Url, link: &str) -> Result<Url> {
    let next = current.join(link).map_err(|_| DocError::Invalid)?;
    if next.origin() != current.origin() {
        return Err(DocError::OutOfScope);
    }
    if &next == current {
        return Err(DocError::Invalid);
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{FakeHttp, ScriptedResponse};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const TIMEOUT: Duration = Duration::from_secs(10);
    const MARKER: &str = "fictional-redaction-marker";

    fn client() -> HttpClient {
        HttpClient::new(
            EgressPolicy::new(vec!["127.0.0.1".into()]),
            RetryPolicy::default(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn honors_retry_after_and_preserves_delays_over_the_budget() {
        let mut first = ScriptedResponse::new(StatusCode::TOO_MANY_REQUESTS, MARKER);
        first
            .headers
            .insert(RETRY_AFTER, HeaderValue::from_static("1"));
        let mut last = ScriptedResponse::new(StatusCode::SERVICE_UNAVAILABLE, MARKER);
        last.headers
            .insert(RETRY_AFTER, HeaderValue::from_static("60"));
        let fake =
            FakeHttp::start([first, ScriptedResponse::json(serde_json::json!({})), last]).await;
        let client = client();
        assert!(client
            .send(client.request(Method::GET, fake.base_url.clone()), TIMEOUT)
            .await
            .unwrap()
            .status()
            .is_success());
        let requests = fake.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests[1].received_at - requests[0].received_at >= Duration::from_secs(1));
        assert_eq!(
            client
                .send(client.request(Method::GET, fake.base_url.clone()), TIMEOUT)
                .await
                .unwrap_err(),
            DocError::Throttled {
                retry_after: Duration::from_secs(60)
            }
        );
        assert_eq!(fake.requests().len(), 3);
    }

    struct Provider(AtomicUsize);

    #[async_trait]
    impl TokenProvider for Provider {
        async fn refresh(&self) -> Result<AccessToken> {
            let next = self.0.fetch_add(1, Ordering::SeqCst);
            AccessToken::new(
                &format!("{MARKER}-{next}"),
                Utc::now() + chrono::TimeDelta::hours(1),
            )
        }
    }

    #[tokio::test]
    async fn expiry_and_one_401_refresh_leave_the_second_401_denied() {
        let fake = FakeHttp::start([
            ScriptedResponse::new(StatusCode::OK, ""),
            ScriptedResponse::new(StatusCode::UNAUTHORIZED, MARKER),
            ScriptedResponse::new(StatusCode::UNAUTHORIZED, MARKER),
        ])
        .await;
        let provider = Arc::new(Provider(AtomicUsize::new(0)));
        let client = client()
            .with_token_provider(fake.base_url.clone(), provider.clone())
            .unwrap();
        let auth = client.auth.as_ref().unwrap();
        *auth.cached.lock().await = Some((0, AccessToken::new(MARKER, Utc::now()).unwrap()));
        let url = fake.base_url.join(&format!("?cursor={MARKER}")).unwrap();
        client
            .send(client.request(Method::GET, url.clone()), TIMEOUT)
            .await
            .unwrap();
        let error = client
            .send(client.request(Method::GET, url), TIMEOUT)
            .await
            .unwrap_err();
        assert_eq!(error, DocError::Denied);
        let requests = fake.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(provider.0.load(Ordering::SeqCst), 2);
        assert_eq!(
            requests[0].headers[AUTHORIZATION],
            format!("Bearer {MARKER}-0")
        );
        assert_eq!(
            requests[1].headers[AUTHORIZATION],
            requests[0].headers[AUTHORIZATION]
        );
        assert_eq!(
            requests[2].headers[AUTHORIZATION],
            format!("Bearer {MARKER}-1")
        );
        let token = &auth.cached.lock().await.as_ref().unwrap().1.clone();
        assert!(!format!("{client:?} {token:?} {requests:?} {error:?} {error}").contains(MARKER));
    }

    #[tokio::test]
    async fn rejects_unlisted_hosts_and_does_not_forward_a_redirect() {
        let mut redirect = ScriptedResponse::new(StatusCode::FOUND, "");
        redirect.headers.insert(
            "location",
            HeaderValue::from_static("https://example.com/secret"),
        );
        let fake = FakeHttp::start([redirect]).await;
        let client = client();
        let response = client
            .send(client.request(Method::GET, fake.base_url.clone()), TIMEOUT)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FOUND);
        let next = response.headers()["location"].to_str().unwrap();
        assert_eq!(next_url(&fake.base_url, next), Err(DocError::OutOfScope));
        assert_eq!(
            client
                .send_without_token(client.request(Method::GET, next.parse().unwrap()), TIMEOUT)
                .await
                .unwrap_err(),
            DocError::OutOfScope
        );
        assert_eq!(fake.requests().len(), 1);
    }

    #[tokio::test]
    async fn enforces_stream_limit_and_surfaces_precondition_failure() {
        use axum::body::{Body, Bytes};
        let chunks = tokio_stream::iter([
            Ok::<_, std::io::Error>(Bytes::from_static(b"ov")),
            Ok(Bytes::from_static(b"er")),
        ]);
        let fake = FakeHttp::start([
            ScriptedResponse::new(StatusCode::OK, Body::from_stream(chunks)),
            ScriptedResponse::new(StatusCode::PRECONDITION_FAILED, MARKER),
        ])
        .await;
        let client = client();
        let response = client
            .send(client.request(Method::GET, fake.base_url.clone()), TIMEOUT)
            .await
            .unwrap();
        assert!(!response.headers().contains_key("content-length"));
        assert_eq!(response.bytes(3).await, Err(DocError::TooLarge));
        assert_eq!(
            client
                .send(client.request(Method::GET, fake.base_url.clone()), TIMEOUT)
                .await
                .unwrap_err(),
            DocError::VersionChanged
        );
        assert_eq!(fake.requests().len(), 2);
    }

    #[test]
    fn reads_retry_after_http_dates() {
        let mut headers = HeaderMap::new();
        let date = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(10));
        headers.insert(RETRY_AFTER, date.parse().unwrap());
        let delay = parse_retry_after(&headers).unwrap();
        assert!(delay > Duration::from_secs(8) && delay <= Duration::from_secs(10));
    }
}
