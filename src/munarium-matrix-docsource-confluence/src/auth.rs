// SPDX-License-Identifier: Apache-2.0
use std::{fmt, path::PathBuf, sync::Arc, time::Duration};

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{TimeDelta, Utc};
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

/// A credential supplied by the operator via environment or a mounted file.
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
        checked_secret(value.trim_end_matches(['\r', '\n']))?;
        Ok(value.trim_end_matches(['\r', '\n']).to_owned())
    }
}

fn checked_secret(value: &str) -> Result<()> {
    if value.is_empty() || value.len() > 16 * 1024 || value.chars().any(char::is_control) {
        return Err(DocError::Denied);
    }
    Ok(())
}

/// An operator-provided, durable secret store for Atlassian's rotating token.
/// Use a dedicated grant per connector and serialize refreshes across replicas.
#[async_trait]
pub trait OAuthRefreshStore: Send + Sync {
    async fn load(&self) -> Result<String>;
    /// Persist `replacement` durably before returning success.
    async fn replace(&self, replacement: &str) -> Result<()>;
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
    access_token: String,
    refresh_token: String,
    expires_in: i64,
    scope: String,
}

#[derive(Deserialize)]
struct Resource {
    id: uuid::Uuid,
    scopes: Vec<String>,
}

#[async_trait]
impl TokenProvider for OAuth {
    async fn refresh(&self) -> Result<AccessToken> {
        let refresh_token = self.refresh_tokens.load().await?;
        checked_secret(&refresh_token)?;
        let request =
            self.http
                .request(Method::POST, self.endpoint.clone())
                .json(&RefreshRequest {
                    grant_type: "refresh_token",
                    client_id: &self.client_id,
                    client_secret: &self.client_secret.resolve()?,
                    refresh_token: &refresh_token,
                });
        let response = self
            .http
            .send_without_token(request, TIMEOUT)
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
        let response: RefreshResponse = response.json(64 * 1024).await?;
        checked_secret(&response.refresh_token)?;
        self.refresh_tokens.replace(&response.refresh_token).await?;
        let granted: Vec<_> = response.scope.split_ascii_whitespace().collect();
        if !SCOPES.iter().all(|scope| granted.contains(scope))
            || !granted.iter().all(|scope| read_only(scope))
        {
            return Err(DocError::Denied);
        }
        let expiry = TimeDelta::try_seconds(response.expires_in.saturating_sub(30).max(1))
            .and_then(|duration| Utc::now().checked_add_signed(duration))
            .ok_or(DocError::Denied)?;
        if response.expires_in <= 0 {
            return Err(DocError::Denied);
        }
        let access = AccessToken::new(&response.access_token, expiry)?;
        let bearer = HeaderValue::from_str(&format!("Bearer {}", response.access_token))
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
        Ok(access)
    }
}
