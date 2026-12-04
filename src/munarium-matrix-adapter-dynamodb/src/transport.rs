// SPDX-License-Identifier: Apache-2.0
use crate::metadata::{read_token_file, MetadataProvider};
use chrono::{DateTime, Utc};
use munarium_matrix_adapter::Result;
use munarium_matrix_core::Refusal;
use munarium_matrix_types::{assets::EgressSpec, validate::is_dynamodb_region};
use reqwest::{
    dns::{Addrs, Name, Resolve, Resolving},
    header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE, HOST, RETRY_AFTER},
    Client, RequestBuilder, Response, StatusCode, Url,
};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    net::IpAddr,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::sync::Mutex;

const CONTENT: &str = "application/x-amz-json-1.0";
const RETRIES: u32 = 4;
const MAX_RETRY_DELAY: Duration = Duration::from_secs(25);

// Credential-bearing structures intentionally do not implement Debug or Display.
#[derive(Clone)]
pub(crate) struct Credentials {
    access: String,
    secret: String,
    token: Option<String>,
}

impl Credentials {
    fn new(access: String, secret: String, token: Option<String>) -> Result<Self> {
        if access.is_empty()
            || !access.bytes().all(|b| b.is_ascii_alphanumeric())
            || secret.is_empty()
            || !secret.bytes().all(|b| b.is_ascii_graphic())
            || token
                .as_ref()
                .is_some_and(|t| t.is_empty() || !t.bytes().all(|b| b.is_ascii_graphic()))
        {
            return Err(credential_error());
        }
        Ok(Self {
            access,
            secret,
            token,
        })
    }

    #[cfg(test)]
    pub(crate) fn local() -> Self {
        Self::new(
            "FictionalLocalKey".into(),
            "local-emulator-only".into(),
            None,
        )
        .unwrap()
    }
}

enum Provider {
    Static(Credentials),
    Web(Box<WebIdentity>),
    Metadata(Box<MetadataProvider>),
}

struct WebIdentity {
    url: Url,
    role: String,
    token_file: PathBuf,
    session_name: String,
    cache: Mutex<Option<SessionCredentials>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StsResponse {
    assume_role_with_web_identity_result: StsResult,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StsResult {
    credentials: SessionCredentials,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StsError {
    error: Option<StsErrorDetail>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StsErrorDetail {
    code: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct SessionCredentials {
    access_key_id: String,
    secret_access_key: String,
    #[serde(alias = "Token")]
    session_token: String,
    pub(crate) expiration: DateTime<Utc>,
}

impl Provider {
    fn from_env(
        region: &str,
        domain: &str,
        egress: &EgressSpec,
        lookup: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self> {
        let env = |name| {
            lookup(name)
                .map(|v| v.into_string().map_err(|_| credential_error()))
                .transpose()
        };
        let role = env("AWS_ROLE_ARN")?;
        let token = lookup("AWS_WEB_IDENTITY_TOKEN_FILE");
        if role.is_some() || token.is_some() {
            let role = role
                .filter(|r| !r.is_empty())
                .ok_or_else(credential_error)?;
            let token_file = token
                .filter(|t| !t.is_empty())
                .ok_or_else(credential_error)?
                .into();
            let session_name =
                env("AWS_ROLE_SESSION_NAME")?.unwrap_or_else(|| "munarium-matrix".into());
            let url = checked_endpoint(&format!("https://sts.{region}.{domain}/"), egress)?;
            return Ok(Self::Web(Box::new(WebIdentity {
                url,
                role,
                token_file,
                session_name,
                cache: Mutex::new(None),
            })));
        }
        let container_url = if let Some(relative) = env("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI")? {
            Some(MetadataProvider::ecs_url(&relative)?)
        } else {
            env("AWS_CONTAINER_CREDENTIALS_FULL_URI")?
        };
        if let Some(url) = container_url {
            let token_file = lookup("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE").map(PathBuf::from);
            let token = if token_file.is_none() {
                env("AWS_CONTAINER_AUTHORIZATION_TOKEN")?
            } else {
                None
            };
            return Ok(Self::Metadata(Box::new(MetadataProvider::container(
                &url, egress, token_file, token,
            )?)));
        }
        let access = env("AWS_ACCESS_KEY_ID")?;
        let secret = env("AWS_SECRET_ACCESS_KEY")?;
        let token = env("AWS_SESSION_TOKEN")?;
        if access.is_some() || secret.is_some() || token.is_some() {
            return Ok(Self::Static(Credentials::new(
                access.ok_or_else(credential_error)?,
                secret.ok_or_else(credential_error)?,
                token,
            )?));
        }
        if env("AWS_EC2_METADATA_DISABLED")?.is_some_and(|value| value.eq_ignore_ascii_case("true"))
        {
            return Err(credential_error());
        }
        Ok(Self::Metadata(Box::new(MetadataProvider::imds(egress)?)))
    }
}

pub(crate) fn credential_error() -> Refusal {
    Refusal::invalid(
        "credential_unresolved",
        "DynamoDB AWS credentials could not be resolved",
    )
}

impl WebIdentity {
    async fn credentials(&self, client: &Client) -> Result<Credentials> {
        let mut cache = self.cache.lock().await;
        let now = Utc::now();
        if let Some(c) = cache
            .as_ref()
            .filter(|c| c.expiration > now + chrono::TimeDelta::seconds(60))
        {
            return c.credentials();
        }
        let token = read_token_file(&self.token_file).await?;
        let fresh = self.exchange(client, &token).await?;
        if fresh.expiration <= Utc::now() {
            return Err(credential_error());
        }
        let credentials = fresh.credentials()?;
        *cache = Some(fresh);
        Ok(credentials)
    }

    async fn exchange(&self, client: &Client, token: &str) -> Result<SessionCredentials> {
        let request = client.post(self.url.clone()).form(&[
            ("Action", "AssumeRoleWithWebIdentity"),
            ("Version", "2011-06-15"),
            ("RoleArn", &self.role),
            ("RoleSessionName", &self.session_name),
            ("WebIdentityToken", token),
        ]);
        let bytes = credential_bytes(request, 128 * 1024, true).await?;
        let response: StsResponse =
            quick_xml::de::from_reader(bytes.as_slice()).map_err(|_| credential_error())?;
        Ok(response.assume_role_with_web_identity_result.credentials)
    }
}

impl SessionCredentials {
    pub(crate) fn credentials(&self) -> Result<Credentials> {
        Credentials::new(
            self.access_key_id.clone(),
            self.secret_access_key.clone(),
            Some(self.session_token.clone()),
        )
    }
}

pub(crate) struct Transport {
    region: String,
    url: Url,
    host: String,
    client: Client,
    provider: Result<Provider>,
}

#[derive(Clone, Copy)]
pub(crate) enum Operation {
    Describe,
    Scan,
}

impl Operation {
    fn target(self) -> &'static str {
        match self {
            Self::Describe => "DynamoDB_20120810.DescribeTable",
            Self::Scan => "DynamoDB_20120810.Scan",
        }
    }
}

impl Transport {
    pub(crate) fn aws(region: &str, egress: &EgressSpec) -> Result<Self> {
        if !is_dynamodb_region(region) {
            return Err(Refusal::not_covered(
                "DynamoDB needs a standard AWS region name",
            ));
        }
        let domain = if region.starts_with("cn-") {
            "amazonaws.com.cn"
        } else {
            "amazonaws.com"
        };
        let url = checked_endpoint(&format!("https://dynamodb.{region}.{domain}/"), egress)?;
        // Keep the transport available for capability refusals. A source call
        // still requires the configured provider to resolve successfully.
        let provider = Provider::from_env(region, domain, egress, |name| std::env::var_os(name));
        Self::new(region, url, egress, provider)
    }

    fn new(
        region: &str,
        url: Url,
        egress: &EgressSpec,
        provider: Result<Provider>,
    ) -> Result<Self> {
        munarium_matrix_adapter::install_crypto_provider();
        let host = url.authority();
        let mut builder = Client::builder()
            .use_rustls_tls()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15));
        if !egress.allow_private_ranges {
            builder = builder.dns_resolver(Arc::new(PublicDns));
        }
        Ok(Self {
            region: region.into(),
            host: host.into(),
            url,
            client: builder.build().map_err(|_| {
                Refusal::source_unavailable("cannot initialize DynamoDB HTTP transport")
            })?,
            provider,
        })
    }

    #[cfg(test)]
    pub(crate) fn local(url: &str, egress: &EgressSpec) -> Result<Self> {
        let url = checked_endpoint(url, egress)?;
        assert_eq!(url.host_str(), Some("127.0.0.1"));
        Self::new(
            "us-east-1",
            url,
            egress,
            Ok(Provider::Static(Credentials::local())),
        )
    }

    pub(crate) fn principal(&self) -> &'static str {
        match self.provider {
            Ok(Provider::Static(_)) => "aws-environment",
            Ok(Provider::Web(_)) => "aws-web-identity",
            Ok(Provider::Metadata(ref metadata)) => metadata.principal(),
            Err(_) => "aws-unresolved",
        }
    }

    pub(crate) async fn credentials(&self) -> Result<Credentials> {
        match self.provider.as_ref().map_err(Clone::clone)? {
            Provider::Static(c) => Ok(c.clone()),
            Provider::Web(w) => w.credentials(&self.client).await,
            Provider::Metadata(metadata) => metadata.credentials(&self.client).await,
        }
    }

    pub(crate) async fn call<T: DeserializeOwned>(
        &self,
        operation: Operation,
        body: &Value,
        credentials: &Credentials,
        max_bytes: usize,
    ) -> Result<(T, usize)> {
        let body = serde_json::to_vec(body)
            .map_err(|_| Refusal::not_covered("invalid DynamoDB request"))?;
        for retry in 0..=RETRIES {
            let headers = signed_headers(
                &self.host,
                &self.region,
                operation.target(),
                &body,
                credentials,
            )?;
            let response = self
                .client
                .post(self.url.clone())
                .headers(headers)
                .body(body.clone())
                .send()
                .await;
            let response = match response {
                Ok(response) => response,
                Err(error) if retry < RETRIES && (error.is_timeout() || error.is_connect()) => {
                    tokio::time::sleep(backoff(RetryKind::Transient, retry)?).await;
                    continue;
                }
                Err(error) if error.is_timeout() => {
                    return Err(Refusal::deadline_exceeded(
                        "DynamoDB HTTP request timed out",
                    ));
                }
                Err(_) => return Err(Refusal::source_unavailable("DynamoDB HTTP request failed")),
            };
            let status = response.status();
            if status.is_success() {
                let bytes = match read_bytes(response, max_bytes).await {
                    Err(error) if retry < RETRIES && error.code == "partial_result" => {
                        tokio::time::sleep(backoff(RetryKind::Transient, retry)?).await;
                        continue;
                    }
                    result => result?,
                };
                return Ok((
                    serde_json::from_slice(&bytes).map_err(|_| {
                        Refusal::partial_result("DynamoDB returned an invalid response")
                    })?,
                    bytes.len(),
                ));
            }
            let hints = RetryHints::from_headers(response.headers(), SystemTime::now());
            let error: Value = read_bytes(response, 64 * 1024)
                .await
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or(Value::Null);
            let code = error
                .get("__type")
                .or_else(|| error.get("code"))
                .and_then(Value::as_str)
                .and_then(|code| code.rsplit('#').next());
            if matches!(code, Some("AccessDenied" | "AccessDeniedException")) {
                return Err(Refusal::policy_denied(
                    "AWS denied access to the DynamoDB table",
                ));
            }
            let unavailable = || {
                Refusal::source_unavailable(format!("DynamoDB returned HTTP {}", status.as_u16()))
            };
            let Some(kind) = RetryKind::classify(status, code) else {
                return Err(unavailable());
            };
            if retry == RETRIES || hints.http.is_some_and(|delay| delay > MAX_RETRY_DELAY) {
                let after = hints.delay(Duration::from_secs(1));
                return Err(unavailable().with_retry_after(
                    after
                        .as_secs()
                        .saturating_add(u64::from(after.subsec_nanos() != 0)),
                ));
            }
            tokio::time::sleep(hints.delay(backoff(kind, retry)?)).await;
        }
        unreachable!("the last attempt always returns")
    }
}

enum RetryKind {
    Transient,
    Throttle,
}

impl RetryKind {
    fn classify(status: StatusCode, code: Option<&str>) -> Option<Self> {
        match code {
            Some(
                "ProvisionedThroughputExceededException"
                | "ThrottlingException"
                | "Throttling"
                | "RequestLimitExceeded"
                | "LimitExceededException"
                | "TooManyRequestsException",
            ) => Some(Self::Throttle),
            Some(
                "ValidationException"
                | "ResourceNotFoundException"
                | "AccessDenied"
                | "AccessDeniedException",
            ) => None,
            Some(
                "InternalServerError"
                | "InternalError"
                | "RequestTimeout"
                | "RequestTimeoutException"
                | "IDPCommunicationError",
            ) => Some(Self::Transient),
            _ if status == StatusCode::TOO_MANY_REQUESTS => Some(Self::Throttle),
            _ if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT => {
                Some(Self::Transient)
            }
            _ => None,
        }
    }
}

pub(crate) async fn credential_bytes(
    request: RequestBuilder,
    limit: usize,
    sts: bool,
) -> Result<Vec<u8>> {
    for retry in 0..3 {
        let response = request
            .try_clone()
            .ok_or_else(credential_error)?
            .send()
            .await;
        let (kind, hints) = match response {
            Ok(response) if response.status().is_success() => {
                return read_bytes(response, limit)
                    .await
                    .map_err(|_| credential_error());
            }
            Ok(response) => {
                let status = response.status();
                let hints = RetryHints::from_headers(response.headers(), SystemTime::now());
                let code = if sts {
                    read_bytes(response, limit)
                        .await
                        .ok()
                        .and_then(|body| {
                            quick_xml::de::from_reader::<_, StsError>(body.as_slice()).ok()
                        })
                        .and_then(|envelope| envelope.error?.code)
                } else {
                    None
                };
                if status == StatusCode::HTTP_VERSION_NOT_SUPPORTED {
                    return Err(credential_error());
                }
                (RetryKind::classify(status, code.as_deref()), hints)
            }
            Err(error) if error.is_timeout() || error.is_connect() => (
                Some(RetryKind::Transient),
                RetryHints {
                    http: None,
                    aws: None,
                },
            ),
            Err(_) => return Err(credential_error()),
        };
        let Some(kind) =
            kind.filter(|_| retry < 2 && hints.http.is_none_or(|delay| delay <= MAX_RETRY_DELAY))
        else {
            return Err(credential_error());
        };
        tokio::time::sleep(hints.delay(backoff(kind, retry).map_err(|_| credential_error())?))
            .await;
    }
    unreachable!("the last attempt always returns")
}

fn backoff(kind: RetryKind, attempt: u32) -> Result<Duration> {
    let base_ms = match kind {
        RetryKind::Transient => 25,
        RetryKind::Throttle => 1000,
    };
    let cap = (base_ms << attempt).min(20_000);
    let mut random = [0; 4];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| Refusal::source_unavailable("DynamoDB retry jitter unavailable"))?;
    Ok(Duration::from_millis(u64::from(
        u32::from_be_bytes(random) % (cap + 1),
    )))
}

struct RetryHints {
    http: Option<Duration>,
    aws: Option<Duration>,
}

impl RetryHints {
    fn from_headers(headers: &HeaderMap, now: SystemTime) -> Self {
        let header = |name| headers.get(name).and_then(|value| value.to_str().ok());
        let http = header(RETRY_AFTER.as_str()).and_then(|value| {
            let value = value.trim();
            value
                .parse::<u64>()
                .ok()
                .map(Duration::from_secs)
                .or_else(|| {
                    httpdate::parse_http_date(value)
                        .ok()
                        .map(|date| date.duration_since(now).unwrap_or_default())
                })
        });
        let aws = header("x-amz-retry-after")
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map(Duration::from_millis);
        Self { http, aws }
    }

    fn delay(&self, backoff: Duration) -> Duration {
        let aws_delay = self
            .aws
            .unwrap_or_default()
            .min(backoff + Duration::from_secs(5));
        backoff.max(aws_delay).max(self.http.unwrap_or_default())
    }
}

pub(crate) async fn read_bytes(mut response: Response, limit: usize) -> Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(Refusal::result_too_large(
            "DynamoDB response exceeds the batch byte limit",
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Refusal::partial_result("incomplete DynamoDB HTTP response"))?
    {
        if chunk.len() > limit - bytes.len() {
            return Err(Refusal::result_too_large(
                "DynamoDB response exceeds the batch byte limit",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn checked_endpoint(raw: &str, egress: &EgressSpec) -> Result<Url> {
    let url =
        Url::parse(raw).map_err(|_| Refusal::policy_denied("invalid DynamoDB AWS endpoint"))?;
    let host = check_endpoint_host(&url, egress)?;
    if url.path() != "/"
        || url.query().is_some()
        || (url.scheme() != "https" && !(cfg!(test) && host == "127.0.0.1"))
    {
        return Err(Refusal::policy_denied(
            "AWS endpoint is outside the DynamoDB egress policy",
        ));
    }
    Ok(url)
}

pub(crate) fn check_endpoint_host<'a>(url: &'a Url, egress: &EgressSpec) -> Result<&'a str> {
    let host = url
        .host_str()
        .filter(|host| egress.allow_hosts.iter().any(|allowed| allowed == host))
        .ok_or_else(|| {
            Refusal::policy_denied("AWS endpoint is outside the DynamoDB egress allowlist")
        })?;
    if url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || (!egress.allow_private_ranges
            && host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| !public(ip)))
    {
        return Err(Refusal::policy_denied(
            "AWS endpoint is outside the DynamoDB egress policy",
        ));
    }
    Ok(host)
}

struct PublicDns;

impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|addr| public(addr.ip()))
                .collect::<Vec<_>>();
            if addresses.is_empty() {
                return Err(
                    std::io::Error::other("DynamoDB egress DNS has no public address").into(),
                );
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, _, _] = ip.octets();
            a != 0
                && a < 224
                && !(a == 100 && (64..128).contains(&b))
                && !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
        }
        IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or_else(
            || ip.segments()[0] & 0xe000 == 0x2000,
            |ip| public(IpAddr::V4(ip)),
        ),
    }
}

fn signed_headers(
    host: &str,
    region: &str,
    target: &str,
    body: &[u8],
    credentials: &Credentials,
) -> Result<HeaderMap> {
    let timestamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let mut signed = BTreeMap::from([
        ("content-type", CONTENT),
        ("host", host),
        ("x-amz-date", &timestamp),
        ("x-amz-target", target),
    ]);
    if let Some(token) = &credentials.token {
        signed.insert("x-amz-security-token", token);
    }
    let (names, signature) = sign(
        region,
        "dynamodb",
        &timestamp,
        &signed,
        body,
        &credentials.secret,
    );
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{}/{region}/dynamodb/aws4_request, SignedHeaders={names}, Signature={signature}",
        credentials.access, &timestamp[..8],
    );
    let mut headers = HeaderMap::new();
    for (name, value) in signed {
        let mut value = HeaderValue::from_str(value).map_err(|_| credential_error())?;
        value.set_sensitive(name == "x-amz-security-token");
        headers.insert(HeaderName::from_static(name), value);
    }
    debug_assert!(headers.contains_key(HOST) && headers.contains_key(CONTENT_TYPE));
    let mut authorization =
        HeaderValue::from_str(&authorization).map_err(|_| credential_error())?;
    authorization.set_sensitive(true);
    headers.insert(AUTHORIZATION, authorization);
    Ok(headers)
}

/// Fixed POST / with an empty query. The callers supply unique, already
/// normalized header names and single-valued ASCII headers.
fn sign(
    region: &str,
    service: &str,
    timestamp: &str,
    headers: &BTreeMap<&str, &str>,
    body: &[u8],
    secret: &str,
) -> (String, String) {
    let date = &timestamp[..8];
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let names = headers.keys().copied().collect::<Vec<_>>().join(";");
    let mut canonical = String::from("POST\n/\n\n");
    for (name, value) in headers {
        canonical.push_str(name);
        canonical.push(':');
        canonical.push_str(value);
        canonical.push('\n');
    }
    canonical.push_str(&format!("\n{names}\n{}", hex::encode(Sha256::digest(body))));
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{timestamp}\n{scope}\n{}",
        hex::encode(Sha256::digest(canonical.as_bytes())),
    );
    let mac = |key: &[u8], message: &str| {
        hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), message.as_bytes())
    };
    let date_key = mac(format!("AWS4{secret}").as_bytes(), date);
    let region_key = mac(date_key.as_ref(), region);
    let service_key = mac(region_key.as_ref(), service);
    let signing_key = mac(service_key.as_ref(), "aws4_request");
    let signature = mac(signing_key.as_ref(), &to_sign);
    (names, hex::encode(signature.as_ref()))
}

#[cfg(test)]
pub(crate) async fn seed_local(url: &str, target: &str, body: Value) -> bool {
    let url = Url::parse(url).unwrap();
    assert_eq!(url.host_str(), Some("127.0.0.1"));
    let host = url.authority();
    let body = serde_json::to_vec(&body).unwrap();
    let headers = signed_headers(host, "us-east-1", target, &body, &Credentials::local()).unwrap();
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap()
        .post(url)
        .headers(headers)
        .body(body)
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Bytes, http::StatusCode, routing::post, Router};

    #[test]
    fn retry_honors_http_date_and_bounds_the_aws_millisecond_hint() {
        let now = httpdate::parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT").unwrap();
        let backoff = Duration::from_millis(25);
        let mut headers = HeaderMap::new();
        headers.insert(
            RETRY_AFTER,
            HeaderValue::from_static("Sun, 06 Nov 1994 08:49:39 GMT"),
        );
        headers.insert("x-amz-retry-after", HeaderValue::from_static("17"));
        assert_eq!(
            RetryHints::from_headers(&headers, now).delay(backoff),
            Duration::from_secs(2)
        );
        headers.remove(RETRY_AFTER);
        headers.insert("x-amz-retry-after", HeaderValue::from_static("8000"));
        assert_eq!(
            RetryHints::from_headers(&headers, now).delay(backoff),
            Duration::from_millis(5025)
        );
    }

    #[test]
    fn configured_web_identity_takes_precedence_and_sts_requires_its_own_host() {
        let egress = EgressSpec {
            allow_hosts: vec![
                "dynamodb.us-east-1.amazonaws.com".into(),
                "sts.us-east-1.amazonaws.com".into(),
                "169.254.170.2".into(),
                "169.254.169.254".into(),
            ],
            allow_private_ranges: true,
        };
        let mut credentials = BTreeMap::from([
            ("AWS_ACCESS_KEY_ID", "FictionalAccess"),
            ("AWS_SECRET_ACCESS_KEY", "fictional-secret"),
        ]);
        let select = |inputs: &BTreeMap<&str, &str>, egress| {
            Provider::from_env("us-east-1", "amazonaws.com", egress, |name| {
                inputs.get(name).map(OsString::from)
            })
        };
        let denied = EgressSpec::default();
        assert!(matches!(
            select(&credentials, &egress),
            Ok(Provider::Static(_))
        ));
        credentials.insert("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", "/fictional");
        credentials.insert(
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
            "https://example.com/ignored",
        );
        assert!(
            matches!(select(&credentials, &egress), Ok(Provider::Metadata(m)) if m.principal() == "aws-container-role")
        );
        assert!(matches!(select(&credentials, &denied), Err(r) if r.code == "policy_denied"));
        credentials.insert("AWS_ROLE_ARN", "fictional-role");
        assert!(
            matches!(select(&credentials, &egress), Err(r) if r.code == "credential_unresolved")
        );
        credentials.insert("AWS_WEB_IDENTITY_TOKEN_FILE", "fictional.jwt");
        assert!(matches!(
            select(&credentials, &egress),
            Ok(Provider::Web(_))
        ));
        assert!(matches!(select(&credentials, &denied), Err(r) if r.code == "policy_denied"));
        let mut no_credentials = BTreeMap::new();
        assert!(
            matches!(select(&no_credentials, &egress), Ok(Provider::Metadata(m)) if m.principal() == "aws-imdsv2-role")
        );
        assert!(matches!(select(&no_credentials, &denied), Err(r) if r.code == "policy_denied"));
        no_credentials.insert("AWS_EC2_METADATA_DISABLED", "true");
        assert!(
            matches!(select(&no_credentials, &egress), Err(r) if r.code == "credential_unresolved")
        );
    }

    #[test]
    fn signing_matches_two_aws_post_vectors() {
        // aws-c-auth's post-vanilla and post-header-value-case fixtures.
        let mut headers = BTreeMap::from([
            ("host", "example.amazonaws.com"),
            ("x-amz-date", "20150830T123600Z"),
        ]);
        let expected = [
            "5da7c1a2acd57cee7505fc6676e4e544621c30862966e37dddb68e92efbe5d6b",
            "cdbc9802e29d2942e5e10b5bccfdd67c5f22c7c4e8ae67b53629efa58b974b7d",
        ];
        for expected in expected {
            let (_, actual) = sign(
                "us-east-1",
                "service",
                "20150830T123600Z",
                &headers,
                b"",
                "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            );
            assert_eq!(actual, expected);
            headers.insert("my-header1", "VALUE1");
        }
    }

    #[test]
    fn signed_request_marks_session_and_authorization_headers_sensitive() {
        let creds = Credentials::new(
            "ExampleIdentifier".into(),
            "fictional-secret".into(),
            Some("fictional-session".into()),
        )
        .unwrap();
        let headers = signed_headers(
            "example.com",
            "us-east-1",
            Operation::Scan.target(),
            b"{}",
            &creds,
        )
        .unwrap();
        assert_eq!(headers["x-amz-security-token"], "fictional-session");
        let auth = &headers[AUTHORIZATION];
        assert!(auth
            .to_str()
            .unwrap()
            .contains("x-amz-security-token;x-amz-target"));
        assert!(auth.is_sensitive() && headers["x-amz-security-token"].is_sensitive());
        let debug = format!("{headers:?}");
        for secret in ["ExampleIdentifier", "fictional-secret", "fictional-session"] {
            assert!(!debug.contains(secret));
        }
    }

    #[tokio::test]
    async fn web_identity_uses_an_unsigned_query_form_and_decodes_sts_xml() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let retry = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(async move {
            axum::serve(listener, Router::new().route("/", post(move |headers: HeaderMap, body: Bytes| {
                let retry = retry.clone();
                async move {
                assert!(!headers.contains_key(AUTHORIZATION));
                let mut form = Url::parse("http://127.0.0.1/").unwrap();
                form.set_query(Some(std::str::from_utf8(&body).unwrap()));
                let fields = form.query_pairs().into_owned().collect::<BTreeMap<_, _>>();
                assert_eq!(fields["Action"], "AssumeRoleWithWebIdentity");
                assert_eq!(fields["Version"], "2011-06-15");
                assert_eq!(fields["RoleArn"], "fictional-role");
                assert_eq!(fields["RoleSessionName"], "fictional-session");
                if fields["WebIdentityToken"] == "fictional-jwt" && !retry.swap(true, Ordering::SeqCst) {
                    (StatusCode::BAD_REQUEST, "<ErrorResponse><Error><Code>IDPCommunicationError</Code></Error></ErrorResponse>")
                } else if fields["WebIdentityToken"] == "fictional-jwt" {
                    (StatusCode::OK, r#"<AssumeRoleWithWebIdentityResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/"><AssumeRoleWithWebIdentityResult><Credentials><AccessKeyId>FictionalKey</AccessKeyId><SecretAccessKey>fictional-secret</SecretAccessKey><SessionToken>fictional-temporary-token</SessionToken><Expiration>2099-01-01T00:00:00Z</Expiration></Credentials></AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>"#)
                } else {
                    (StatusCode::BAD_REQUEST, "fictional-jwt-rejected")
                }
            }}))).await.unwrap()
        });
        let web = WebIdentity {
            url: Url::parse(&format!("http://{address}/")).unwrap(),
            role: "fictional-role".into(),
            token_file: PathBuf::new(),
            session_name: "fictional-session".into(),
            cache: Mutex::new(None),
        };
        let client = Client::builder().no_proxy().build().unwrap();
        let creds = web
            .exchange(&client, "fictional-jwt")
            .await
            .unwrap()
            .credentials()
            .unwrap();
        assert_eq!(creds.token.as_deref(), Some("fictional-temporary-token"));
        let err = web
            .exchange(&client, "fictional-jwt-rejected")
            .await
            .err()
            .unwrap();
        assert_eq!(err.code, "credential_unresolved");
        assert!(!format!("{err} {err:?}").contains("fictional-jwt-rejected"));
        task.abort();
    }
}
