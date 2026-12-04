// SPDX-License-Identifier: Apache-2.0
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{TimeDelta, Utc};
use munarium_matrix_docsource::{
    http::{AccessToken, EgressPolicy, HttpClient, TokenProvider},
    DocError, Result,
};
use reqwest::{
    header::{HeaderValue, AUTHORIZATION},
    Method, StatusCode, Url,
};
use serde::Deserialize;

use crate::{BoxConfig, BoxSubject, SecretResolver};

pub(crate) struct Credentials {
    pub(crate) http: HttpClient,
    pub(crate) egress: EgressPolicy,
    pub(crate) base: Url,
    pub(crate) config: BoxConfig,
    pub(crate) resolve: Arc<SecretResolver>,
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
    expires_in: i64,
    token_type: String,
    // Box can return resource scopes for a restricted token. Refuse unexpected
    // scopes if present. An empty list does not attest to the app's scopes.
    #[serde(default)]
    restricted_to: Vec<ResourceScope>,
}

#[derive(Deserialize)]
struct ResourceScope {
    scope: String,
}

#[derive(Deserialize)]
pub(crate) struct Identity {
    id: String,
    enterprise: Option<Enterprise>,
}

#[derive(Deserialize)]
struct Enterprise {
    id: String,
}

impl Identity {
    pub(crate) fn verify(&self, config: &BoxConfig) -> Result<()> {
        if self.id != config.user_id
            || self.enterprise.as_ref().map(|e| e.id.as_str()) != Some(&config.enterprise_id)
        {
            return Err(DocError::OutOfScope);
        }
        Ok(())
    }
}

#[async_trait]
impl TokenProvider for Credentials {
    async fn refresh(&self) -> Result<AccessToken> {
        let endpoint = self
            .base
            .join("oauth2/token")
            .map_err(|_| DocError::Invalid)?;
        self.egress.check(&endpoint)?;
        let resolve = self.resolve.clone();
        let reference = self.config.client_secret_ref.clone();
        let secret = tokio::task::spawn_blocking(move || resolve(&reference))
            .await
            .map_err(|_| DocError::Unavailable)??;
        if secret.trim().is_empty() {
            return Err(DocError::Denied);
        }
        let (subject_type, subject_id) = match self.config.subject {
            BoxSubject::ServiceAccount => ("enterprise", self.config.enterprise_id.as_str()),
            BoxSubject::ManagedUser => ("user", self.config.user_id.as_str()),
        };
        let timeout = Duration::from_secs(30);
        let request = self.http.request(Method::POST, endpoint).form(&[
            ("grant_type", "client_credentials"),
            ("client_id", &self.config.client_id),
            ("client_secret", &secret),
            ("box_subject_type", subject_type),
            ("box_subject_id", subject_id),
        ]);
        let response = self
            .http
            .send_without_token(request, timeout)
            .await
            .map_err(|error| {
                // Box's OAuth failures can be HTTP 400 with an OAuth error body.
                if error == DocError::Invalid {
                    DocError::Denied
                } else {
                    error
                }
            })?;
        if response.status() != StatusCode::OK {
            return Err(DocError::Denied);
        }
        let token: Token = response.json(64 * 1024).await?;
        if !token.token_type.eq_ignore_ascii_case("bearer")
            || token.restricted_to.iter().any(|grant| {
                !matches!(
                    grant.scope.as_str(),
                    "root_readonly" | "item_download" | "item_preview"
                )
            })
        {
            return Err(DocError::Denied);
        }
        let lifetime = TimeDelta::try_seconds(token.expires_in).ok_or(DocError::Invalid)?;
        let expires_at = Utc::now()
            .checked_add_signed(lifetime)
            .ok_or(DocError::Invalid)?;
        let access = AccessToken::new(&token.access_token, expires_at)?;

        // Perform this check for every newly issued bearer, including after a
        // 401. The shared client will never cache a token for a different user.
        let header = HeaderValue::from_str(&format!("Bearer {}", token.access_token))
            .map_err(|_| DocError::Invalid)?;
        let who = self
            .http
            .request(
                Method::GET,
                self.base
                    .join("2.0/users/me")
                    .map_err(|_| DocError::Invalid)?,
            )
            .query(&[("fields", "id,enterprise")])
            .header(AUTHORIZATION, header);
        let response = self.http.send_without_token(who, timeout).await?;
        if response.status() != StatusCode::OK {
            return Err(DocError::Denied);
        }
        response
            .json::<Identity>(64 * 1024)
            .await?
            .verify(&self.config)?;
        Ok(access)
    }
}
