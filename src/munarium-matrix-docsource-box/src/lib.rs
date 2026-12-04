// SPDX-License-Identifier: Apache-2.0
//! Box Platform API v2.0 document source.

#![forbid(unsafe_code)]

mod acl;
mod auth;
mod scan;

use std::{collections::BTreeSet, fmt, sync::Arc, time::Duration};

use async_trait::async_trait;
use munarium_matrix_docsource::{
    http::{EgressPolicy, HttpClient, HttpResponse, RetryPolicy},
    AclSupport, ChangeDetection, ChangePage, Cursor, DocCapabilities, DocError, DocLimits,
    DocPosture, DocumentRef, DocumentSource, FetchedDocument, Result,
};
use reqwest::{
    header::{LOCATION, RETRY_AFTER},
    Method, StatusCode, Url,
};
use serde::{de::DeserializeOwned, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use auth::{Credentials, Identity};

const VERSION: &str = "box@0.1.0";
const METADATA_LIMIT: u64 = 4 * 1024 * 1024;
const BOX_BINARY: &str = "application/octet-stream";
const API_ORIGIN: &str = "https://api.box.com/";

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
pub enum BoxSubject {
    ServiceAccount,
    ManagedUser,
}

#[derive(Clone)]
pub struct BoxConfig {
    pub client_id: String,
    /// A Matrix credential reference. Resolve again on each token issuance.
    pub client_secret_ref: String,
    pub enterprise_id: String,
    /// Required for managed users and for the identity check on service accounts.
    pub user_id: String,
    pub subject: BoxSubject,
    pub folder_ids: Vec<String>,
    pub allow_hosts: Vec<String>,
}

impl fmt::Debug for BoxConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoxConfig").finish_non_exhaustive()
    }
}

/// An integration supplies Matrix's existing secret resolver here.
/// Box calls it on Tokio's blocking pool so file references can use synchronous I/O.
pub type SecretResolver = dyn Fn(&str) -> Result<String> + Send + Sync;

pub struct BoxSource {
    config: BoxConfig,
    api: Url,
    egress: EgressPolicy,
    http: HttpClient,
    retry: RetryPolicy,
    scope: String,
    reconcile_interval: Duration,
}

impl fmt::Debug for BoxSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoxSource").finish_non_exhaustive()
    }
}

impl BoxSource {
    pub fn new(config: BoxConfig, resolve: Arc<SecretResolver>) -> Result<Self> {
        Self::open(
            config,
            resolve,
            API_ORIGIN.parse().map_err(|_| DocError::Invalid)?,
            RetryPolicy::default(),
            Duration::from_secs(15 * 60),
        )
    }

    fn open(
        mut config: BoxConfig,
        resolve: Arc<SecretResolver>,
        base: Url,
        retry: RetryPolicy,
        reconcile_interval: Duration,
    ) -> Result<Self> {
        config.folder_ids.sort_unstable();
        if config.client_id.trim().is_empty()
            || config.client_secret_ref.trim().is_empty()
            || !valid_id(&config.enterprise_id)
            || !valid_id(&config.user_id)
            || config.folder_ids.is_empty()
            || !config.folder_ids.iter().all(|id| valid_id(id))
            || config.folder_ids.windows(2).any(|ids| ids[0] == ids[1])
        {
            return Err(DocError::Invalid);
        }
        let api = base.join("2.0/").map_err(|_| DocError::Invalid)?;
        let scope_key = serde_json::to_vec(&(
            VERSION,
            api.as_str(),
            &config.client_id,
            config.subject,
            &config.folder_ids,
        ))
        .map_err(|_| DocError::Invalid)?;
        let scope = format!(
            "box:{}:{}:{}",
            config.enterprise_id,
            config.user_id,
            hex::encode(Sha256::digest(scope_key))
        );
        let egress = EgressPolicy::new(config.allow_hosts.clone());
        let http = HttpClient::new(egress.clone(), retry)?;
        let provider = Credentials {
            http: http.clone(),
            egress: egress.clone(),
            base,
            config: config.clone(),
            resolve,
        };
        Ok(Self {
            config,
            api: api.clone(),
            egress,
            http: http.with_token_provider(api, Arc::new(provider))?,
            retry,
            scope,
            reconcile_interval,
        })
    }

    fn api_url(&self, path: &str) -> Result<Url> {
        self.api.join(path).map_err(|_| DocError::Invalid)
    }

    async fn get(
        &self,
        path: &str,
        query: &impl Serialize,
        deadline: Instant,
    ) -> Result<HttpResponse> {
        let request = self
            .http
            .request(Method::GET, self.api_url(path)?)
            .query(query);
        self.http.send(request, remaining(deadline)?).await
    }

    async fn json<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &impl Serialize,
        deadline: Instant,
    ) -> Result<T> {
        let response = self.get(path, query, deadline).await?;
        if response.status().is_redirection() && response.headers().contains_key(LOCATION) {
            self.redirect(&response)?;
        }
        if response.status() != StatusCode::OK {
            return Err(DocError::Invalid);
        }
        response.json(METADATA_LIMIT).await
    }

    fn redirect(&self, response: &HttpResponse) -> Result<Url> {
        let location = response
            .headers()
            .get(LOCATION)
            .and_then(|h| h.to_str().ok())
            .ok_or(DocError::Invalid)?;
        let url = Url::parse(location).map_err(|_| DocError::OutOfScope)?;
        self.egress.check(&url)?;
        Ok(url)
    }

    async fn download_response(
        &self,
        id: &str,
        version: &str,
        deadline: Instant,
    ) -> Result<HttpResponse> {
        let path = format!("files/{id}/content");
        let mut retries = 0;
        loop {
            self.verify_file_scope(id, deadline).await?;
            let response = self
                .get(&path, &[("version", version)], deadline)
                .await
                .map_err(|error| {
                    // The shared client maps a missing pinned version's 404 to
                    // Invalid. The separately checked file ID is still in scope.
                    if error == DocError::Invalid {
                        DocError::VersionChanged
                    } else {
                        error
                    }
                })?;
            let response = if response.status() == StatusCode::FOUND {
                let url = self.redirect(&response)?;
                let request = self.http.request(Method::GET, url);
                self.http
                    .send_without_token(request, remaining(deadline)?)
                    .await?
            } else {
                response
            };
            if response.status() != StatusCode::ACCEPTED {
                return Ok(response);
            }
            let retry_after = response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<f64>().ok())
                .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
                .ok_or(DocError::Unavailable)?;
            if retries >= self.retry.max_retries
                || retry_after > self.retry.max_backoff
                || retry_after >= remaining(deadline)?
            {
                return Err(DocError::Throttled { retry_after });
            }
            tokio::time::sleep(retry_after).await;
            retries += 1;
        }
    }

    async fn download(
        &self,
        item: &DocumentRef,
        max_bytes: u64,
        deadline: Instant,
    ) -> Result<FetchedDocument> {
        let (version, sha) = item.version.split_once(':').ok_or(DocError::Invalid)?;
        if !valid_id(&item.id) || !valid_id(version) || !valid_sha1(sha) {
            return Err(DocError::Invalid);
        }
        if item.scope != self.scope {
            return Err(DocError::OutOfScope);
        }
        let expected_media = media_type(item.path.as_str())?;
        if item.export_media_type.is_some() || item.media_type != expected_media {
            return Err(DocError::UnsupportedMedia);
        }
        if item.size.is_some_and(|size| size > max_bytes) {
            return Err(DocError::TooLarge);
        }
        let response = self.download_response(&item.id, version, deadline).await?;
        if response.status() != StatusCode::OK {
            return Err(DocError::Invalid);
        }
        let bytes = response.bytes(max_bytes).await?;
        if !hex::encode(Sha1::digest(&bytes)).eq_ignore_ascii_case(sha)
            || item.size.is_some_and(|size| size != bytes.len() as u64)
        {
            return Err(DocError::VersionChanged);
        }
        self.verify_file_scope(&item.id, deadline).await?;
        let fetched = FetchedDocument {
            bytes,
            media_type: expected_media.to_owned(),
            version: item.version.clone(),
        };
        fetched.validate(item, max_bytes)?;
        Ok(fetched)
    }
}

#[async_trait]
impl DocumentSource for BoxSource {
    fn kind(&self) -> &'static str {
        "box"
    }

    fn connector_version(&self) -> &'static str {
        VERSION
    }

    fn capabilities(&self) -> DocCapabilities {
        DocCapabilities {
            change_detection: ChangeDetection::FullEnumeration,
            acl_support: AclSupport::Inherited,
            native_export: false,
            version_pinning: true,
        }
    }

    async fn probe(&self) -> Result<DocPosture> {
        let identity: Identity = self
            .json(
                "users/me",
                &[("fields", "id,enterprise")],
                deadline(Duration::from_secs(30))?,
            )
            .await?;
        identity.verify(&self.config)?;
        Ok(DocPosture {
            identity: format!("box:{}:{}", self.config.enterprise_id, self.config.user_id),
            granted_scopes: Vec::new(),
            read_only_proven: false,
            warning: Some(
                "Verify root_readonly as the only scope in the Box Developer Console".into(),
            ),
        })
    }

    async fn list_changes(&self, cursor: Option<&Cursor>, limits: DocLimits) -> Result<ChangePage> {
        if limits.max_items == 0 {
            return Err(DocError::Invalid);
        }
        let deadline = deadline(limits.timeout)?;
        tokio::time::timeout_at(deadline, self.changes(cursor, limits.max_items, deadline))
            .await
            .map_err(|_| DocError::Unavailable)?
    }

    async fn fetch(&self, item: &DocumentRef, limits: DocLimits) -> Result<FetchedDocument> {
        let deadline = deadline(limits.timeout)?;
        tokio::time::timeout_at(deadline, self.download(item, limits.max_bytes, deadline))
            .await
            .map_err(|_| DocError::Unavailable)?
    }
}

fn deadline(timeout: Duration) -> Result<Instant> {
    Instant::now().checked_add(timeout).ok_or(DocError::Invalid)
}

fn remaining(deadline: Instant) -> Result<Duration> {
    let timeout = deadline.saturating_duration_since(Instant::now());
    if timeout.is_zero() {
        return Err(DocError::Unavailable);
    }
    Ok(timeout)
}

fn valid_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 32 && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn valid_sha1(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn media_type(path: &str) -> Result<&'static str> {
    let filename = path.rsplit('/').next().unwrap_or(path);
    let extension = filename.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    match extension.to_ascii_lowercase().as_str() {
        "boxnote" | "boxcanvas" | "webdoc" => Err(DocError::UnsupportedMedia),
        "txt" => Ok("text/plain"),
        "md" => Ok("text/markdown"),
        "csv" => Ok("text/csv"),
        "pdf" => Ok("application/pdf"),
        "docx" => Ok("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        "pptx" => Ok("application/vnd.openxmlformats-officedocument.presentationml.presentation"),
        "xlsx" => Ok("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        _ => Ok(BOX_BINARY),
    }
}

fn advance_marker(seen: &mut BTreeSet<String>, marker: Option<String>) -> Result<Option<String>> {
    match marker.filter(|marker| !marker.is_empty()) {
        Some(marker) if seen.insert(marker.clone()) => Ok(Some(marker)),
        Some(_) => Err(DocError::Invalid),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests;
