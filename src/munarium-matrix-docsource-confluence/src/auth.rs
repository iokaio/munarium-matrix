// SPDX-License-Identifier: Apache-2.0
use std::{fmt, future::Future, path::PathBuf, pin::Pin, sync::Arc, time::Duration};

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, TimeDelta, Utc};
use munarium_matrix_docsource::{
    http::{AccessToken, HttpClient, TokenProvider},
    DocError, Result,
};
use reqwest::{
    header::{HeaderValue, ACCEPT, AUTHORIZATION},
    Method, Url,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

pub(crate) const TIMEOUT: Duration = Duration::from_secs(30);
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_REFRESH_TOKEN_BYTES: usize = 16 * 1024;
pub(crate) const SCOPES: &[&str] = &[
    "read:space:confluence",
    "read:page:confluence",
    "read:attachment:confluence",
    "read:content-details:confluence",
    "read:content.metadata:confluence",
];

fn read_only(scope: &str) -> bool {
    scope == "offline_access"
        || ["read:", "readonly:", "search:"].iter().any(|prefix| {
            scope
                .strip_prefix(prefix)
                .is_some_and(|name| !name.is_empty())
        })
}

fn granted_scopes(scope: &str) -> Result<Vec<&str>> {
    let granted: Vec<_> = scope.split_ascii_whitespace().collect();
    if !SCOPES.iter().all(|scope| granted.contains(scope))
        || !granted.iter().all(|scope| read_only(scope))
    {
        return Err(DocError::Denied);
    }
    Ok(granted)
}

/// A credential supplied by the operator via environment or a mounted file.
#[derive(Clone)]
pub enum SecretRef {
    Env(String),
    File(PathBuf),
}

impl fmt::Debug for SecretRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretRef([redacted])")
    }
}

impl SecretRef {
    pub fn resolve(&self) -> Result<String> {
        let value = match self {
            Self::Env(name) => std::env::var(name).map_err(|_| DocError::Denied)?,
            Self::File(path) => std::fs::read_to_string(path).map_err(|_| DocError::Denied)?,
        };
        check_refresh_token(value.trim_end_matches(['\r', '\n']))?;
        Ok(value.trim_end_matches(['\r', '\n']).to_owned())
    }
}

pub fn check_refresh_token(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > MAX_REFRESH_TOKEN_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(DocError::Denied);
    }
    Ok(())
}

/// An access token and the response metadata needed for independent scope checks.
#[derive(Clone, Serialize, Deserialize)]
pub struct OAuthAccess {
    pub token: String,
    pub scope: String,
    pub expires_at: DateTime<Utc>,
}

impl OAuthAccess {
    pub fn reusable(&self) -> bool {
        self.expires_at > Utc::now()
    }
}

pub struct OAuthSession {
    pub generation: i64,
    pub access: OAuthAccess,
}

pub struct OAuthRotation {
    pub refresh_token: String,
    /// A successful exchange can rotate the refresh token even if its access
    /// token is unusable. Persist the rotation in either case.
    pub access: Option<OAuthAccess>,
}

pub type RefreshExchange =
    Box<dyn FnOnce(String) -> Pin<Box<dyn Future<Output = Result<OAuthRotation>> + Send>> + Send>;

/// Serialize exchanges for one grant, including across replicas. A reusable
/// committed access token may satisfy the request without another exchange.
#[async_trait]
pub trait OAuthRefreshStore: Send + Sync {
    async fn refresh(
        &self,
        rejected_generation: Option<i64>,
        exchange: RefreshExchange,
    ) -> Result<OAuthSession>;
}

pub enum Authentication {
    ApiToken {
        email: SecretRef,
        token: SecretRef,
    },
    OAuth {
        client_id: String,
        client_secret: SecretRef,
        refresh_tokens: Arc<dyn OAuthRefreshStore>,
    },
}

impl fmt::Debug for Authentication {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Authentication([redacted])")
    }
}

pub(crate) fn basic(email: &SecretRef, token: &SecretRef) -> Result<HeaderValue> {
    let email = email.resolve()?;
    if email.contains(':') {
        return Err(DocError::Denied);
    }
    let token = token.resolve()?;
    let mut header = HeaderValue::from_str(&format!(
        "Basic {}",
        STANDARD.encode(format!("{email}:{token}"))
    ))
    .map_err(|_| DocError::Denied)?;
    header.set_sensitive(true);
    Ok(header)
}

pub(crate) struct OAuth {
    pub(crate) http: HttpClient,
    pub(crate) endpoint: Url,
    pub(crate) resources_endpoint: Url,
    pub(crate) cloud_id: uuid::Uuid,
    pub(crate) client_id: String,
    pub(crate) client_secret: SecretRef,
    pub(crate) refresh_tokens: Arc<dyn OAuthRefreshStore>,
    pub(crate) verified_scopes: Mutex<Vec<String>>,
    pub(crate) last_generation: Mutex<Option<i64>>,
}

#[derive(Serialize)]
struct RefreshRequest<'a> {
    grant_type: &'static str,
    client_id: &'a str,
    client_secret: &'a str,
    refresh_token: &'a str,
}

#[derive(Deserialize)]
struct RefreshResponse {
    refresh_token: String,
    access_token: Option<String>,
    expires_in: Option<i64>,
    scope: Option<String>,
}

#[derive(Deserialize)]
struct Resource {
    id: uuid::Uuid,
    scopes: Vec<String>,
}

#[async_trait]
impl TokenProvider for OAuth {
    async fn refresh(&self) -> Result<AccessToken> {
        let mut last_generation = self.last_generation.lock().await;
        let http = self.http.clone();
        let endpoint = self.endpoint.clone();
        let client_id = self.client_id.clone();
        let client_secret = self.client_secret.clone();
        let session = self
            .refresh_tokens
            .refresh(
                *last_generation,
                Box::new(move |token| {
                    Box::pin(exchange(http, endpoint, client_id, client_secret, token))
                }),
            )
            .await?;
        let response = session.access;
        let granted = granted_scopes(&response.scope)?;
        let access = AccessToken::new(&response.token, response.expires_at)?;
        let bearer = HeaderValue::from_str(&format!("Bearer {}", response.token))
            .map_err(|_| DocError::Denied)?;
        let request = self
            .http
            .request(Method::GET, self.resources_endpoint.clone())
            .header(ACCEPT, HeaderValue::from_static("application/json"))
            .header(AUTHORIZATION, bearer);
        let resources = self.http.send_without_token(request, TIMEOUT).await?;
        if resources.status() != reqwest::StatusCode::OK {
            return Err(DocError::Denied);
        }
        let resources: Vec<Resource> = resources.json(1024 * 1024).await?;
        let resource = resources
            .iter()
            .find(|resource| {
                resource.id == self.cloud_id
                    && SCOPES
                        .iter()
                        .all(|scope| resource.scopes.iter().any(|granted| granted == scope))
            })
            .ok_or(DocError::OutOfScope)?;
        if !resource.scopes.iter().all(|scope| read_only(scope)) {
            return Err(DocError::Denied);
        }
        let mut verified: Vec<_> = resource
            .scopes
            .iter()
            .filter(|scope| granted.contains(&scope.as_str()))
            .cloned()
            .collect();
        verified.sort_unstable();
        verified.dedup();
        *self.verified_scopes.lock().await = verified;
        *last_generation = Some(session.generation);
        Ok(access)
    }
}

async fn exchange(
    http: HttpClient,
    endpoint: Url,
    client_id: String,
    client_secret: SecretRef,
    refresh_token: String,
) -> Result<OAuthRotation> {
    check_refresh_token(&refresh_token)?;
    let request = http.request(Method::POST, endpoint).json(&RefreshRequest {
        grant_type: "refresh_token",
        client_id: &client_id,
        client_secret: &client_secret.resolve()?,
        refresh_token: &refresh_token,
    });
    let response = http
        .send_without_token(request, EXCHANGE_TIMEOUT)
        .await
        .map_err(|error| {
            if error == DocError::Invalid {
                DocError::Denied
            } else {
                error
            }
        })?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(DocError::Denied);
    }
    let response: RefreshResponse = response
        .json(64 * 1024)
        .await
        .map_err(|_| DocError::OAuthRebootstrapRequired)?;
    check_refresh_token(&response.refresh_token).map_err(|_| DocError::OAuthRebootstrapRequired)?;
    let access = usable_access(response.access_token, response.scope, response.expires_in);
    Ok(OAuthRotation {
        refresh_token: response.refresh_token,
        access,
    })
}

fn usable_access(
    token: Option<String>,
    scope: Option<String>,
    expires_in: Option<i64>,
) -> Option<OAuthAccess> {
    let token = token?;
    let scope = scope?;
    let expires_in = expires_in.filter(|seconds| *seconds > 0)?;
    let safe_lifetime = expires_in.saturating_sub(30).max(1);
    let expires_at = Utc::now().checked_add_signed(TimeDelta::try_seconds(safe_lifetime)?)?;
    check_refresh_token(&token).ok()?;
    if scope.len() > MAX_REFRESH_TOKEN_BYTES
        || scope
            .chars()
            .any(|character| character.is_control() && !character.is_ascii_whitespace())
    {
        return None;
    }
    granted_scopes(&scope).ok()?;
    AccessToken::new(&token, expires_at).ok()?;
    Some(OAuthAccess {
        token,
        scope,
        expires_at,
    })
}
