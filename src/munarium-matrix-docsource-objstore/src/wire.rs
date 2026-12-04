// SPDX-License-Identifier: Apache-2.0

use std::{
    net::Ipv4Addr,
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use http_body_util::BodyExt;
use munarium_matrix_docsource::{http::EgressPolicy, DocError, Result};
use object_store::{
    client::{
        HttpClient, HttpConnector, HttpError, HttpErrorKind, HttpRequest, HttpResponse, HttpService,
    },
    ClientOptions,
};
use quick_xml::{events::Event, Reader};
use reqwest::{header, Method, StatusCode, Url};
use serde::Deserialize;

use crate::Kind;

const MAX_LIST_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_AUTH_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub(crate) struct ListRequest;

/// Length proved by the listing and conditional metadata read. The HTTP
/// client still verifies its own framing before this hint reaches the SDK.
#[derive(Clone)]
pub(crate) struct FetchLength(pub u64);

/// Preserve key spelling before object_store normalizes leading/trailing slashes.
#[derive(Clone)]
pub(crate) struct ListedNames(pub Vec<String>);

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
        let list = parts.extensions.get::<ListRequest>().is_some();
        let fetch_length = parts.extensions.get::<FetchLength>().cloned();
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
        if data && !list && self.kind == Kind::Gcs {
            // Prevent Cloud Storage from transcoding stored gzip bytes.
            headers.insert(
                header::ACCEPT_ENCODING,
                header::HeaderValue::from_static("gzip"),
            );
        }
        let payload = body.as_bytes().cloned().ok_or(DocError::Invalid)?;
        let response = self
            .client
            .request(parts.method, url)
            .headers(headers)
            .body(payload)
            .send()
            .await
            .map_err(|_| DocError::Unavailable)?;
        let status = response.status();
        let retry = retry_after(response.headers());
        if status != StatusCode::OK {
            let azure_busy = response
                .headers()
                .get("x-ms-error-code")
                .is_some_and(|code| code == "ServerBusy");
            let failure = match status {
                StatusCode::UNAUTHORIZED => Failure::Unauthorized,
                StatusCode::BAD_REQUEST
                | StatusCode::FORBIDDEN
                | StatusCode::SERVICE_UNAVAILABLE
                    if data && self.kind == Kind::S3 =>
                {
                    let code = limited(response, MAX_AUTH_BYTES)
                        .await
                        .ok()
                        .and_then(|bytes| {
                            quick_xml::de::from_reader::<_, ErrorBody>(bytes.as_slice()).ok()
                        })
                        .map(|body| body.code);
                    match code.as_deref() {
                        Some("ExpiredToken" | "InvalidToken") => Failure::Unauthorized,
                        Some("SlowDown") => throttle(retry),
                        _ if status == StatusCode::FORBIDDEN => DocError::Denied.into(),
                        _ if status == StatusCode::BAD_REQUEST => DocError::Invalid.into(),
                        _ => DocError::Unavailable.into(),
                    }
                }
                StatusCode::FORBIDDEN => DocError::Denied.into(),
                StatusCode::TOO_MANY_REQUESTS => throttle(retry),
                StatusCode::SERVICE_UNAVAILABLE if retry.is_some() || azure_busy => throttle(retry),
                StatusCode::PRECONDITION_FAILED | StatusCode::NOT_FOUND if data && !list => {
                    DocError::VersionChanged.into()
                }
                StatusCode::BAD_REQUEST => DocError::Invalid.into(),
                _ => DocError::Unavailable.into(),
            };
            return Err(failure);
        }
        if data && !list && !response.headers().contains_key(header::ETAG) {
            return Err(DocError::VersionChanged.into());
        }
        if list || auth {
            let headers = response.headers().clone();
            let bytes =
                limited(response, if list { MAX_LIST_BYTES } else { MAX_AUTH_BYTES }).await?;
            let names = list.then(|| list_names(self.kind, &bytes)).transpose()?;
            let mut response = HttpResponse::new(bytes.into());
            *response.headers_mut() = headers;
            if let Some(names) = names {
                response.extensions_mut().insert(ListedNames(names));
            }
            return Ok(response);
        }
        let mut response: http::Response<reqwest::Body> = response.into();
        if let Some(FetchLength(length)) = fetch_length {
            response
                .headers_mut()
                .entry(header::CONTENT_LENGTH)
                .or_insert_with(|| header::HeaderValue::from(length));
        }
        let (parts, body) = response.into_parts();
        Ok(HttpResponse::from_parts(
            parts,
            object_store::client::HttpResponseBody::new(
                body.map_err(|_| Failure::from(DocError::Unavailable).http()),
            ),
        ))
    }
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
    #[serde(default)]
    contents: Vec<Key>,
}

#[derive(Deserialize)]
struct Key {
    #[serde(rename = "Key")]
    value: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AzureList {
    blobs: Blobs,
    #[serde(rename = "NextMarker")]
    _next_marker: String,
    #[serde(default)]
    prefix: String,
}

#[derive(Deserialize)]
struct Blobs {
    #[serde(rename = "Blob", default)]
    objects: Vec<Blob>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Blob {
    name: BlobName,
    properties: BlobProperties,
}

#[derive(Deserialize)]
struct BlobName {
    #[serde(rename = "$text")]
    key: String,
    #[serde(rename = "@Encoded", default)]
    encoded: bool,
}

#[derive(Deserialize)]
struct BlobProperties {
    #[serde(rename = "ResourceType")]
    resource_type: Option<String>,
}

fn list_names(kind: Kind, bytes: &[u8]) -> Result<Vec<String>> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(true);
    let root: &[u8] = if kind == Kind::AzBlob {
        b"EnumerationResults"
    } else {
        b"ListBucketResult"
    };
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) if element.local_name().as_ref() == root => break,
            Ok(Event::Decl(_) | Event::Comment(_)) => (),
            _ => return Err(DocError::Invalid),
        }
    }
    if kind == Kind::AzBlob {
        let list: AzureList = quick_xml::de::from_reader(bytes).map_err(|_| DocError::Invalid)?;
        return list
            .blobs
            .objects
            .into_iter()
            .filter(|blob| {
                blob.properties.resource_type.as_deref() != Some("directory")
                    && blob.name.key.len() > list.prefix.len()
            })
            .map(|blob| {
                if blob.name.encoded {
                    Err(DocError::Invalid)
                } else {
                    Ok(blob.name.key)
                }
            })
            .collect();
    }
    let list: BucketList = quick_xml::de::from_reader(bytes).map_err(|_| DocError::Invalid)?;
    if list.encoding_type.is_some()
        || list.is_truncated
            != list
                .next_continuation_token
                .as_ref()
                .is_some_and(|token| !token.is_empty())
    {
        return Err(DocError::Invalid);
    }
    Ok(list.contents.into_iter().map(|entry| entry.value).collect())
}
