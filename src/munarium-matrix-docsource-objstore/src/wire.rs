// SPDX-License-Identifier: Apache-2.0

use std::{
    future::Future,
    net::Ipv4Addr,
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use munarium_matrix_docsource::{http::EgressPolicy, DocError, DocSkip, Result};
use object_store::{
    client::{
        HttpClient, HttpConnector, HttpError, HttpErrorKind, HttpRequest, HttpResponse, HttpService,
    },
    ClientOptions,
};
use quick_xml::{events::Event, Reader};
use reqwest::{header, Method, StatusCode, Url};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use tokio::time::Instant;

use crate::{etag, logical_path, Kind};

const MAX_LIST_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_AUTH_BYTES: usize = 64 * 1024;
const MAX_RETRIES: u32 = 2;

tokio::task_local! {
    static DEADLINE: Instant;
}

pub(crate) async fn within_timeout<T>(
    timeout: Duration,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or(DocError::Invalid)?;
    DEADLINE
        .scope(deadline, tokio::time::timeout_at(deadline, work))
        .await
        .map_err(|_| DocError::Unavailable)?
}

#[derive(Clone)]
pub(crate) struct ListRequest(pub String);

/// Metadata already known for the version constrained by If-Match.
#[derive(Clone, Copy)]
pub(crate) struct PinnedMeta {
    pub size: u64,
    pub modified: DateTime<Utc>,
}

/// Preserve key spelling before object_store normalizes leading/trailing slashes.
#[derive(Clone)]
pub(crate) struct ListedNames {
    pub names: Vec<String>,
    pub skipped: Vec<DocSkip>,
}

#[derive(Clone)]
pub(crate) enum AuthRoute {
    #[cfg(test)]
    None,
    Get(Url),
    GetExact(Url),
    Post(Url),
    AwsImds(Url),
}

impl AuthRoute {
    fn permits(&self, method: &Method, url: &Url) -> bool {
        let endpoint = match self {
            Self::Get(endpoint) if *method == Method::GET => endpoint,
            Self::Post(endpoint) if *method == Method::POST => endpoint,
            Self::GetExact(endpoint) if *method == Method::GET => return endpoint == url,
            Self::AwsImds(endpoint)
                if (*method == Method::PUT && url.path() == "/latest/api/token")
                    || (*method == Method::GET
                        && url
                            .path()
                            .starts_with("/latest/meta-data/iam/security-credentials/")) =>
            {
                return url.origin() == endpoint.origin() && url.query().is_none();
            }
            _ => return false,
        };
        url.origin() == endpoint.origin() && url.path() == endpoint.path()
    }
}

#[derive(Clone)]
pub(crate) struct Wire {
    kind: Kind,
    data: Url,
    data_path: String,
    auth: AuthRoute,
    egress: EgressPolicy,
    allow_hosts: Vec<String>,
    client: reqwest::Client,
}

impl std::fmt::Debug for Wire {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Wire").finish_non_exhaustive()
    }
}

impl Wire {
    pub(crate) fn new(
        kind: Kind,
        data: Url,
        auth: AuthRoute,
        allow_hosts: Vec<String>,
    ) -> Result<Self> {
        // The workspace also installs ring in the binary. Allow standalone
        // callers such as the conformance and emulator tests.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .referer(false)
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .build()
            .map_err(|_| DocError::Invalid)?;
        // GCS's XML transport percent-encodes all non-alphanumeric bytes,
        // including hyphens in the bucket segment.
        let data_path = if kind == Kind::Gcs {
            use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
            format!(
                "/{}",
                utf8_percent_encode(data.path().trim_matches('/'), NON_ALPHANUMERIC)
            )
        } else {
            data.path().trim_end_matches('/').to_owned()
        };
        Ok(Self {
            kind,
            data,
            data_path,
            auth,
            egress: EgressPolicy::new(allow_hosts.clone()),
            allow_hosts,
            client,
        })
    }

    pub(crate) fn check_data(&self) -> Result<()> {
        self.egress.check(&self.data)
    }

    pub(crate) fn check_auth(&self, url: &Url) -> Result<()> {
        if url.username().is_empty()
            && url.password().is_none()
            && (self.egress.check(url).is_ok() || self.permits_local_auth(url))
        {
            Ok(())
        } else {
            Err(DocError::OutOfScope)
        }
    }

    fn permits_local_auth(&self, url: &Url) -> bool {
        let host = url.host_str().unwrap_or_default();
        url.scheme() == "http"
            && (host
                .parse::<Ipv4Addr>()
                .is_ok_and(|address| address.is_link_local())
                || host == "[fd00:ec2::23]"
                || host == "metadata.google.internal"
                || host == "localhost")
            && self
                .allow_hosts
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(host))
    }
}

impl HttpConnector for Wire {
    fn connect(&self, _: &ClientOptions) -> object_store::Result<HttpClient> {
        Ok(HttpClient::new(self.clone()))
    }
}

#[derive(Debug, Clone, Copy, thiserror::Error)]
pub(crate) enum Failure {
    #[error("the document source credential was rejected")]
    Unauthorized,
    #[error(transparent)]
    Document(#[from] DocError),
}

impl Failure {
    pub(crate) fn from_store(error: object_store::Error) -> Self {
        Self::find(&error).unwrap_or_else(|| match error {
            object_store::Error::InvalidPath { .. } => DocError::Invalid.into(),
            _ => DocError::Unavailable.into(),
        })
    }

    pub(crate) fn from_http(error: HttpError) -> Self {
        Self::find(&error).unwrap_or_else(|| DocError::Unavailable.into())
    }

    fn find(mut source: &(dyn std::error::Error + 'static)) -> Option<Self> {
        loop {
            if let Some(failure) = source.downcast_ref::<Self>() {
                return Some(*failure);
            }
            source = source.source()?;
        }
    }

    pub(crate) fn document(self) -> DocError {
        match self {
            Self::Unauthorized => DocError::Denied,
            Self::Document(error) => error,
        }
    }

    fn http(self) -> HttpError {
        HttpError::new(HttpErrorKind::Decode, self)
    }
}

#[async_trait]
impl HttpService for Wire {
    async fn call(&self, request: HttpRequest) -> std::result::Result<HttpResponse, HttpError> {
        self.send(request).await.map_err(Failure::http)
    }
}

impl Wire {
    async fn send(&self, request: HttpRequest) -> std::result::Result<HttpResponse, Failure> {
        let (parts, body) = request.into_parts();
        let url = Url::parse(&parts.uri.to_string()).map_err(|_| DocError::OutOfScope)?;
        let listing = parts.extensions.get::<ListRequest>();
        let pinned = parts.extensions.get::<PinnedMeta>();
        let data = url.origin() == self.data.origin()
            && matches!(parts.method, Method::GET | Method::HEAD)
            && (url.path().trim_end_matches('/') == self.data_path
                || url
                    .path()
                    .strip_prefix(&self.data_path)
                    .is_some_and(|tail| tail.starts_with('/')));
        let auth = !data && self.auth.permits(&parts.method, &url);
        if !(data && self.egress.check(&url).is_ok() || auth && self.check_auth(&url).is_ok()) {
            return Err(DocError::OutOfScope.into());
        }
        let mut headers = parts.headers;
        for (_, value) in &mut headers {
            value.set_sensitive(true);
        }
        if data && listing.is_none() && self.kind == Kind::Gcs {
            // Prevent Cloud Storage from transcoding stored gzip bytes.
            headers.insert(
                header::ACCEPT_ENCODING,
                header::HeaderValue::from_static("gzip"),
            );
        }
        let payload = body.as_bytes().cloned().ok_or(DocError::Invalid)?;
        let validated = self
            .client
            .request(parts.method, url)
            .headers(headers)
            .body(payload)
            .build()
            .map_err(|_| DocError::Invalid)?;
        let response = self.respond(&validated, data, listing.is_some()).await?;
        if listing.is_some() || auth {
            let mut headers = response.headers().clone();
            let mut bytes = limited(
                response,
                if listing.is_some() {
                    MAX_LIST_BYTES
                } else {
                    MAX_AUTH_BYTES
                },
            )
            .await?;
            let names = listing
                .map(|list| check_listing(self.kind, &mut bytes, &list.0))
                .transpose()?;
            if names.is_some() {
                headers.insert(
                    header::CONTENT_LENGTH,
                    header::HeaderValue::from(bytes.len()),
                );
            }
            let mut response = HttpResponse::new(bytes.into());
            *response.headers_mut() = headers;
            if let Some(names) = names {
                response.extensions_mut().insert(names);
            }
            return Ok(response);
        }
        let mut response: http::Response<reqwest::Body> = response.into();
        if let Some(meta) = pinned {
            // A successful conditional response proves the requested version.
            // Supply already-known metadata if the SDK expects an absent
            // header. A returned header is kept for the connector to verify.
            let condition = validated
                .headers()
                .get(header::IF_MATCH)
                .ok_or(DocError::VersionChanged)?;
            let headers = response.headers_mut();
            headers
                .entry(header::ETAG)
                .or_insert_with(|| condition.clone());
            headers
                .entry(header::CONTENT_LENGTH)
                .or_insert_with(|| header::HeaderValue::from(meta.size));
            if !headers.contains_key(header::LAST_MODIFIED) {
                let modified = meta
                    .modified
                    .format("%a, %d %b %Y %H:%M:%S GMT")
                    .to_string();
                headers.insert(
                    header::LAST_MODIFIED,
                    modified.parse().map_err(|_| DocError::Invalid)?,
                );
            }
        }
        let (parts, body) = response.into_parts();
        Ok(HttpResponse::from_parts(
            parts,
            object_store::client::HttpResponseBody::new(
                body.map_err(|_| Failure::from(DocError::Unavailable).http()),
            ),
        ))
    }

    async fn respond(
        &self,
        request: &reqwest::Request,
        data: bool,
        list: bool,
    ) -> std::result::Result<reqwest::Response, Failure> {
        for attempt in 0..=MAX_RETRIES {
            let request = request.try_clone().ok_or(DocError::Invalid)?;
            let (failure, delay) = match self.client.execute(request).await {
                Ok(response) if response.status() == StatusCode::OK => return Ok(response),
                Ok(response) => self.classify(response, data, list, attempt).await,
                Err(error) if error.is_connect() || error.is_timeout() || error.is_request() => (
                    DocError::Unavailable.into(),
                    Some(backoff(self.kind, false, attempt)),
                ),
                Err(_) => return Err(DocError::Unavailable.into()),
            };
            if let Some(delay) = delay {
                let fits_deadline = DEADLINE
                    .try_with(|deadline| delay < deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or(true);
                if attempt < MAX_RETRIES && fits_deadline {
                    tokio::time::sleep(delay).await;
                    continue;
                }
            }
            return Err(failure);
        }
        Err(DocError::Unavailable.into())
    }

    async fn classify(
        &self,
        response: reqwest::Response,
        data: bool,
        list: bool,
        attempt: u32,
    ) -> (Failure, Option<Duration>) {
        let status = response.status();
        let retry = retry_after(response.headers());
        let azure_busy = self.kind == Kind::AzBlob
            && response
                .headers()
                .get("x-ms-error-code")
                .is_some_and(|code| code == "ServerBusy");
        let code = if data
            && self.kind == Kind::S3
            && matches!(
                status,
                StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN | StatusCode::SERVICE_UNAVAILABLE
            ) {
            limited(response, MAX_AUTH_BYTES)
                .await
                .ok()
                .and_then(|bytes| quick_xml::de::from_reader::<_, ErrorBody>(bytes.as_slice()).ok())
                .map(|body| body.code)
        } else {
            None
        };
        let throttled = status == StatusCode::TOO_MANY_REQUESTS
            || azure_busy
            || code.as_deref() == Some("SlowDown");
        let transient = throttled
            || code.as_deref() == Some("RequestTimeout")
            || matches!(
                status,
                StatusCode::REQUEST_TIMEOUT
                    | StatusCode::INTERNAL_SERVER_ERROR
                    | StatusCode::BAD_GATEWAY
                    | StatusCode::SERVICE_UNAVAILABLE
                    | StatusCode::GATEWAY_TIMEOUT
            )
            || self.kind == Kind::Gcs && status.is_server_error();
        let failure = match status {
            StatusCode::UNAUTHORIZED => Failure::Unauthorized,
            _ if matches!(code.as_deref(), Some("ExpiredToken" | "InvalidToken")) => {
                Failure::Unauthorized
            }
            StatusCode::FORBIDDEN => DocError::Denied.into(),
            StatusCode::PRECONDITION_FAILED | StatusCode::NOT_FOUND if data && !list => {
                DocError::VersionChanged.into()
            }
            _ if throttled || transient && retry.is_some() => throttle(retry),
            StatusCode::BAD_REQUEST if !transient => DocError::Invalid.into(),
            _ => DocError::Unavailable.into(),
        };
        let delay =
            transient.then(|| retry.unwrap_or_else(|| backoff(self.kind, throttled, attempt)));
        (failure, delay)
    }
}

fn backoff(kind: Kind, throttled: bool, attempt: u32) -> Duration {
    let base_ms = match kind {
        Kind::S3 if !throttled => 50,
        Kind::AzBlob => 800,
        _ => 1000,
    };
    let ceiling = base_ms * 2_u64.pow(attempt);
    let mut random = [0; 8];
    let delay = if SystemRandom::new().fill(&mut random).is_ok() {
        u64::from_le_bytes(random) % (ceiling + 1)
    } else {
        ceiling
    };
    Duration::from_millis(delay)
}

fn throttle(delay: Option<Duration>) -> Failure {
    DocError::Throttled {
        retry_after: delay.unwrap_or(Duration::from_secs(1)),
    }
    .into()
}

fn retry_after(headers: &header::HeaderMap) -> Option<Duration> {
    if let Some(ms) = headers
        .get("x-ms-retry-after-ms")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
    {
        return Some(Duration::from_millis(ms));
    }
    let value = headers.get(header::RETRY_AFTER)?.to_str().ok()?;
    if let Ok(seconds) = value.parse() {
        return Some(Duration::from_secs(seconds));
    }
    httpdate::parse_http_date(value)
        .ok()
        .map(|date| date.duration_since(SystemTime::now()).unwrap_or_default())
}

pub(crate) async fn limited(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(DocError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| DocError::Unavailable)? {
        if chunk.len() > limit - bytes.len() {
            return Err(DocError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ErrorBody {
    code: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct BucketList {
    is_truncated: bool,
    next_continuation_token: Option<String>,
    encoding_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct BucketObject {
    key: Option<String>,
    size: Option<String>,
    last_modified: Option<String>,
    #[serde(rename = "ETag")]
    e_tag: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AzureList {
    #[serde(rename = "Blobs")]
    _blobs: serde::de::IgnoredAny,
    #[serde(rename = "NextMarker")]
    _next_marker: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AzureObject {
    name: Option<BlobName>,
    properties: Option<BlobProperties>,
}

#[derive(Deserialize)]
struct BlobName {
    #[serde(rename = "$text")]
    key: Option<String>,
    #[serde(rename = "@Encoded", default)]
    encoded: bool,
}

#[derive(Deserialize)]
struct BlobProperties {
    #[serde(rename = "ResourceType")]
    resource_type: Option<String>,
    #[serde(rename = "Last-Modified")]
    last_modified: Option<String>,
    #[serde(rename = "Content-Length")]
    size: Option<String>,
    #[serde(rename = "Content-Type")]
    content_type: Option<String>,
    #[serde(rename = "Etag")]
    e_tag: Option<String>,
}

fn check_listing(kind: Kind, bytes: &mut Vec<u8>, prefix: &str) -> Result<ListedNames> {
    let azure = kind == Kind::AzBlob;
    let mut reader = Reader::from_reader(bytes.as_slice());
    reader.config_mut().trim_text(true);
    let (root, element, level): (&[u8], &[u8], _) = if azure {
        (b"EnumerationResults", b"Blob", 2)
    } else {
        (b"ListBucketResult", b"Contents", 1)
    };
    let mut depth = 0_usize;
    let mut opened = false;
    let mut in_blobs = false;
    let mut paths = ListedNames {
        names: Vec::new(),
        skipped: Vec::new(),
    };
    let mut dropped = Vec::new();
    loop {
        let start = reader.buffer_position() as usize;
        let event = reader.read_event().map_err(|_| DocError::Invalid)?;
        match event {
            Event::Start(tag) if depth == 0 => {
                if opened || tag.local_name().as_ref() != root {
                    return Err(DocError::Invalid);
                }
                opened = true;
                depth += 1;
            }
            Event::Start(ref tag) | Event::Empty(ref tag)
                if depth == level
                    && (!azure || in_blobs)
                    && tag.local_name().as_ref() == element =>
            {
                // Capture the record independently so a malformed optional
                // field cannot prevent the SDK from decoding its neighbors.
                if matches!(event, Event::Start(_)) {
                    reader
                        .read_to_end(tag.name())
                        .map_err(|_| DocError::Invalid)?;
                }
                let end = reader.buffer_position() as usize;
                if let Some(name) =
                    list_entry(kind, &bytes[start..end], prefix, &mut paths.skipped)?
                {
                    paths.names.push(name);
                } else {
                    dropped.push(start..end);
                }
            }
            Event::Start(tag) => {
                if depth == 1 {
                    in_blobs = tag.local_name().as_ref() == b"Blobs";
                }
                depth += 1;
            }
            Event::End(_) => {
                depth = depth.checked_sub(1).ok_or(DocError::Invalid)?;
                if depth == 1 {
                    in_blobs = false;
                }
            }
            Event::Eof if opened && depth == 0 => break,
            Event::Eof | Event::DocType(_) => return Err(DocError::Invalid),
            Event::Empty(_) if depth == 0 => return Err(DocError::Invalid),
            Event::Text(text) if depth == 0 && !text.is_empty() => return Err(DocError::Invalid),
            _ => (),
        }
    }
    if azure {
        let _: AzureList =
            quick_xml::de::from_reader(bytes.as_slice()).map_err(|_| DocError::Invalid)?;
    } else {
        let list: BucketList =
            quick_xml::de::from_reader(bytes.as_slice()).map_err(|_| DocError::Invalid)?;
        if list.encoding_type.is_some()
            || list.is_truncated
                != list
                    .next_continuation_token
                    .as_ref()
                    .is_some_and(|token| !token.is_empty())
        {
            return Err(DocError::Invalid);
        }
    }
    if !dropped.is_empty() {
        let mut filtered = Vec::with_capacity(bytes.len());
        let mut from = 0;
        for range in dropped {
            filtered.extend_from_slice(&bytes[from..range.start]);
            from = range.end;
        }
        filtered.extend_from_slice(&bytes[from..]);
        *bytes = filtered;
    }
    Ok(paths)
}

fn list_entry(
    kind: Kind,
    bytes: &[u8],
    prefix: &str,
    skipped: &mut Vec<DocSkip>,
) -> Result<Option<String>> {
    let (key, valid_metadata, version) = if kind == Kind::AzBlob {
        let Ok(item) = quick_xml::de::from_reader::<_, AzureObject>(bytes) else {
            skipped.push(DocSkip {
                id: None,
                reason: DocError::Invalid,
            });
            return Ok(None);
        };
        let Some(name) = item.name else {
            skipped.push(DocSkip {
                id: None,
                reason: DocError::Invalid,
            });
            return Ok(None);
        };
        if name.encoded {
            skipped.push(DocSkip {
                id: None,
                reason: DocError::Invalid,
            });
            return Ok(None);
        }
        if let Some(props) = item.properties {
            if props.resource_type.as_deref() == Some("directory")
                || name.key.as_deref() == Some(prefix)
            {
                return Ok(None);
            }
            let valid = parse_size(props.size.as_deref())
                && props
                    .last_modified
                    .as_deref()
                    .is_some_and(|date| DateTime::parse_from_rfc2822(date).is_ok())
                && props.content_type.is_some();
            (name.key, valid, props.e_tag)
        } else {
            (name.key, false, None)
        }
    } else {
        let Ok(item) = quick_xml::de::from_reader::<_, BucketObject>(bytes) else {
            skipped.push(DocSkip {
                id: None,
                reason: DocError::Invalid,
            });
            return Ok(None);
        };
        let valid = parse_size(item.size.as_deref())
            && item
                .last_modified
                .as_deref()
                .is_some_and(|date| date.parse::<DateTime<Utc>>().is_ok());
        (item.key, valid, item.e_tag)
    };
    let id = key
        .as_deref()
        .map(|key| key.strip_prefix(prefix).ok_or(DocError::OutOfScope))
        .transpose()?
        .and_then(|rel| logical_path(rel).ok().map(|_| rel));
    let reason = if id.is_none()
        || !valid_metadata
        || !key.as_ref().is_some_and(|key| {
            object_store::path::Path::parse(key).is_ok_and(|parsed| parsed.as_ref() == key)
        }) {
        DocError::Invalid
    } else if etag(kind, version.as_deref()).is_err() {
        DocError::VersionChanged
    } else {
        return Ok(key);
    };
    skipped.push(DocSkip {
        id: id.map(str::to_owned),
        reason,
    });
    Ok(None)
}

fn parse_size(size: Option<&str>) -> bool {
    size.is_some_and(|size| size.parse::<u64>().is_ok())
}
