// SPDX-License-Identifier: Apache-2.0

use std::{fs, path::PathBuf};

use ring::rand::{SecureRandom, SystemRandom};

use super::*;
use crate::auth::Secret;

struct ProjectedToken(PathBuf);

impl ProjectedToken {
    fn create() -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/objstore-tests");
        fs::create_dir_all(&dir).unwrap();
        let mut nonce = [0; 16];
        SystemRandom::new().fill(&mut nonce).unwrap();
        let path = dir.join(hex::encode(nonce));
        fs::write(&path, MARKER).unwrap();
        Self(path)
    }
}

#[tokio::test]
async fn azure_hosted_managed_identity_uses_the_platform_header_and_2019_api() {
    let header_file = ProjectedToken::create();
    let kind = Kind::AzBlob;
    let reply = |bearer| {
        ScriptedResponse::json(serde_json::json!({
            "access_token": bearer,
            "expires_on": (Utc::now() + chrono::Duration::hours(1)).timestamp().to_string(),
            "resource": "https://storage.azure.com/", "token_type": "Bearer",
        }))
    };
    let fake = FakeHttp::start([
        reply("fictional-old-bearer"),
        vendor_error(kind, StatusCode::UNAUTHORIZED, "AuthenticationFailed"),
        reply("fictional-new-bearer"),
        listing(kind, &[], None),
    ])
    .await;
    let token = AzureToken::Managed {
        endpoint: fake.base_url.join("MSI/token").unwrap(),
        client_id: Some("fixture-managed-client".into()),
        identity_header: Some(Secret::File(header_file.0.clone())),
    };
    let builder = MicrosoftAzureBuilder::new()
        .with_account("matrixfixture")
        .with_container_name(BUCKET)
        .with_endpoint(root(&fake));
    let connector = identity_source(
        kind,
        &fake,
        token.route(),
        Box::new(move |wire| {
            let credentials = Credentials::new(wire.clone(), token.clone());
            Ok(Arc::new(
                builder
                    .clone()
                    .with_http_connector(wire)
                    .with_credentials(credentials)
                    .build()?,
            ))
        }),
    );
    connector.probe().await.unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 4);
    for index in [0, 2] {
        let request = &calls[index];
        let endpoint = fake.base_url.join(&request.path_and_query).unwrap();
        assert_eq!(request.method, Method::GET);
        assert_eq!(endpoint.path(), "/MSI/token");
        let query: BTreeMap<_, _> = endpoint.query_pairs().collect();
        assert_eq!(query["api-version"], "2019-08-01");
        assert_eq!(query["resource"], "https://storage.azure.com/");
        assert_eq!(query["client_id"], "fixture-managed-client");
        assert_eq!(request.headers["x-identity-header"], MARKER);
        assert!(!request.headers.contains_key("metadata"));
    }
    for (index, bearer) in [(1, "fictional-old-bearer"), (3, "fictional-new-bearer")] {
        position(&calls[index], kind);
        assert_eq!(
            calls[index].headers[header::AUTHORIZATION],
            format!("Bearer {bearer}")
        );
        assert!(!calls[index].headers.contains_key("x-identity-header"));
    }
}

#[tokio::test]
async fn ecs_container_credentials_need_no_injected_authorization_header() {
    let kind = Kind::S3;
    let fake = FakeHttp::start([
        ScriptedResponse::json(serde_json::json!({
            "AccessKeyId": "fixture-access-id", "SecretAccessKey": "fixture-example-only",
            "Token": "fictional-session-credential",
            "Expiration": (Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        })),
        listing(kind, &[], None),
    ])
    .await;
    let auth = AwsIdentity::Container {
        endpoint: fake.base_url.join("v2/credentials/fictional-task").unwrap(),
        authorization: None,
    };
    let builder = AmazonS3Builder::new()
        .with_bucket_name(BUCKET)
        .with_region("us-east-1")
        .with_endpoint(root(&fake))
        .with_allow_http(true);
    let connector = identity_source(
        kind,
        &fake,
        auth.route(),
        Box::new(move |wire| Ok(Arc::new(auth.configure(builder.clone(), wire).build()?))),
    );
    connector.probe().await.unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].path_and_query, "/v2/credentials/fictional-task");
    assert_eq!(calls[0].method, Method::GET);
    assert!(!calls[0].headers.contains_key(header::AUTHORIZATION));
    position(&calls[1], kind);
    assert_eq!(
        calls[1].headers["x-amz-security-token"],
        "fictional-session-credential"
    );
}

#[tokio::test]
async fn token_transports_check_allow_hosts_before_sending_any_request() {
    use object_store::client::HttpService;

    let fake = FakeHttp::start([]).await;
    let data = fake.base_url.join(BUCKET).unwrap();
    let mut blocked = fake.base_url.join("v1/token").unwrap();
    blocked.set_host(Some("127.0.0.2")).unwrap();
    let imds = blocked.join("/latest/api/token").unwrap();
    for (route, endpoint, method) in [
        (
            AuthRoute::Get(blocked.clone()),
            blocked.clone(),
            Method::GET,
        ),
        (
            AuthRoute::GetExact(blocked.clone()),
            blocked.clone(),
            Method::GET,
        ),
        (
            AuthRoute::Post(blocked.clone()),
            blocked.clone(),
            Method::POST,
        ),
        (AuthRoute::AwsImds(blocked.clone()), imds, Method::PUT),
    ] {
        let wire = Wire::new(Kind::Gcs, data.clone(), route, vec!["127.0.0.1".into()]).unwrap();
        let request = http::Request::builder()
            .uri(endpoint.as_str())
            .method(method)
            .body(object_store::client::HttpRequestBody::empty())
            .unwrap();
        let error = wire.call(request).await.unwrap_err();
        assert_eq!(Failure::from_http(error).document(), DocError::OutOfScope);
    }
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn malformed_expired_and_denied_tokens_do_not_reach_the_data_endpoint() {
    let kind = Kind::Gcs;
    for (reply, expected) in [
        (
            vendor_error(kind, StatusCode::FORBIDDEN, "PermissionDenied"),
            DocError::Denied,
        ),
        (
            ScriptedResponse::json(serde_json::json!({ "error": MARKER })),
            DocError::Invalid,
        ),
        (
            ScriptedResponse::json(
                serde_json::json!({ "access_token": MARKER, "expires_in": 0, "token_type": "Bearer" }),
            ),
            DocError::Denied,
        ),
        (
            ScriptedResponse::json(
                serde_json::json!({ "access_token": MARKER, "expires_in": 500, "token_type": "Basic" }),
            ),
            DocError::Denied,
        ),
    ] {
        let fake = FakeHttp::start([reply]).await;
        let endpoint = fake
            .base_url
            .join("computeMetadata/v1/instance/service-accounts/default/token")
            .unwrap();
        let connector = open(
            kind,
            &fake.base_url,
            &["127.0.0.1"],
            Some(GoogleToken::Metadata(endpoint)),
            None,
            None,
        );
        assert_eq!(connector.probe().await.unwrap_err(), expected);
        let calls = fake.requests();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].path_and_query.starts_with("/computeMetadata/"));
        assert!(!format!("{connector:?} {calls:?} {expected}").contains(MARKER));
    }
}

#[tokio::test]
async fn bearer_without_expiry_is_used_for_one_request() {
    let kind = Kind::Gcs;
    let token = || ScriptedResponse::json(serde_json::json!({ "access_token": MARKER }));
    let fake = FakeHttp::start([
        token(),
        listing(kind, &[], None),
        token(),
        listing(kind, &[], None),
    ])
    .await;
    let endpoint = fake
        .base_url
        .join("computeMetadata/v1/instance/service-accounts/default/token")
        .unwrap();
    let connector = open(
        kind,
        &fake.base_url,
        &["127.0.0.1"],
        Some(GoogleToken::Metadata(endpoint)),
        None,
        None,
    );
    connector.probe().await.unwrap();
    connector.probe().await.unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 4);
    for index in [0, 2] {
        assert!(calls[index].path_and_query.starts_with("/computeMetadata/"));
        assert_eq!(
            calls[index + 1].headers[header::AUTHORIZATION],
            format!("Bearer {MARKER}")
        );
    }
}

#[tokio::test]
async fn projected_token_file_failures_stop_before_network_requests() {
    let token = ProjectedToken::create();
    let kind = Kind::Gcs;
    let fake = FakeHttp::start([]).await;
    for (file, contents, expected) in [
        (token.0.with_extension("missing"), None, DocError::Denied),
        (
            token.0.clone(),
            Some(vec![0; wire::MAX_AUTH_BYTES + 1]),
            DocError::TooLarge,
        ),
        (token.0.clone(), Some(vec![0xff]), DocError::Invalid),
    ] {
        if let Some(contents) = contents {
            tokio::fs::write(&file, contents).await.unwrap();
        }
        let auth = GoogleToken::Federation {
            endpoint: fake.base_url.join("v1/token").unwrap(),
            audience: "//iam.googleapis.com/projects/000000000000/locations/global/workloadIdentityPools/fixture/providers/oidc".into(),
            subject_token_file: file,
        };
        let connector = open(kind, &fake.base_url, &["127.0.0.1"], Some(auth), None, None);
        assert_eq!(connector.probe().await.unwrap_err(), expected);
    }
    assert!(fake.requests().is_empty());
}

impl Drop for ProjectedToken {
    fn drop(&mut self) {
        fs::remove_file(&self.0).expect("remove the disposable projected-token file");
    }
}

fn root(fake: &FakeHttp) -> String {
    fake.base_url.as_str().trim_end_matches('/').to_owned()
}

fn identity_source(
    kind: Kind,
    fake: &FakeHttp,
    route: AuthRoute,
    factory: Box<OpenStore>,
) -> ObjectDocumentSource {
    ObjectDocumentSource::open(
        kind,
        fake.base_url.join(BUCKET).unwrap(),
        route,
        "fixture/source".into(),
        PREFIX.into(),
        vec!["127.0.0.1".into()],
        "fixture-class".into(),
        factory,
    )
    .unwrap()
}

fn form(call: &RecordedRequest) -> BTreeMap<String, String> {
    assert_eq!(call.method, Method::POST);
    assert_eq!(
        call.headers[header::CONTENT_TYPE],
        "application/x-www-form-urlencoded"
    );
    assert!(!call.path_and_query.contains('?'));
    let mut url = Url::parse("https://example.com").unwrap();
    url.set_query(Some(std::str::from_utf8(&call.body).unwrap()));
    url.query_pairs().into_owned().collect()
}

#[tokio::test]
async fn azure_workload_identity_requests_only_the_storage_resource() {
    let token_file = ProjectedToken::create();
    let kind = Kind::AzBlob;
    let fake = FakeHttp::start([
        ScriptedResponse::json(serde_json::json!({
            "access_token": "fictional-storage-bearer", "expires_in": 3600, "token_type": "Bearer",
        })),
        listing(kind, &[], None),
    ])
    .await;
    let tenant = "fixture-tenant";
    let token = AzureToken::Federated {
        endpoint: fake
            .base_url
            .join(&format!("{tenant}/oauth2/v2.0/token"))
            .unwrap(),
        client_id: "fixture-client".into(),
        token_file: token_file.0.clone(),
    };
    let builder = MicrosoftAzureBuilder::new()
        .with_account("matrixfixture")
        .with_container_name(BUCKET)
        .with_endpoint(root(&fake));
    let connector = identity_source(
        kind,
        &fake,
        token.route(),
        Box::new(move |wire| {
            let credentials = Credentials::new(wire.clone(), token.clone());
            Ok(Arc::new(
                builder
                    .clone()
                    .with_http_connector(wire)
                    .with_credentials(credentials)
                    .build()?,
            ))
        }),
    );
    connector.probe().await.unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].path_and_query, "/fixture-tenant/oauth2/v2.0/token");
    let request = form(&calls[0]);
    assert_eq!(request["grant_type"], "client_credentials");
    assert_eq!(request["scope"], "https://storage.azure.com/.default");
    assert_eq!(request["client_id"], "fixture-client");
    assert_eq!(
        request["client_assertion_type"],
        "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"
    );
    assert_eq!(request["client_assertion"], MARKER);
    position(&calls[1], kind);
    assert_eq!(
        calls[1].headers[header::AUTHORIZATION],
        "Bearer fictional-storage-bearer"
    );
    assert!(!format!("{connector:?} {calls:?}").contains(MARKER));
}

#[tokio::test]
async fn s3_web_identity_exchanges_the_projected_token_in_a_form() {
    let token_file = ProjectedToken::create();
    let kind = Kind::S3;
    let expire = (Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    let sts_reply = |session| {
        xml(StatusCode::OK, format!(
        "<AssumeRoleWithWebIdentityResponse xmlns=\"https://sts.amazonaws.com/doc/2011-06-15/\"><AssumeRoleWithWebIdentityResult><Credentials><AccessKeyId>fixture-access-id</AccessKeyId><SecretAccessKey>fixture-example-only</SecretAccessKey><SessionToken>{session}</SessionToken><Expiration>{expire}</Expiration></Credentials></AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>"
    ))
    };
    let fake = FakeHttp::start([
        sts_reply("fictional-session-credential"),
        listing(kind, &[], None),
        vendor_error(kind, StatusCode::BAD_REQUEST, "ExpiredToken"),
        sts_reply("fictional-renewed-session"),
        listing(kind, &[], None),
    ])
    .await;
    let role = "arn:aws:iam::000000000000:role/fixture-reader";
    let auth = AwsIdentity::Web {
        endpoint: fake.base_url.clone(),
        file: token_file.0.clone(),
        role: role.into(),
        session: "fixture-session".into(),
    };
    let builder = AmazonS3Builder::new()
        .with_bucket_name(BUCKET)
        .with_region("us-east-1")
        .with_endpoint(root(&fake))
        .with_allow_http(true);
    let connector = identity_source(
        kind,
        &fake,
        auth.route(),
        Box::new(move |wire| Ok(Arc::new(auth.configure(builder.clone(), wire).build()?))),
    );
    connector.probe().await.unwrap();
    tokio::fs::write(&token_file.0, "fictional-rotated-projection")
        .await
        .unwrap();
    connector.probe().await.unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 5);
    assert_eq!(calls[0].path_and_query, "/");
    let request = form(&calls[0]);
    assert_eq!(request["Action"], "AssumeRoleWithWebIdentity");
    assert_eq!(request["RoleArn"], role);
    assert_eq!(request["WebIdentityToken"], MARKER);
    assert_eq!(request["Version"], "2011-06-15");
    assert!(!request.contains_key("Policy"));
    position(&calls[1], kind);
    assert_eq!(
        calls[1].headers["x-amz-security-token"],
        "fictional-session-credential"
    );
    assert!(calls[1].body.is_empty());
    position(&calls[2], kind);
    assert_eq!(
        calls[2].headers["x-amz-security-token"],
        "fictional-session-credential"
    );
    assert_eq!(
        form(&calls[3])["WebIdentityToken"],
        "fictional-rotated-projection"
    );
    position(&calls[4], kind);
    assert_eq!(
        calls[4].headers["x-amz-security-token"],
        "fictional-renewed-session"
    );
    assert!(!format!("{connector:?} {calls:?}").contains(MARKER));
}

#[tokio::test]
async fn s3_container_authorization_stays_at_the_credential_endpoint() {
    let token_file = ProjectedToken::create();
    let kind = Kind::S3;
    let fake = FakeHttp::start([
        ScriptedResponse::json(serde_json::json!({
            "AccessKeyId": "fixture-access-id", "SecretAccessKey": "fixture-example-only",
            "Token": "fictional-session-credential",
            "Expiration": (Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        })),
        listing(kind, &[], None),
    ])
    .await;
    let auth = AwsIdentity::Container {
        endpoint: fake.base_url.join("v1/credentials?task=fixture").unwrap(),
        authorization: Some(Secret::File(token_file.0.clone())),
    };
    let builder = AmazonS3Builder::new()
        .with_bucket_name(BUCKET)
        .with_region("us-east-1")
        .with_endpoint(root(&fake))
        .with_allow_http(true);
    let connector = identity_source(
        kind,
        &fake,
        auth.route(),
        Box::new(move |wire| Ok(Arc::new(auth.configure(builder.clone(), wire).build()?))),
    );
    connector.probe().await.unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].method, Method::GET);
    assert_eq!(calls[0].path_and_query, "/v1/credentials?task=fixture");
    assert_eq!(calls[0].headers[header::AUTHORIZATION], MARKER);
    position(&calls[1], kind);
    assert_eq!(
        calls[1].headers["x-amz-security-token"],
        "fictional-session-credential"
    );
    assert_ne!(calls[1].headers[header::AUTHORIZATION], MARKER);
}

#[tokio::test]
async fn gcs_federation_requests_a_read_only_storage_scope() {
    let token_file = ProjectedToken::create();
    let kind = Kind::Gcs;
    let fake = FakeHttp::start([
        google_token("fictional-federated-bearer"),
        listing(kind, &[], None),
    ])
    .await;
    let audience = "//iam.googleapis.com/projects/000000000000/locations/global/workloadIdentityPools/fixture/providers/oidc";
    let auth = GoogleToken::Federation {
        endpoint: fake.base_url.join("v1/token").unwrap(),
        audience: audience.into(),
        subject_token_file: token_file.0.clone(),
    };
    let connector = open(kind, &fake.base_url, &["127.0.0.1"], Some(auth), None, None);
    connector.probe().await.unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].path_and_query, "/v1/token");
    let request = form(&calls[0]);
    assert_eq!(
        request["grant_type"],
        "urn:ietf:params:oauth:grant-type:token-exchange"
    );
    assert_eq!(
        request["scope"],
        "https://www.googleapis.com/auth/devstorage.read_only"
    );
    assert_eq!(request["audience"], audience);
    assert_eq!(request["subject_token"], MARKER);
    assert!(!calls[0].headers.contains_key(header::AUTHORIZATION));
    position(&calls[1], kind);
    assert_eq!(
        calls[1].headers[header::AUTHORIZATION],
        "Bearer fictional-federated-bearer"
    );
    assert!(!format!("{connector:?} {calls:?}").contains(MARKER));
}
