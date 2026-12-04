// SPDX-License-Identifier: Apache-2.0
mod support;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use munarium_matrix_adapter::{BoundParameters, ReadMode, SourceAdapter};
use munarium_matrix_adapter_cosmos::CosmosAdapter;
use munarium_matrix_core::checkpoint::SyncMode;
use serde_json::{json, Value};
use support::{fictional_key, identity, limits, source, start, CONTAINER, DATABASE};

const ROW_HIGH: &str = r#"{"p0":"z","p1":"west","p2":200,"p3":9007199254740993,"p4":0.1234567890123456789012345678,"p5":null}"#;
const ROW_LOW: &str =
    r#"{"p0":"a","p1":"east","p2":100,"p3":-9007199254740993,"p4":1.2e-2,"p5":true}"#;
const PAGE_TOKEN: &str = r#"[{"token":"opaque-page","range":{"min":"","max":"FF"}}]"#;
const SESSION_TOKEN: &str = "0:-1#42";

struct Reply {
    status: StatusCode,
    body: String,
    continuation: Option<&'static str>,
    retry_after: Option<&'static str>,
}

impl Reply {
    fn page(rows: &[&str], continuation: Option<&'static str>) -> Self {
        Self {
            status: StatusCode::OK,
            body: format!(
                r#"{{"_rid":"fixture","Documents":[{}],"_count":{}}}"#,
                rows.join(","),
                rows.len()
            ),
            continuation,
            retry_after: None,
        }
    }

    fn throttled(delay: &'static str) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            body: r#"{"code":"TooManyRequests"}"#.into(),
            continuation: None,
            retry_after: Some(delay),
        }
    }
}

#[derive(Clone, Default)]
struct FixtureState(Arc<Mutex<(VecDeque<Reply>, Vec<Request>)>>);

struct Request {
    body: Value,
    headers: HeaderMap,
    at: Instant,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }
}

async fn metadata(headers: HeaderMap) -> impl IntoResponse {
    assert!(headers.contains_key("authorization"));
    assert_eq!(headers["x-ms-version"], "2018-12-31");
    assert!(!headers.contains_key("x-ms-documentdb-isquery"));
    Json(json!({"id":CONTAINER,"partitionKey":{"paths":["/region"],"kind":"Hash","version":2}}))
}

async fn query(
    State(state): State<FixtureState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut log = state.0.lock().unwrap();
    assert_eq!(headers["content-type"], "application/query+json");
    assert_eq!(headers["x-ms-documentdb-isquery"], "true");
    assert!(headers.contains_key("x-ms-date"));
    let authorization = headers["authorization"].to_str().unwrap();
    assert!(authorization.starts_with("type%3Dmaster%26ver%3D1.0%26sig%3D"));
    log.1.push(Request {
        headers,
        body,
        at: Instant::now(),
    });
    let reply = log.0.pop_front().expect("an expected fixture request");
    let mut response = (
        reply.status,
        [("content-type", "application/json")],
        reply.body,
    )
        .into_response();
    let headers = response.headers_mut();
    headers.insert("x-ms-session-token", SESSION_TOKEN.parse().unwrap());
    if let Some(continuation) = reply.continuation {
        headers.insert("x-ms-continuation", continuation.parse().unwrap());
    }
    if let Some(delay) = reply.retry_after {
        headers.insert("x-ms-retry-after-ms", delay.parse().unwrap());
    }
    response
}

struct Fixture {
    state: FixtureState,
    origin: String,
    task: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn open(replies: Vec<Reply>) -> Self {
        let state = FixtureState(Arc::new(Mutex::new((replies.into(), vec![]))));
        let path = format!("/dbs/{DATABASE}/colls/{CONTAINER}");
        let app = Router::new()
            .route(&path, get(metadata))
            .route(&format!("{path}/docs"), post(query))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            state,
            origin,
            task,
        }
    }

    fn requests(&self) -> Vec<Request> {
        let mut log = self.state.0.lock().unwrap();
        assert!(log.0.is_empty(), "all expected responses were served");
        std::mem::take(&mut log.1)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn cross_partition_watermark_drains_empty_pages_and_retries_without_advancing_early() {
    let fixture = Fixture::open(vec![
        Reply::page(&[], Some(PAGE_TOKEN)),
        Reply::throttled("30"),
        Reply::page(&[ROW_HIGH, ROW_LOW], None),
        Reply::page(&[], None),
    ])
    .await;
    let source = source(&fixture.origin, false);
    let adapter = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let sync = source.spec.sync.unwrap();
    let wm = ReadMode::watermark(sync.watermark.as_ref().unwrap());
    let batch = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            wm,
            &identity(),
            limits(),
        )
        .await
        .unwrap();
    assert_eq!(batch.records.len(), 2);
    assert_eq!(batch.excluded, 0);
    assert_eq!(batch.snapshot_marker, None);
    assert_eq!(batch.records[0].row_key, "z~west");
    assert_eq!(
        batch.records[0].cells[3].canonical_text().as_deref(),
        Some("9007199254740993")
    );
    assert_eq!(
        batch.records[1].cells[3].canonical_text().as_deref(),
        Some("-9007199254740993")
    );
    assert_eq!(
        batch.records[0].cells[4].canonical_text().as_deref(),
        Some("0.1234567890123456789012345678")
    );
    assert_eq!(
        batch.records[1].cells[4].canonical_text().as_deref(),
        Some("0.0120000000000000000000000000")
    );
    assert!(batch.records[0].cells[5].is_null());
    let next = batch.next_checkpoint.unwrap();
    assert_eq!(next.watermark.as_deref(), Some("200"));
    assert_eq!(next.tie_break.as_deref(), Some("z"));
    assert!(next.event_position.is_none());
    let exhausted = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &next,
            wm,
            &identity(),
            limits(),
        )
        .await
        .unwrap();
    assert!(exhausted.records.is_empty() && exhausted.next_checkpoint.is_none());

    let requests = fixture.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(
        requests[0].body["query"],
        r#"SELECT c["id"] AS p0, c["region"] AS p1, c["_ts"] AS p2, c["units"] AS p3, c["amount"] AS p4, c["active"] AS p5 FROM c"#
    );
    assert_eq!(requests[0].body["parameters"], json!([]));
    for request in &requests {
        assert_eq!(
            request.header("x-ms-documentdb-query-enablecrosspartition"),
            Some("true")
        );
        assert!(request.header("x-ms-documentdb-partitionkey").is_none());
    }
    assert_eq!(requests[1].header("x-ms-continuation"), Some(PAGE_TOKEN));
    assert_eq!(requests[2].header("x-ms-continuation"), Some(PAGE_TOKEN));
    assert_eq!(
        requests[2].header("x-ms-session-token"),
        Some(SESSION_TOKEN)
    );
    assert_eq!(requests[1].body, requests[2].body);
    assert!(requests[2].at.duration_since(requests[1].at) >= Duration::from_millis(30));
    assert_eq!(
        requests[3].body["parameters"],
        json!([{"name":"@tieBreak","value":"z"},{"name":"@watermark","value":200}])
    );
    assert!(requests[3].body["query"]
        .as_str()
        .unwrap()
        .contains(r#"c["_ts"] > @watermark"#));
}

#[tokio::test]
async fn partition_read_uses_declared_order_and_binds_hostile_checkpoint_text() {
    let fixture = Fixture::open(vec![Reply::page(&[ROW_HIGH], None)]).await;
    let mut source = source(&fixture.origin, true);
    let sync = source.spec.sync.as_mut().unwrap();
    let spec = sync.watermark.as_mut().unwrap();
    spec.column = "region".into();
    spec.inclusive = true;
    let mut checkpoint = start();
    let position = r#"" OR true --"#;
    checkpoint.watermark = Some(position.into());
    checkpoint.tie_break = Some("a".into());
    let adapter = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let sync = source.spec.sync.unwrap();
    let batch = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &checkpoint,
            ReadMode::watermark(sync.watermark.as_ref().unwrap()),
            &identity(),
            limits(),
        )
        .await
        .unwrap();
    assert_eq!(
        batch.next_checkpoint.unwrap().watermark.as_deref(),
        Some("west")
    );
    let requests = fixture.requests();
    let request = &requests[0];
    assert_eq!(
        request.header("x-ms-documentdb-partitionkey"),
        Some(r#"["west"]"#)
    );
    assert!(request
        .header("x-ms-documentdb-query-enablecrosspartition")
        .is_none());
    let query = request.body["query"].as_str().unwrap();
    assert!(query.ends_with(r#"ORDER BY c["region"] ASC, c["id"] ASC"#));
    assert!(query.contains(r#"c["id"] >= @tieBreak"#));
    assert!(!query.contains(position));
    assert_eq!(request.body["parameters"][1]["value"], position);
}

#[tokio::test]
async fn names_missing_and_mismatched_attributes_and_refuses_mode_b() {
    let fixture = Fixture::open(vec![
        Reply::page(
            &[r#"{"p0":"z","p1":"west","p2":200,"p3":1,"p4":0.1}"#],
            None,
        ),
        Reply::page(
            &[r#"{"p0":"z","p1":"west","p2":200,"p3":{"amount":1},"p4":0.1,"p5":null}"#],
            None,
        ),
    ])
    .await;
    let source = source(&fixture.origin, true);
    let adapter = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let sync = source.spec.sync.unwrap();
    for attribute in ["active", "units"] {
        let refusal = adapter
            .read_batch(
                CONTAINER,
                &sync.projection,
                &start(),
                ReadMode::of(SyncMode::Snapshot),
                &identity(),
                limits(),
            )
            .await
            .unwrap_err();
        assert_eq!(refusal.code, "not_covered");
        assert!(refusal.message.contains(attribute));
    }
    assert!(!adapter.capabilities().query_contracts);
    assert!(adapter.capabilities().snapshot_marker.is_none());
    assert_eq!(
        adapter
            .execute(
                "SELECT * FROM c",
                &BoundParameters::default(),
                &identity(),
                limits()
            )
            .await
            .unwrap_err()
            .code,
        "not_covered"
    );
    let absent = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            ReadMode::of(SyncMode::Watermark),
            &identity(),
            limits(),
        )
        .await
        .unwrap_err();
    assert!(absent.message.contains("watermark"));
    fixture.requests();
}

#[tokio::test]
async fn refuses_incomplete_windows_and_bounds_throttling() {
    let fixture = Fixture::open(vec![
        Reply::page(&[ROW_HIGH], Some(PAGE_TOKEN)),
        Reply::page(&[ROW_LOW], None),
        Reply::throttled("0"),
        Reply::throttled("0"),
        Reply::throttled("0"),
        Reply::throttled("0"),
        Reply::throttled("9000"),
        Reply::page(&[], Some(PAGE_TOKEN)),
        Reply::page(&[], Some(PAGE_TOKEN)),
    ])
    .await;
    let source = source(&fixture.origin, false);
    let adapter = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let sync = source.spec.sync.unwrap();
    let mut limit = limits();
    limit.max_rows = 1;
    let read = ReadMode::of(SyncMode::Snapshot);
    let err = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            read,
            &identity(),
            limit,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "result_too_large");
    let err = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            read,
            &identity(),
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.retry_after_seconds, Some(0));
    let err = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            read,
            &identity(),
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.retry_after_seconds, Some(9));
    let err = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            read,
            &identity(),
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "partial_result");
    assert_eq!(fixture.requests().len(), 9);
}

#[tokio::test]
async fn schema_fingerprint_covers_scale_and_nullability() {
    let fixture = Fixture::open(vec![]).await;
    let mut source = source(&fixture.origin, true);
    let adapter = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let (posture, original) = adapter.introspect().await.unwrap();
    assert_eq!(posture.checks.len(), 1);
    assert_eq!(original.tables[0].columns.len(), 6);
    source.spec.connection["columns"][4]["scale"] = json!(20);
    let modified = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key()))
        .unwrap()
        .introspect()
        .await
        .unwrap()
        .1;
    assert_ne!(original.fingerprint, modified.fingerprint);
    source.spec.connection["columns"][5]["nullable"] = json!(false);
    let modified_null = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key()))
        .unwrap()
        .introspect()
        .await
        .unwrap()
        .1;
    assert_ne!(modified.fingerprint, modified_null.fingerprint);
}

#[tokio::test]
async fn rejects_egress_before_resolution_and_redacts_failures() {
    let fixture = Fixture::open(vec![Reply {
        status: StatusCode::UNAUTHORIZED,
        body: "fixture credential from upstream".into(),
        continuation: None,
        retry_after: None,
    }])
    .await;
    let mut source = source(&fixture.origin, true);
    source.spec.egress.allow_hosts = vec!["example.com".into()];
    let err = CosmosAdapter::from_source(&source, |_| -> Result<String, ()> {
        panic!("secret resolver must not run")
    })
    .unwrap_err();
    assert_eq!(err.code, "egress_denied");
    source.spec.egress.allow_hosts = vec!["127.0.0.1".into()];
    let err = CosmosAdapter::from_source(&source, |_| {
        Err::<String, _>("fixture sensitive resolver error")
    })
    .unwrap_err();
    assert_eq!(err.code, "credential_unresolved");
    assert!(!format!("{err:?} {err}").contains("sensitive"));
    let err = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>("not base64 (fixture)".into()))
        .unwrap_err();
    assert!(!format!("{err:?} {err}").contains("(fixture)"));
    let adapter = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap();
    assert!(!format!("{adapter:?}").contains(&fictional_key()));
    let sync = source.spec.sync.unwrap();
    let err = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            ReadMode::of(SyncMode::Snapshot),
            &identity(),
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "policy_denied");
    assert!(!format!("{err:?} {err}").contains("from upstream"));
    fixture.requests();
}

#[test]
fn refuses_unmodelled_types_by_declared_name_and_remote_emulator_keys() {
    let mut source = source("http://127.0.0.1:8081", true);
    source.spec.connection["columns"][4]["type"] = json!("array");
    let err = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap_err();
    assert!(err.message.contains("amount"));
    source.spec.connection["emulatorEndpoint"] = json!("https://example.com");
    source.spec.egress.allow_hosts = vec!["example.com".into()];
    let err = CosmosAdapter::from_source(&source, |_| -> Result<String, ()> {
        panic!("forbidden endpoint gets no key")
    })
    .unwrap_err();
    assert!(err.message.contains("loopback"));
}
