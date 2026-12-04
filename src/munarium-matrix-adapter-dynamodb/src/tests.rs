// SPDX-License-Identifier: Apache-2.0
use super::*;
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use munarium_matrix_adapter::Limits;
use munarium_matrix_core::{checkpoint::WatermarkSpec, Column, ColumnType, Value};
use serde_json::{json, Value as JsonValue};
use std::{collections::VecDeque, sync::Mutex};

fn egress() -> EgressSpec {
    EgressSpec {
        allow_hosts: vec!["127.0.0.1".into()],
        allow_private_ranges: true,
    }
}

fn attr(name: &str, kind: AttributeKind, ty: ColumnType) -> Attribute {
    Attribute {
        kind,
        column: Column::new(name, name, ty),
    }
}

fn config() -> DynamoConfig {
    use AttributeKind::{N, S};
    DynamoConfig {
        source_id: "fictional".into(),
        table: "Inventory".into(),
        region: "us-east-1".into(),
        key: vec!["id".into()],
        projection: vec![
            attr("id", S, ColumnType::String),
            attr("modified.on", N, ColumnType::Int64),
        ],
        consistent_read: true,
        segments: 1,
        egress: egress(),
        role: RoleRequirements {
            read_only: false,
            not_owner: false,
            subject_to_row_security: false,
        },
    }
}

fn identity() -> EffectiveIdentity {
    EffectiveIdentity {
        class: None,
        credential_ref: None,
        principal: "aws-environment".into(),
    }
}

fn description() -> JsonValue {
    json!({"Table": {
        "TableName": "Inventory", "TableId": "test-table", "CreationDateTime": 1730000000.0,
        "KeySchema": [{"AttributeName": "id", "KeyType": "HASH"}],
        "AttributeDefinitions": [{"AttributeName": "id", "AttributeType": "S"}]
    }})
}

fn request() -> JsonValue {
    json!({
        "TableName": "Inventory", "ConsistentRead": true, "Limit": 2,
        "ProjectionExpression": "#p0, #p1",
        "ExpressionAttributeNames": {"#p0":"id","#p1":"modified.on"}
    })
}

fn page(items: &[(&str, i64)], scanned: u64, next: Option<&str>) -> JsonValue {
    let mut body = json!({
        "Items": items.iter().map(|(id, n)| json!({"id":{"S": id}, "modified.on":{"N": n.to_string()}})).collect::<Vec<_>>(),
        "Count": items.len(), "ScannedCount": scanned,
    });
    if let Some(next) = next {
        body["LastEvaluatedKey"] = json!({"id":{"S":next}});
    }
    body
}

struct Step {
    target: &'static str,
    request: JsonValue,
    response: Response,
}

fn response(target: &'static str, request: JsonValue, response: JsonValue) -> Step {
    Step {
        target,
        request,
        response: Json(response).into_response(),
    }
}

fn describe_step() -> Step {
    response(
        "DynamoDB_20120810.DescribeTable",
        json!({"TableName":"Inventory"}),
        description(),
    )
}

fn scan_step(request: JsonValue, body: JsonValue) -> Step {
    response("DynamoDB_20120810.Scan", request, body)
}

struct Fake {
    endpoint: String,
    steps: Arc<Mutex<VecDeque<Step>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Fake {
    async fn new(steps: Vec<Step>) -> Self {
        async fn handle(
            State(steps): State<Arc<Mutex<VecDeque<Step>>>>,
            headers: HeaderMap,
            body: Bytes,
        ) -> Response {
            let body: JsonValue = serde_json::from_slice(&body).unwrap();
            let step = {
                let mut steps = steps.lock().unwrap();
                let index = steps
                    .iter()
                    .position(|step| step.target == headers["x-amz-target"] && step.request == body)
                    .unwrap_or_else(|| panic!("unexpected DynamoDB request body {body}"));
                steps.remove(index).unwrap()
            };
            assert_eq!(headers["content-type"], "application/x-amz-json-1.0");
            assert!(headers["authorization"]
                .to_str()
                .unwrap()
                .starts_with("AWS4-HMAC-SHA256 "));
            assert!(headers["x-amz-date"].to_str().unwrap().ends_with('Z'));
            step.response
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/", listener.local_addr().unwrap());
        let steps = Arc::new(Mutex::new(steps.into()));
        let app = Router::new()
            .route("/", post(handle))
            .with_state(steps.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            endpoint,
            steps,
            task,
        }
    }

    fn adapter(&self, config: DynamoConfig) -> DynamoAdapter {
        let transport = Transport::local(&self.endpoint, &config.egress).unwrap();
        DynamoAdapter::with_transport(config, transport).unwrap()
    }

    fn complete(&self) {
        assert_eq!(self.steps.lock().unwrap().len(), 0, "unused fake steps");
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn start() -> Checkpoint {
    Checkpoint::start("fictional", "Inventory", "1")
}

#[tokio::test]
async fn data_source_wiring_uses_the_declared_table_projection_and_ambient_identity() {
    use munarium_matrix_types::assets::{AuthorizationClassSpec, AuthorizationStrategy};
    let yaml = include_str!("../../../fixtures/assets/valid/dynamodb-datasource.yaml");
    let munarium_matrix_types::Asset::DataSource(mut doc) =
        munarium_matrix_types::parse_asset(yaml).unwrap()
    else {
        panic!("expected a DynamoDB DataSource");
    };
    let wiring = DynamoConfig::from_data_source(&doc).unwrap();
    assert_eq!(wiring.source_id, "inventory");
    assert_eq!(wiring.table, "Inventory");
    assert_eq!(wiring.key, ["item"]);
    assert_eq!(wiring.projection[0].column.name, "item");
    assert!(wiring.consistent_read);
    assert_eq!(wiring.segments, 1);
    assert_eq!(
        wiring.egress.allow_hosts,
        ["dynamodb.us-east-1.amazonaws.com"]
    );
    let adapter = DynamoAdapter::new(wiring).unwrap();
    assert_eq!(
        adapter
            .execute(
                "select *",
                &BoundParameters::default(),
                &identity(),
                limits()
            )
            .await
            .unwrap_err()
            .code,
        "not_covered"
    );

    doc.spec.credential_ref = Some("env:FICTIONAL_AWS".into());
    assert!(
        matches!(DynamoConfig::from_data_source(&doc), Err(r) if r.code == "policy_delegation_unavailable")
    );
    doc.spec.credential_ref = None;
    let class = AuthorizationClassSpec {
        name: "fictional-class".into(),
        compartments: vec![],
        access_level: 0,
        credential_ref: Some("env:FICTIONAL_AWS".into()),
    };
    doc.spec.authorization.classes.push(class);
    assert!(
        matches!(DynamoConfig::from_data_source(&doc), Err(r) if r.code == "policy_delegation_unavailable")
    );
    doc.spec.authorization.strategy = AuthorizationStrategy::PerClassPrincipals;
    assert!(
        matches!(DynamoConfig::from_data_source(&doc), Err(r) if r.code == "policy_delegation_unavailable")
    );
    doc.spec.authorization.classes.clear();
    doc.spec.authorization.strategy = AuthorizationStrategy::Refuse;
    assert!(
        matches!(DynamoConfig::from_data_source(&doc), Err(r) if r.code == "policy_delegation_unavailable")
    );
    doc.spec.authorization.strategy = AuthorizationStrategy::SourceNative;
    doc.spec.connection.get_mut("attributes").unwrap()[0]["column"]["name"] = json!("other");
    assert!(matches!(DynamoConfig::from_data_source(&doc), Err(r) if r.code == "not_covered"));
}

fn limits() -> Limits {
    Limits {
        max_rows: 2,
        max_bytes: 100_000,
        timeout_ms: 5_000,
    }
}

async fn read(
    adapter: &DynamoAdapter,
    checkpoint: &Checkpoint,
    mode: ReadMode<'_>,
) -> Result<RecordBatch> {
    adapter
        .read_batch(
            "Inventory",
            &["id".into(), "modified.on".into()],
            checkpoint,
            mode,
            &identity(),
            limits(),
        )
        .await
}

#[tokio::test]
async fn snapshot_replays_a_page_then_resumes_a_typed_key() {
    let mut next = request();
    next["ExclusiveStartKey"] = json!({"id":{"S":"item-1"}});
    let fake = Fake::new(vec![
        describe_step(),
        describe_step(),
        scan_step(request(), page(&[("item-1", 15)], 1, Some("item-1"))),
        scan_step(request(), page(&[("item-1", 15)], 1, Some("item-1"))),
        scan_step(next, page(&[("item-2", 4)], 1, None)),
    ])
    .await;
    let adapter = fake.adapter(config());
    let mode = ReadMode::of(SyncMode::Snapshot);
    let initial = read(&adapter, &start(), mode).await.unwrap();
    let replay = read(&adapter, &start(), mode).await.unwrap();
    assert_eq!(initial, replay);
    assert_eq!(
        initial.records[0].cells,
        vec![Value::String("item-1".into()), Value::Int64(15)]
    );
    assert_eq!(initial.records[0].row_key, r#"["item-1"]"#);
    assert_eq!(
        initial.records[0].change_kind,
        munarium_matrix_types::contract::ChangeKind::Snapshot
    );
    assert_eq!(initial.snapshot_marker, None);
    let checkpoint = initial.next_checkpoint.unwrap();
    assert!(checkpoint.event_position.is_some());
    let checkpoint = serde_json::from_str(&serde_json::to_string(&checkpoint).unwrap()).unwrap();
    let restarted = fake.adapter(config());
    let resumed = read(&restarted, &checkpoint, mode).await.unwrap();
    assert_eq!(resumed.records[0].cells[0], Value::String("item-2".into()));
    assert_eq!(resumed.next_checkpoint.unwrap().event_position, None);
    fake.complete();
}

#[tokio::test]
async fn an_initial_scan_larger_than_max_rows_returns_budgeted_pages() {
    let mut table = description();
    table["Table"]["ItemCount"] = json!(5000);
    let mut first = request();
    first["Limit"] = json!(1);
    let mut second = first.clone();
    second["ExclusiveStartKey"] = json!({"id":{"S":"item-1"}});
    let fake = Fake::new(vec![
        response(
            "DynamoDB_20120810.DescribeTable",
            json!({"TableName":"Inventory"}),
            table,
        ),
        scan_step(first, page(&[("item-1", 1)], 1, Some("item-1"))),
        scan_step(second, page(&[("item-2", 2)], 1, Some("item-2"))),
    ])
    .await;
    let adapter = fake.adapter(config());
    let projection = ["id".into(), "modified.on".into()];
    let mode = ReadMode::of(SyncMode::Snapshot);
    let budget = Limits {
        max_rows: 1,
        ..limits()
    };
    let mut checkpoint = start();
    for expected in ["item-1", "item-2"] {
        let batch = adapter
            .read_batch(
                "Inventory",
                &projection,
                &checkpoint,
                mode,
                &identity(),
                budget,
            )
            .await
            .unwrap();
        assert_eq!(batch.records.len(), 1);
        assert_eq!(batch.records[0].cells[0], Value::String(expected.into()));
        checkpoint = batch.next_checkpoint.unwrap();
        assert!(checkpoint.event_position.is_some());
    }
    fake.complete();
}

#[tokio::test]
async fn invalid_read_scope_and_declarations_refuse_before_a_request() {
    let fake = Fake::new(vec![]).await;
    let adapter = fake.adapter(config());
    let snapshot = ReadMode::of(SyncMode::Snapshot);
    let wrong_projection = ["modified.on".into(), "id".into()];
    let projection = ["id".into(), "modified.on".into()];
    for (entity, fields, max_rows) in [
        ("OtherTable", &projection, 2),
        ("Inventory", &wrong_projection, 2),
        ("Inventory", &projection, 0),
    ] {
        let error = adapter
            .read_batch(
                entity,
                fields,
                &start(),
                snapshot,
                &identity(),
                Limits {
                    max_rows,
                    ..limits()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, "not_covered");
    }
    let wrong_source = Checkpoint::start("other-source", "Inventory", "1");
    assert_eq!(
        read(&adapter, &wrong_source, snapshot)
            .await
            .unwrap_err()
            .code,
        "checkpoint_gap"
    );
    let wrong_table = Checkpoint::start("fictional", "OtherTable", "1");
    assert_eq!(
        read(&adapter, &wrong_table, snapshot)
            .await
            .unwrap_err()
            .code,
        "checkpoint_gap"
    );
    let boundary = WatermarkSpec {
        column: "modified.on".into(),
        inclusive: false,
        tie_break: None,
    };
    let same_tie = WatermarkSpec {
        tie_break: Some("modified.on".into()),
        ..boundary.clone()
    };
    let missing = WatermarkSpec {
        column: "unprojected".into(),
        inclusive: true,
        tie_break: None,
    };
    for mode in [
        ReadMode::of(SyncMode::Cdc),
        ReadMode::of(SyncMode::Watermark),
        ReadMode::new(SyncMode::Snapshot, Some(&boundary)),
        ReadMode::watermark(&boundary),
        ReadMode::watermark(&same_tie),
        ReadMode::watermark(&missing),
    ] {
        assert_eq!(
            read(&adapter, &start(), mode).await.unwrap_err().code,
            "not_covered"
        );
    }
    let incompatible = Checkpoint {
        watermark: Some("1".into()),
        ..start()
    };
    assert_eq!(
        read(&adapter, &incompatible, snapshot)
            .await
            .unwrap_err()
            .code,
        "checkpoint_gap"
    );
    fake.complete();
}

#[tokio::test]
async fn invalid_and_duplicate_keys_or_projection_attributes_are_refused() {
    let fake = Fake::new(vec![]).await;
    let check = |config: DynamoConfig, code| {
        let transport = Transport::local(&fake.endpoint, &config.egress).unwrap();
        assert!(
            matches!(DynamoAdapter::with_transport(config, transport), Err(r) if r.code == code)
        );
    };
    let mut invalid = config();
    invalid.projection[1].column.id = invalid.projection[0].column.id.clone();
    check(invalid, "not_covered");
    let mut invalid = config();
    invalid.projection[1].column.name = invalid.projection[0].column.name.clone();
    check(invalid, "not_covered");
    let mut invalid = config();
    invalid.projection[0].column.nullable = true;
    check(invalid, "result_not_identifiable");
    let mut invalid = config();
    invalid.key.push(invalid.key[0].clone());
    check(invalid, "result_not_identifiable");
    for invalid in [
        DynamoConfig {
            table: "wrong/table".into(),
            ..config()
        },
        DynamoConfig {
            segments: 0,
            ..config()
        },
        DynamoConfig {
            projection: vec![],
            ..config()
        },
        DynamoConfig {
            key: vec![],
            ..config()
        },
    ] {
        check(invalid, "not_covered");
    }
    fake.complete();
}

#[tokio::test]
async fn malformed_scan_pages_refuse_nulls_duplicates_and_stalled_cursors() {
    let mut null = page(&[("item-1", 1)], 1, None);
    null["Items"][0]["id"] = json!({"NULL":true});
    let mut missing = page(&[("item-1", 1)], 1, None);
    missing["Items"][0]
        .as_object_mut()
        .unwrap()
        .remove("modified.on");
    let mut next_req = request();
    next_req["ExclusiveStartKey"] = json!({"id":{"S":"item-1"}});
    let fake = Fake::new(vec![
        describe_step(),
        scan_step(request(), null),
        scan_step(request(), missing),
        scan_step(request(), page(&[("item-1", 1), ("item-1", 2)], 2, None)),
        scan_step(request(), page(&[("item-1", 1)], 3, None)),
        scan_step(request(), page(&[("item-1", 1)], 1, Some("item-1"))),
        scan_step(next_req, page(&[], 0, Some("item-1"))),
    ])
    .await;
    let adapter = fake.adapter(config());
    let mode = ReadMode::of(SyncMode::Snapshot);
    for (code, name) in [
        ("schema_drift", "id"),
        ("schema_drift", "modified.on"),
        ("partial_result", "row key"),
        ("partial_result", "counts"),
    ] {
        let error = read(&adapter, &start(), mode).await.unwrap_err();
        assert_eq!(error.code, code);
        assert!(error.message.contains(name), "{}", error.message);
    }
    let checkpoint = read(&adapter, &start(), mode)
        .await
        .unwrap()
        .next_checkpoint
        .unwrap();
    assert_eq!(
        read(&adapter, &checkpoint, mode).await.unwrap_err().code,
        "checkpoint_gap"
    );
    fake.complete();
}

#[tokio::test]
async fn scan_round_trips_an_opaque_cursor_and_accepts_omitted_response_fields() {
    let cursor = json!({"id":{"N":"12345678901234567890123456789012345678"}});
    let mut metadata = description();
    metadata["Table"]
        .as_object_mut()
        .unwrap()
        .remove("TableName");
    metadata["Table"]["AttributeDefinitions"][0]["AttributeType"] = json!("N");
    let mut initial = request();
    initial["FilterExpression"] = json!("(#p1 >= :wm) OR NOT attribute_type(#p1, :wm_type)");
    initial["ExpressionAttributeValues"] = json!({":wm":{"N":"10"}, ":wm_type":{"S":"N"}});
    let mut continuation = initial.clone();
    continuation["ExclusiveStartKey"] = cursor.clone();
    let fake = Fake::new(vec![
        response("DynamoDB_20120810.DescribeTable", json!({"TableName":"Inventory"}), metadata),
        scan_step(initial.clone(), json!({"LastEvaluatedKey":cursor})),
        scan_step(initial, json!({"ScannedCount":1, "LastEvaluatedKey":cursor})),
        scan_step(continuation, json!({"Items":[{"id":{"N":"1"}, "modified.on":{"N":"10"}}, {"id":{"N":"2"}, "modified.on":{"N":"11"}}], "ScannedCount":2})),
        scan_step(request(), json!({"Items":[{"id":{"N":"3"}, "modified.on":{"N":"12"}}]})),
    ]).await;
    let mut config = config();
    config.projection[0] = attr("id", AttributeKind::N, ColumnType::Int64);
    let adapter = fake.adapter(config);
    let mut checkpoint = start();
    checkpoint.watermark = Some("10".into());
    let watermark = WatermarkSpec {
        column: "modified.on".into(),
        tie_break: None,
        inclusive: true,
    };
    let mode = ReadMode::watermark(&watermark);
    assert_eq!(
        read(&adapter, &checkpoint, mode).await.unwrap_err().code,
        "partial_result"
    );
    let first = read(&adapter, &checkpoint, mode).await.unwrap();
    assert!(first.records.is_empty());
    assert_eq!(first.excluded, 1);
    let resumed = read(&adapter, &first.next_checkpoint.unwrap(), mode)
        .await
        .unwrap();
    assert_eq!(resumed.records.len(), 2);
    assert!(resumed.next_checkpoint.unwrap().event_position.is_none());
    let unfiltered = read(&adapter, &start(), ReadMode::of(SyncMode::Snapshot))
        .await
        .unwrap();
    assert_eq!(unfiltered.records.len(), 1);
    assert_eq!(unfiltered.excluded, 0);
    fake.complete();
}

#[tokio::test]
async fn parallel_scan_keeps_its_segment_cursor_and_skips_completed_segments() {
    let mut left = request();
    left["Limit"] = json!(1);
    left["Segment"] = json!(0);
    left["TotalSegments"] = json!(2);
    let mut right = left.clone();
    right["Segment"] = json!(1);
    let mut remaining = right.clone();
    remaining["Limit"] = json!(2);
    remaining["ExclusiveStartKey"] = json!({"id":{"S":"item-2"}});
    let fake = Fake::new(vec![
        describe_step(),
        scan_step(left, page(&[("item-1", 1)], 1, None)),
        scan_step(right, page(&[("item-2", 2)], 1, Some("item-2"))),
        scan_step(remaining, page(&[("item-3", 3)], 1, None)),
    ])
    .await;
    let adapter = fake.adapter(DynamoConfig {
        segments: 2,
        ..config()
    });
    let mode = ReadMode::of(SyncMode::Snapshot);
    let first = read(&adapter, &start(), mode).await.unwrap();
    assert_eq!(
        first
            .records
            .iter()
            .map(|r| r.row_key.as_str())
            .collect::<Vec<_>>(),
        [r#"["item-1"]"#, r#"["item-2"]"#]
    );
    let last = read(&adapter, &first.next_checkpoint.unwrap(), mode)
        .await
        .unwrap();
    assert_eq!(last.records[0].row_key, r#"["item-3"]"#);
    assert_eq!(last.next_checkpoint.unwrap().event_position, None);
    fake.complete();
}

#[tokio::test]
async fn watermark_keeps_the_lower_bound_across_unsorted_and_empty_pages() {
    let mut filtered = request();
    filtered["FilterExpression"] = json!(
        "((#p1 > :wm OR (#p1 = :wm AND #p0 > :tie)) OR NOT attribute_type(#p0, :tie_type)) OR NOT attribute_type(#p1, :wm_type)"
    );
    filtered["ExpressionAttributeValues"] = json!({
        ":wm":{"N":"4"},":tie":{"S":"item-0"},":wm_type":{"S":"N"},":tie_type":{"S":"S"}
    });
    let mut second = filtered.clone();
    second["ExclusiveStartKey"] = json!({"id":{"S":"item-hi"}});
    let mut third = filtered.clone();
    third["ExclusiveStartKey"] = json!({"id":{"S":"item-filtered"}});
    let fake = Fake::new(vec![
        describe_step(),
        scan_step(filtered, page(&[("item-hi", 17)], 1, Some("item-hi"))),
        scan_step(second, page(&[], 1, Some("item-filtered"))),
        scan_step(third, page(&[("item-lo", 9), ("item-max", 17)], 2, None)),
    ])
    .await;
    let adapter = fake.adapter(config());
    let declaration = WatermarkSpec {
        column: "modified.on".into(),
        inclusive: false,
        tie_break: Some("id".into()),
    };
    let mode = ReadMode::watermark(&declaration);
    let initial = Checkpoint {
        watermark: Some("4".into()),
        tie_break: Some("item-0".into()),
        ..start()
    };
    let first = read(&adapter, &initial, mode)
        .await
        .unwrap()
        .next_checkpoint
        .unwrap();
    assert_eq!(first.watermark, initial.watermark);
    let empty = read(&adapter, &first, mode).await.unwrap();
    assert!(empty.records.is_empty());
    assert_eq!(empty.excluded, 1);
    let next = empty.next_checkpoint.unwrap();
    assert_eq!(next.watermark, initial.watermark);
    let last = read(&adapter, &next, mode).await.unwrap();
    assert_eq!(last.records.len(), 2);
    let final_checkpoint = last.next_checkpoint.unwrap();
    assert_eq!(final_checkpoint.watermark.as_deref(), Some("17"));
    assert_eq!(final_checkpoint.tie_break.as_deref(), Some("item-max"));
    assert_eq!(final_checkpoint.event_position, None);
    fake.complete();
}

#[tokio::test]
async fn throttling_retries_both_wire_codes_and_stops_at_the_cap() {
    let throttle = |kind| Step {
        target: "DynamoDB_20120810.Scan",
        request: request(),
        response: (
            StatusCode::BAD_REQUEST,
            Json(json!({"__type":kind, "message":"fictional echo"})),
        )
            .into_response(),
    };
    let mut steps = vec![
        describe_step(),
        throttle("com.amazonaws.dynamodb.v20120810#ProvisionedThroughputExceededException"),
        throttle("ThrottlingException"),
        scan_step(request(), page(&[("item-1", 1)], 1, None)),
    ];
    steps.extend((0..5).map(|_| throttle("ThrottlingException")));
    let fake = Fake::new(steps).await;
    let adapter = fake.adapter(config());
    let mode = ReadMode::of(SyncMode::Snapshot);
    assert_eq!(
        read(&adapter, &start(), mode).await.unwrap().records.len(),
        1
    );
    let err = adapter
        .read_batch(
            "Inventory",
            &["id".into(), "modified.on".into()],
            &start(),
            mode,
            &identity(),
            Limits {
                timeout_ms: 20_000,
                ..limits()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "source_unavailable");
    assert!(!format!("{err:?} {err}").contains("fictional echo"));
    fake.complete();
}

#[tokio::test]
async fn transient_scan_errors_follow_retry_after_and_permanent_errors_stop() {
    let mut overloaded = fail_scan(StatusCode::SERVICE_UNAVAILABLE, "temporarily unavailable");
    overloaded.response.headers_mut().insert(
        axum::http::HeaderName::from_bytes(b"rEtRy-AfTeR").unwrap(),
        "1".parse().unwrap(),
    );
    let mut defer = fail_scan(StatusCode::TOO_MANY_REQUESTS, "slow down");
    defer
        .response
        .headers_mut()
        .insert("retry-after", "120".parse().unwrap());
    let fake = Fake::new(vec![
        describe_step(),
        fail_scan(StatusCode::BAD_GATEWAY, "intermediary response"),
        overloaded,
        scan_step(request(), page(&[("item-1", 1)], 1, None)),
        defer,
        fail_scan(
            StatusCode::BAD_REQUEST,
            r#"{"__type":"ValidationException"}"#,
        ),
        scan_step(request(), page(&[("item-2", 2)], 1, None)),
    ])
    .await;
    let adapter = fake.adapter(config());
    let mode = ReadMode::of(SyncMode::Snapshot);
    let begun = std::time::Instant::now();
    assert_eq!(
        read(&adapter, &start(), mode).await.unwrap().records.len(),
        1
    );
    assert!(begun.elapsed() >= std::time::Duration::from_secs(1));
    assert_eq!(
        read(&adapter, &start(), mode)
            .await
            .unwrap_err()
            .retry_after_seconds,
        Some(120)
    );
    assert_eq!(
        read(&adapter, &start(), mode).await.unwrap_err().code,
        "source_unavailable"
    );
    assert_eq!(
        read(&adapter, &start(), mode).await.unwrap().records[0].row_key,
        r#"["item-2"]"#
    );
    fake.complete();
}

fn fail_scan(status: StatusCode, body: &'static str) -> Step {
    Step {
        target: "DynamoDB_20120810.Scan",
        request: request(),
        response: (status, body).into_response(),
    }
}

#[tokio::test]
async fn mode_b_egress_identity_and_posture_refuse_before_remote_reads() {
    let fake = Fake::new(vec![]).await;
    let denied = EgressSpec {
        allow_hosts: vec!["example.com".into()],
        ..egress()
    };
    assert!(
        matches!(Transport::local(&fake.endpoint, &denied), Err(r) if r.code == "policy_denied")
    );
    let denied = EgressSpec {
        allow_private_ranges: false,
        ..egress()
    };
    assert!(
        matches!(Transport::local(&fake.endpoint, &denied), Err(r) if r.code == "policy_denied")
    );
    let adapter = fake.adapter(config());
    let denied = adapter
        .execute(
            "select *",
            &BoundParameters::default(),
            &identity(),
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(denied.code, "not_covered");
    assert!(denied.message.contains("PartiQL"));
    let mut identity = identity();
    identity.credential_ref = Some("env:FICTIONAL".into());
    let denied = adapter
        .read_batch(
            "Inventory",
            &["id".into(), "modified.on".into()],
            &start(),
            ReadMode::of(SyncMode::Snapshot),
            &identity,
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(denied.code, "policy_delegation_unavailable");
    for role in [
        RoleRequirements {
            read_only: true,
            ..config().role
        },
        RoleRequirements {
            not_owner: true,
            ..config().role
        },
        RoleRequirements {
            subject_to_row_security: true,
            ..config().role
        },
    ] {
        let adapter = fake.adapter(DynamoConfig { role, ..config() });
        assert_eq!(adapter.probe().await.unwrap_err().code, "policy_denied");
    }
    fake.complete();
}

#[tokio::test]
async fn describe_table_must_match_the_declared_table_and_key_shape() {
    let mut other_table = description();
    other_table["Table"]["TableName"] = json!("OtherTable");
    let mut other_key = description();
    other_key["Table"]["KeySchema"][0]["AttributeName"] = json!("different");
    let mut other_type = description();
    other_type["Table"]["AttributeDefinitions"][0]["AttributeType"] = json!("N");
    let fake = Fake::new(
        [other_table, other_key, other_type]
            .into_iter()
            .map(|doc| {
                response(
                    "DynamoDB_20120810.DescribeTable",
                    json!({"TableName":"Inventory"}),
                    doc,
                )
            })
            .collect(),
    )
    .await;
    for code in [
        "result_not_identifiable",
        "result_not_identifiable",
        "schema_drift",
    ] {
        let adapter = fake.adapter(config());
        assert_eq!(adapter.probe().await.unwrap_err().code, code);
    }
    fake.complete();
}

#[tokio::test]
async fn drift_refuses_changed_projection_and_a_cursor_reused_with_different_consistency() {
    let fake = Fake::new(vec![
        describe_step(),
        describe_step(),
        scan_step(request(), page(&[("item-1", 5)], 1, Some("item-1"))),
    ])
    .await;
    let adapter = fake.adapter(config());
    let mode = ReadMode::of(SyncMode::Snapshot);
    let first = read(&adapter, &start(), mode)
        .await
        .unwrap()
        .next_checkpoint
        .unwrap();
    let mut changed = config();
    changed.projection[1].column.id = "other-id".into();
    let drifted = fake.adapter(changed);
    assert_eq!(
        read(&drifted, &first, mode).await.unwrap_err().code,
        "schema_drift"
    );
    let drifted = fake.adapter(DynamoConfig {
        consistent_read: false,
        ..config()
    });
    assert_eq!(
        read(&drifted, &first, mode).await.unwrap_err().code,
        "checkpoint_gap"
    );
    fake.complete();
}

#[tokio::test]
async fn fake_returns_exact_decimals_and_rejects_lossy_or_wrong_values_by_name() {
    use munarium_matrix_core::{
        canon::{artifact_hash, logical_result_hash},
        derivation::{compute, Derivation, DerivationOp},
        result::{ResultSchema, Row, RowIdRule},
        TypedResult,
    };
    let mut price = attr("modified.on", AttributeKind::N, ColumnType::Decimal);
    price.column.scale = Some(2);
    price.column.nullable = true;
    let mut config = config();
    config.projection[1] = price;
    let result = |value| json!({"Count":1,"ScannedCount":1,"Items":[{"id":{"S":"item-1"},"modified.on":value}]});
    let fake = Fake::new(vec![
        describe_step(),
        scan_step(request(), result(json!({"N":"90000075e-2"}))),
        scan_step(request(), result(json!({"N":"900000.750"}))),
        scan_step(
            request(),
            result(json!({"N":"12345678901234567890123456789012345678"})),
        ),
        scan_step(request(), result(json!({"N":"0.001"}))),
        scan_step(request(), result(json!({"S":"900000.75"}))),
        scan_step(
            request(),
            json!({"Items":[{"id":{"S":"a"},"modified.on":{"N":"7"}},{"id":{"S":"b"}}]}),
        ),
    ])
    .await;
    let adapter = fake.adapter(config);
    let mode = ReadMode::of(SyncMode::Snapshot);
    let first = read(&adapter, &start(), mode).await.unwrap();
    assert_eq!(
        first.records[0].cells[1].canonical_text().as_deref(),
        Some("900000.75")
    );
    let typed = |batch: RecordBatch| TypedResult {
        schema: ResultSchema {
            columns: batch.columns,
            row_id_rule: RowIdRule::Keys,
            order_by: vec![],
        },
        rows: batch
            .records
            .into_iter()
            .map(|record| Row::new(record.cells))
            .collect(),
        truncated: false,
        denied_columns: vec![],
        authorization_class: Default::default(),
    };
    let first = typed(first);
    let equivalent = typed(read(&adapter, &start(), mode).await.unwrap());
    first.validate().unwrap();
    assert_eq!(
        logical_result_hash(&first),
        logical_result_hash(&equivalent)
    );
    assert_ne!(
        artifact_hash(result(json!({"N":"90000075e-2"})).to_string().as_bytes()),
        artifact_hash(result(json!({"N":"900000.750"})).to_string().as_bytes()),
    );
    let sum = Derivation {
        name: "total".into(),
        op: DerivationOp::Sum,
        over: Some("modified.on".into()),
        numerator: None,
        denominator: None,
        scale: Some(2),
    };
    assert_eq!(
        compute(&sum, &first).unwrap().value.as_deref(),
        Some("900000.75")
    );
    for _ in 0..3 {
        let error = read(&adapter, &start(), mode).await.unwrap_err();
        assert_eq!(error.code, "schema_drift");
        assert!(error.message.contains("modified.on"));
    }
    let sparse = read(&adapter, &start(), mode).await.unwrap();
    assert_eq!(sparse.records.len(), 2);
    assert_eq!(sparse.records[1].cells[1], Value::Null);
    fake.complete();
}

#[test]
fn all_attribute_kinds_preserve_values_and_normalize_sets() {
    use AttributeKind::*;
    use ColumnType::{Array, Bool, Bytes, Decimal, Int64, Json as JsonType, String as StringType};
    for (tag, ty, wire, expected) in [
        (
            S,
            StringType,
            json!({"S":"abc"}),
            Value::String("abc".into()),
        ),
        (B, Bytes, json!({"B":"AP8="}), Value::Bytes(vec![0, 255])),
        (BOOL, Bool, json!({"BOOL":false}), Value::Bool(false)),
        (
            M,
            JsonType,
            json!({"M":{"n":{"N":"42e-1"},"b":{"B":"AP8="}}}),
            Value::Json(json!({"n":{"N":"4.2"},"b":{"B":"AP8="}})),
        ),
        (
            L,
            JsonType,
            json!({"L":[{"NULL":true},{"SS":["z","a"]}]}),
            Value::Json(json!([{"NULL":true},{"SS":["a","z"]}])),
        ),
    ] {
        let attr = attr("x", tag, ty);
        assert!(attr.valid());
        assert_eq!(
            attr.decode(&value::Item::from([("x".into(), wire)]))
                .unwrap(),
            expected
        );
    }
    for (kind, ty, scale, left, right) in [
        (
            SS,
            StringType,
            None,
            json!({"SS":["z","a"]}),
            json!({"SS":["a","z"]}),
        ),
        (
            NS,
            Int64,
            None,
            json!({"NS":["2","1"]}),
            json!({"NS":["1.0","2e0"]}),
        ),
        (
            NS,
            Decimal,
            Some(2),
            json!({"NS":["2.05","1"]}),
            json!({"NS":["1.00","2.050"]}),
        ),
        (
            BS,
            Bytes,
            None,
            json!({"BS":["eg==","YQ=="]}),
            json!({"BS":["YQ==","eg=="]}),
        ),
    ] {
        let mut attr = attr("x", kind, Array);
        attr.column.element_type = Some(ty);
        attr.column.scale = scale;
        assert!(attr.valid());
        let decode = |raw| {
            attr.decode(&value::Item::from([("x".into(), raw)]))
                .unwrap()
        };
        assert_eq!(decode(left), decode(right));
    }
    let mut number_set = attr("x", NS, Array);
    number_set.column.element_type = Some(Int64);
    for invalid in [json!({"NS":["1","1.0"]}), json!({"NS":[]})] {
        let error = number_set
            .decode(&value::Item::from([("x".into(), invalid)]))
            .unwrap_err();
        assert_eq!(error.code, "schema_drift");
        assert!(error.message.contains("'x'"));
    }
    let mut attr = attr("x", NULL, StringType);
    attr.column.nullable = true;
    assert_eq!(
        attr.decode(&value::Item::from([("x".into(), json!({"NULL":true}))]))
            .unwrap(),
        Value::Null
    );
    assert_eq!(attr.decode(&value::Item::new()).unwrap(), Value::Null);
    assert!(attr
        .decode(&value::Item::from([("x".into(), json!({"NULL":false}))]))
        .is_err());
}

#[test]
fn decimal_normalization_is_bounded_and_exact() {
    for (wire, exact) in [
        ("1.00e-28", "0.0000000000000000000000000001"),
        (
            "+79228162514264337593543950335.0",
            "79228162514264337593543950335",
        ),
        ("-0.000", "0"),
        ("0.01000e2", "1"),
    ] {
        assert_eq!(value::decimal(wire).unwrap().to_string(), exact);
    }
    for invalid in [
        "1e-29",
        "79228162514264337593543950336",
        "1_000",
        "1e999999999",
        "0.99999999999999999999999999999999999999",
        ".",
        "NaN",
    ] {
        assert!(value::decimal(invalid).is_none(), "{invalid}");
    }
}

mod emulator;
