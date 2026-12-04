// SPDX-License-Identifier: Apache-2.0
//! Read-only, ETag-pinned document reads from one object-store prefix.

#![forbid(unsafe_code)]

mod auth;
#[cfg(test)]
mod tests;
mod wire;

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    future::Future,
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use munarium_matrix_docsource::{
    verify_version, AclSupport, ChangeDetection, ChangePage, Cursor, DocCapabilities, DocChange,
    DocError, DocLimits, DocPosture, DocSkip, DocumentRef, DocumentSource, FetchedDocument,
    LogicalPath, Result,
};
use object_store::{
    aws::AmazonS3Builder,
    azure::MicrosoftAzureBuilder,
    gcp::GoogleCloudStorageBuilder,
    list::{PaginatedListOptions, PaginatedListStore},
    path::Path,
    Attribute, GetOptions, GetResult, ObjectMeta, ObjectStore, RetryConfig,
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

pub use auth::GcsAuth;
use auth::{AwsIdentity, AzureToken, Credentials, GoogleToken};
use wire::{AuthRoute, Failure, FetchLength, ListRequest, ListedNames, Wire};

const MAX_PAGE_SIZE: usize = 1000;
const MAX_CURSOR_BYTES: usize = 32 * 1024 * 1024;
const CURSOR_SCHEMA: u8 = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    AzBlob,
    S3,
    Gcs,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::AzBlob => "azblob",
            Self::S3 => "s3",
            Self::Gcs => "gcs",
        }
    }
}

/// One provider-owned container or bucket.
pub enum Store {
    Azure { account: String, container: String },
    S3 { bucket: String, region: String },
    Gcs { bucket: String, auth: GcsAuth },
}

pub struct Config {
    pub store: Store,
    /// Canonical Matrix tenant and source identity supplied by the caller.
    pub source_namespace: String,
    /// A directory prefix. An empty value means the entire bucket or container.
    pub prefix: String,
    pub allow_hosts: Vec<String>,
    /// Operator-approved Matrix authorization class for the entire prefix.
    pub authorization_class: String,
}

trait CloudStore: ObjectStore + PaginatedListStore {}
impl<T: ObjectStore + PaginatedListStore> CloudStore for T {}
type OpenStore = dyn Fn(Wire) -> object_store::Result<Arc<dyn CloudStore>> + Send + Sync;

pub struct ObjectDocumentSource {
    kind: Kind,
    scope: String,
    prefix: String,
    authorization_class: String,
    wire: Wire,
    open_store: Box<OpenStore>,
    store: Mutex<Arc<dyn CloudStore>>,
}

impl std::fmt::Debug for ObjectDocumentSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObjectDocumentSource")
            .field("kind", &self.kind.name())
            .finish_non_exhaustive()
    }
}

impl ObjectDocumentSource {
    pub fn new(config: Config) -> Result<Self> {
        let Config {
            store,
            source_namespace,
            prefix,
            allow_hosts,
            authorization_class,
        } = config;
        let retry = RetryConfig {
            max_retries: 0,
            ..Default::default()
        };
        let (kind, data, auth, open_store): (_, _, _, Box<OpenStore>) = match store {
            Store::Azure { account, container } => {
                validate_name(&account)?;
                validate_name(&container)?;
                let endpoint = format!("https://{account}.blob.core.windows.net");
                let data = auth::url(&format!("{endpoint}/{container}"))?;
                let builder = MicrosoftAzureBuilder::new()
                    .with_account(account)
                    .with_container_name(container)
                    .with_endpoint(endpoint)
                    .with_retry(retry);
                let tokens = AzureToken::from_env()?;
                (
                    Kind::AzBlob,
                    data,
                    tokens.route(),
                    Box::new(move |wire| {
                        let credentials = Credentials::new(wire.clone(), tokens.clone());
                        Ok(Arc::new(
                            builder
                                .clone()
                                .with_http_connector(wire)
                                .with_credentials(credentials)
                                .build()?,
                        ))
                    }),
                )
            }
            Store::S3 { bucket, region } => {
                validate_name(&bucket)?;
                validate_name(&region)?;
                let endpoint = if region == "us-east-1" {
                    "https://s3.amazonaws.com".to_string()
                } else {
                    format!("https://s3.{region}.amazonaws.com")
                };
                let data = auth::url(&format!("{endpoint}/{bucket}"))?;
                let builder = AmazonS3Builder::new()
                    .with_bucket_name(bucket)
                    .with_region(&region)
                    .with_endpoint(endpoint)
                    .with_retry(retry);
                let auth = AwsIdentity::from_env(&region)?;
                (
                    Kind::S3,
                    data,
                    auth.route(),
                    Box::new(move |wire| {
                        Ok(Arc::new(auth.configure(builder.clone(), wire).build()?))
                    }),
                )
            }
            Store::Gcs { bucket, auth } => {
                validate_name(&bucket)?;
                let endpoint = "https://storage.googleapis.com";
                let data = auth::url(&format!("{endpoint}/{bucket}"))?;
                let tokens = GoogleToken::new(auth)?;
                let builder = GoogleCloudStorageBuilder::new()
                    .with_bucket_name(bucket)
                    .with_base_url(endpoint)
                    .with_retry(retry);
                (
                    Kind::Gcs,
                    data,
                    tokens.route(),
                    Box::new(move |wire| {
                        let credentials = Credentials::new(wire.clone(), tokens.clone());
                        Ok(Arc::new(
                            builder
                                .clone()
                                .with_http_connector(wire)
                                .with_credentials(credentials)
                                .build()?,
                        ))
                    }),
                )
            }
        };
        Self::open(
            kind,
            data,
            auth,
            source_namespace,
            prefix,
            allow_hosts,
            authorization_class,
            open_store,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn open(
        kind: Kind,
        data: Url,
        auth: AuthRoute,
        source_namespace: String,
        prefix: String,
        allow_hosts: Vec<String>,
        authorization_class: String,
        open_store: Box<OpenStore>,
    ) -> Result<Self> {
        if source_namespace.trim().is_empty() || authorization_class.trim().is_empty() {
            return Err(DocError::Invalid);
        }
        let prefix = if prefix.is_empty() {
            prefix
        } else {
            let raw = prefix.strip_suffix('/').unwrap_or(&prefix);
            logical_path(raw)?;
            format!("{raw}/")
        };
        let identity = serde_json::to_vec(&(
            kind.name(),
            data.as_str(),
            &source_namespace,
            &prefix,
            &authorization_class,
        ))
        .map_err(|_| DocError::Invalid)?;
        let scope = format!("{}:{}", kind.name(), hex::encode(Sha256::digest(identity)));
        let wire = Wire::new(kind, data, auth, allow_hosts)?;
        let store = open_store(wire.clone()).map_err(|_| DocError::Invalid)?;
        Ok(Self {
            kind,
            scope,
            prefix,
            authorization_class,
            wire,
            open_store,
            store: Mutex::new(store),
        })
    }

    /// Apply this class to every document emitted by this source.
    pub fn authorization_class(&self) -> &str {
        &self.authorization_class
    }

    async fn read<T, F>(&self, operation: impl Fn(Arc<dyn CloudStore>) -> F) -> Result<T>
    where
        F: Future<Output = object_store::Result<T>>,
    {
        self.wire.check_data()?;
        let store = self.store.lock().await.clone();
        match operation(store.clone()).await.map_err(Failure::from_store) {
            Ok(value) => Ok(value),
            Err(Failure::Unauthorized) => {
                let refreshed = {
                    let mut current = self.store.lock().await;
                    if Arc::ptr_eq(&current, &store) {
                        *current =
                            (self.open_store)(self.wire.clone()).map_err(|_| DocError::Invalid)?;
                    }
                    current.clone()
                };
                operation(refreshed)
                    .await
                    .map_err(|error| Failure::from_store(error).document())
            }
            Err(error) => Err(error.document()),
        }
    }

    async fn get(&self, key: &Path, version: &str, fetch_length: Option<u64>) -> Result<GetResult> {
        self.read(|store| async move {
            let mut opts = GetOptions {
                if_match: Some(version.to_owned()),
                head: fetch_length.is_none(),
                ..Default::default()
            };
            if let Some(length) = fetch_length {
                opts.extensions.insert(FetchLength(length));
            }
            store.get_opts(key, opts).await
        })
        .await
    }

    async fn reference(
        &self,
        meta: &ObjectMeta,
        path: LogicalPath,
        version: &str,
    ) -> Result<DocumentRef> {
        let head = self.get(&meta.location, version, None).await?;
        verify_version(version, &etag(self.kind, head.meta.e_tag.as_deref())?)?;
        if meta.size != head.meta.size {
            return Err(DocError::VersionChanged);
        }
        Ok(DocumentRef {
            id: path.as_str().to_owned(),
            scope: self.scope.clone(),
            path,
            version: version.to_owned(),
            size: Some(meta.size),
            media_type: media_type(&head)?,
            modified_at: meta.last_modified,
            read_principals: Vec::new(),
            export_media_type: None,
        })
    }

    async fn scan(&self, cursor: Option<&Cursor>, max_items: usize) -> Result<ChangePage> {
        if max_items == 0 {
            return Err(DocError::Invalid);
        }
        self.wire.check_data()?;
        let mut state = self.state(cursor)?;
        let mut changes = Vec::new();
        let mut skipped = Vec::new();
        if state.deletes.is_empty() {
            let page = self
                .read(|store| {
                    let mut opts = PaginatedListOptions {
                        max_keys: Some(MAX_PAGE_SIZE.min(max_items)),
                        page_token: state.next.clone(),
                        ..Default::default()
                    };
                    opts.extensions.insert(ListRequest);
                    async move { store.list_paginated(Some(&self.prefix), opts).await }
                })
                .await?;
            let names = page
                .result
                .extensions
                .get::<ListedNames>()
                .ok_or(DocError::Invalid)?;
            if page.result.objects.len() != names.0.len()
                || names.0.len() > MAX_PAGE_SIZE.min(max_items)
                || !page.result.common_prefixes.is_empty()
            {
                return Err(DocError::Invalid);
            }
            for (raw, meta) in names.0.iter().zip(&page.result.objects) {
                let rel = raw.strip_prefix(&self.prefix).ok_or(DocError::OutOfScope)?;
                let path = match logical_path(rel) {
                    Ok(path) if raw == meta.location.as_ref() => path,
                    _ => {
                        skipped.push(DocSkip {
                            id: None,
                            reason: DocError::Invalid,
                        });
                        continue;
                    }
                };
                let version = etag(self.kind, meta.e_tag.as_deref())?;
                let fingerprint = Fingerprint {
                    version,
                    size: meta.size,
                    modified: meta.last_modified,
                };
                let previous = state.previous.get(rel).and_then(Option::as_ref);
                let accepted = if previous == Some(&fingerprint) {
                    Some(fingerprint)
                } else {
                    match self.reference(meta, path, &fingerprint.version).await {
                        Ok(item) => {
                            changes.push(DocChange::Upsert { item });
                            Some(fingerprint)
                        }
                        Err(DocError::UnsupportedMedia) => {
                            skipped.push(DocSkip {
                                id: Some(rel.to_owned()),
                                reason: DocError::UnsupportedMedia,
                            });
                            previous.cloned()
                        }
                        Err(error) => return Err(error),
                    }
                };
                if state.current.insert(rel.to_owned(), accepted).is_some() {
                    return Err(DocError::Invalid);
                }
            }
            state.next = page.page_token;
            if let Some(token) = &state.next {
                if token.is_empty() || !state.seen_tokens.insert(token.clone()) {
                    return Err(DocError::Invalid);
                }
            } else {
                state.deletes = state
                    .previous
                    .into_iter()
                    .filter_map(|(id, fingerprint)| {
                        (fingerprint.is_some() && !state.current.contains_key(&id)).then_some(id)
                    })
                    .collect();
                state.previous = std::mem::take(&mut state.current);
                state.seen_tokens.clear();
            }
        }
        while changes.len() + skipped.len() < max_items {
            let Some(id) = state.deletes.pop_front() else {
                break;
            };
            changes.push(DocChange::Delete {
                id,
                scope: self.scope.clone(),
            });
        }
        let more = state.next.is_some() || !state.deletes.is_empty();
        let encoded = serde_json::to_string(&state).map_err(|_| DocError::Invalid)?;
        if encoded.len() > MAX_CURSOR_BYTES {
            return Err(DocError::TooLarge);
        }
        let page = ChangePage {
            changes,
            skipped,
            next_cursor: Some(Cursor::new(encoded)),
            more,
        };
        page.validate(cursor, max_items)?;
        Ok(page)
    }

    fn state(&self, cursor: Option<&Cursor>) -> Result<ScanState> {
        let Some(cursor) = cursor else {
            return Ok(ScanState {
                schema: CURSOR_SCHEMA,
                scope: self.scope.clone(),
                ..ScanState::default()
            });
        };
        if cursor.as_str().len() > MAX_CURSOR_BYTES {
            return Err(DocError::TooLarge);
        }
        let state: ScanState =
            serde_json::from_str(cursor.as_str()).map_err(|_| DocError::Invalid)?;
        if state.scope != self.scope {
            return Err(DocError::OutOfScope);
        }
        if state.schema != CURSOR_SCHEMA
            || state.next.as_ref().is_some_and(|token| {
                !state.seen_tokens.contains(token) || !state.deletes.is_empty()
            })
            || state.next.is_none() && (!state.current.is_empty() || !state.seen_tokens.is_empty())
        {
            return Err(DocError::Invalid);
        }
        Ok(state)
    }

    async fn fetch_pinned(&self, item: &DocumentRef, max_bytes: u64) -> Result<FetchedDocument> {
        if item.scope != self.scope || item.id != item.path.as_str() {
            return Err(DocError::OutOfScope);
        }
        if item.export_media_type.is_some() {
            return Err(DocError::UnsupportedMedia);
        }
        let version = etag(self.kind, Some(&item.version))?;
        verify_version(&item.version, &version)?;
        let size = item.size.ok_or(DocError::Invalid)?;
        if size > max_bytes {
            return Err(DocError::TooLarge);
        }
        logical_path(item.path.as_str())?;
        let key = Path::parse(format!("{}{}", self.prefix, item.path.as_str()))
            .map_err(|_| DocError::Invalid)?;
        let result = self.get(&key, &version, Some(size)).await?;
        verify_version(&version, &etag(self.kind, result.meta.e_tag.as_deref())?)?;
        let media_type = media_type(&result)?;
        if media_type != item.media_type {
            return Err(DocError::UnsupportedMedia);
        }
        if result.meta.size > max_bytes {
            return Err(DocError::TooLarge);
        }
        if result.meta.size != size || result.range != (0..size) {
            return Err(DocError::VersionChanged);
        }
        let mut stream = result.into_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| Failure::from_store(error).document())?;
            let len = bytes.len() as u64 + chunk.len() as u64;
            if len > max_bytes {
                return Err(DocError::TooLarge);
            }
            if len > size {
                return Err(DocError::VersionChanged);
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.len() as u64 != size {
            return Err(DocError::VersionChanged);
        }
        Ok(FetchedDocument {
            bytes,
            media_type,
            version,
        })
    }
}

#[async_trait]
impl DocumentSource for ObjectDocumentSource {
    fn kind(&self) -> &'static str {
        self.kind.name()
    }
    fn connector_version(&self) -> &'static str {
        "objstore@1"
    }

    fn capabilities(&self) -> DocCapabilities {
        DocCapabilities {
            change_detection: ChangeDetection::FullEnumeration,
            acl_support: AclSupport::None,
            native_export: false,
            version_pinning: true,
        }
    }

    async fn probe(&self) -> Result<DocPosture> {
        tokio::time::timeout(
            Duration::from_secs(10),
            self.read(|store| async move {
                let mut opts = PaginatedListOptions {
                    max_keys: Some(1),
                    ..Default::default()
                };
                opts.extensions.insert(ListRequest);
                store.list_paginated(Some(&self.prefix), opts).await
            }),
        )
        .await
        .map_err(|_| DocError::Unavailable)??;
        Ok(DocPosture {
            identity: self.scope.clone(), granted_scopes: Vec::new(), read_only_proven: false,
            warning: Some("Listing succeeded. The connector cannot inspect the credential's effective cloud permissions.".to_owned()),
        })
    }

    async fn list_changes(&self, cursor: Option<&Cursor>, limits: DocLimits) -> Result<ChangePage> {
        tokio::time::timeout(limits.timeout, self.scan(cursor, limits.max_items))
            .await
            .map_err(|_| DocError::Unavailable)?
    }

    async fn fetch(&self, item: &DocumentRef, limits: DocLimits) -> Result<FetchedDocument> {
        tokio::time::timeout(limits.timeout, self.fetch_pinned(item, limits.max_bytes))
            .await
            .map_err(|_| DocError::Unavailable)?
    }
}

#[derive(Default, Serialize, Deserialize)]
struct ScanState {
    schema: u8,
    scope: String,
    previous: Inventory,
    current: Inventory,
    next: Option<String>,
    seen_tokens: BTreeSet<String>,
    deletes: VecDeque<String>,
}

type Inventory = BTreeMap<String, Option<Fingerprint>>;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Fingerprint {
    version: String,
    size: u64,
    modified: DateTime<Utc>,
}

fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || !name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'.')
        })
        || name.starts_with('.')
        || name.ends_with('.')
    {
        return Err(DocError::Invalid);
    }
    Ok(())
}

fn logical_path(path: &str) -> Result<LogicalPath> {
    if path.chars().any(char::is_control)
        || path.split('/').any(|part| {
            part.eq_ignore_ascii_case("%2e")
                || part.eq_ignore_ascii_case("%2e%2e")
                || part.eq_ignore_ascii_case(".%2e")
                || part.eq_ignore_ascii_case("%2e.")
        })
    {
        return Err(DocError::Invalid);
    }
    LogicalPath::new(path)
}

fn etag(kind: Kind, value: Option<&str>) -> Result<String> {
    let value = value.ok_or(DocError::VersionChanged)?;
    let inner = match value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    {
        Some(inner) => inner,
        None if kind == Kind::AzBlob && value.starts_with("0x") => value,
        None => return Err(DocError::VersionChanged),
    };
    if inner.is_empty()
        || !inner
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'"')
    {
        return Err(DocError::VersionChanged);
    }
    Ok(format!("\"{inner}\""))
}

fn media_type(result: &GetResult) -> Result<String> {
    if result
        .attributes
        .get(&Attribute::ContentEncoding)
        .is_some_and(|value| !value.as_ref().eq_ignore_ascii_case("identity"))
    {
        return Err(DocError::UnsupportedMedia);
    }
    let declared = result
        .attributes
        .get(&Attribute::ContentType)
        .map(AsRef::as_ref)
        .unwrap_or("application/octet-stream");
    let mime: mime::Mime = declared.parse().map_err(|_| DocError::UnsupportedMedia)?;
    if mime.type_() == mime::STAR || mime.subtype() == mime::STAR {
        return Err(DocError::UnsupportedMedia);
    }
    Ok(mime.essence_str().to_owned())
}
