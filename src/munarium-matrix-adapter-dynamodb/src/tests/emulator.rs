// SPDX-License-Identifier: Apache-2.0
use super::*;
use std::process::{Command, Stdio};

const AMD64: &str =
    "amazon/dynamodb-local@sha256:bc216b4351fab2299ed73511118405721ecc6e26d9a231344b08dc3e8bdddcaf";
const ARM64: &str =
    "amazon/dynamodb-local@sha256:446231fef0b932e294c58f308f83ba8a582eb87837c3d4a45b25a7994c623c93";

fn docker(args: &[&str]) -> Option<String> {
    let output = Command::new("docker")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().into())
}

struct Container(String);

impl Drop for Container {
    fn drop(&mut self) {
        // --rm removes the container on stop, including on test failure.
        if docker(&["stop", "--time", "0", &self.0]).is_none() {
            eprintln!("DynamoDB Local: verify cleanup of {}", self.0);
        }
    }
}

#[tokio::test]
#[ignore = "opt-in Docker tier, run with --ignored --nocapture"]
async fn dynamodb_local_describes_and_pages_a_filtered_consistent_scan() {
    let Some(arch) = docker(&["info", "--format", "{{.Architecture}}"]) else {
        eprintln!("DynamoDB Local skipped: Docker daemon or CLI is unavailable");
        return;
    };
    let image = match arch.as_str() {
        "aarch64" | "arm64" => ARM64,
        "x86_64" | "amd64" => AMD64,
        _ => {
            eprintln!("DynamoDB Local skipped: no pinned image for Docker architecture {arch}");
            return;
        }
    };
    let name = format!("cv-dynamo-local-{}", std::process::id());
    let container = Container(
        docker(&[
            "run",
            "--detach",
            "--rm",
            "--name",
            &name,
            "-p",
            "127.0.0.1::8000",
            image,
            "-jar",
            "DynamoDBLocal.jar",
            "-inMemory",
            "-sharedDb",
        ])
        .expect("could not start the pinned DynamoDB Local image"),
    );
    let endpoint = format!(
        "http://{}/",
        docker(&["port", &container.0, "8000/tcp"])
            .expect("DynamoDB Local must have a loopback port")
    );
    let create = json!({
        "TableName": "Inventory", "BillingMode": "PAY_PER_REQUEST",
        "AttributeDefinitions": [{"AttributeName":"id","AttributeType":"S"}],
        "KeySchema": [{"AttributeName":"id","KeyType":"HASH"}],
    });
    let mut created = false;
    for _ in 0..40 {
        if transport::seed_local(&endpoint, "DynamoDB_20120810.CreateTable", create.clone()).await {
            created = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(
        created,
        "DynamoDB Local did not create its in-memory fixture"
    );
    for (id, n) in [("item-1", "1"), ("item-2", "2"), ("item-3", "3")] {
        assert!(
            transport::seed_local(
                &endpoint,
                "DynamoDB_20120810.PutItem",
                json!({
                    "TableName":"Inventory", "Item":{"id":{"S":id},"modified.on":{"N":n}}
                })
            )
            .await
        );
    }
    let adapter =
        DynamoAdapter::with_transport(config(), Transport::local(&endpoint, &egress()).unwrap())
            .unwrap();
    assert!(adapter.probe().await.unwrap().reachable);
    let initial = adapter
        .read_batch(
            "Inventory",
            &["id".into(), "modified.on".into()],
            &start(),
            ReadMode::of(SyncMode::Snapshot),
            &identity(),
            Limits {
                max_rows: 1,
                ..limits()
            },
        )
        .await
        .unwrap();
    assert_eq!(initial.records.len(), 1);
    assert!(initial.next_checkpoint.unwrap().event_position.is_some());
    let declaration = WatermarkSpec {
        column: "modified.on".into(),
        inclusive: false,
        tie_break: Some("id".into()),
    };
    let mode = ReadMode::watermark(&declaration);
    let mut cursor = Checkpoint {
        watermark: Some("1".into()),
        tie_break: Some("item-1".into()),
        ..start()
    };
    let mut seen = BTreeSet::new();
    let mut excluded = 0;
    let mut completed = false;
    for _ in 0..8 {
        let batch = adapter
            .read_batch(
                "Inventory",
                &["id".into(), "modified.on".into()],
                &cursor,
                mode,
                &identity(),
                Limits {
                    max_rows: 1,
                    ..limits()
                },
            )
            .await
            .unwrap();
        excluded += batch.excluded;
        for record in batch.records {
            assert!(seen.insert(record.row_key));
        }
        cursor = batch.next_checkpoint.unwrap();
        if cursor.event_position.is_none() {
            completed = true;
            break;
        }
    }
    assert!(completed);
    assert_eq!(
        seen,
        [r#"["item-2"]"#, r#"["item-3"]"#].map(str::to_owned).into()
    );
    assert_eq!(excluded, 1);
    assert_eq!(cursor.watermark.as_deref(), Some("3"));
    drop(container);
    assert!(
        docker(&["inspect", &name]).is_none(),
        "emulator container should be removed"
    );
    eprintln!("DynamoDB Local passed with {image}");
}

#[tokio::test]
#[ignore = "opt-in Docker tier, run with --ignored --nocapture"]
async fn dynamodb_local_executes_paginated_partiql_with_typed_results() {
    use munarium_matrix_core::{logical_result_hash, ResultSchema, RowIdRule};

    let arch = docker(&["info", "--format", "{{.Architecture}}"])
        .expect("DynamoDB Local requires a running Docker daemon");
    let image = match arch.as_str() {
        "aarch64" | "arm64" => ARM64,
        "x86_64" | "amd64" => AMD64,
        _ => panic!("no pinned DynamoDB Local image for this architecture"),
    };
    let name = format!("mx-partiql-local-{}", std::process::id());
    let container = Container(
        docker(&[
            "run",
            "--detach",
            "--rm",
            "--name",
            &name,
            "-p",
            "127.0.0.1::8000",
            image,
            "-jar",
            "DynamoDBLocal.jar",
            "-inMemory",
            "-sharedDb",
        ])
        .expect("could not start pinned DynamoDB Local"),
    );
    let endpoint = format!(
        "http://{}/",
        docker(&["port", &container.0, "8000/tcp"]).unwrap()
    );
    let create = json!({
        "TableName": "Inventory", "BillingMode": "PAY_PER_REQUEST",
        "AttributeDefinitions": [{"AttributeName":"id","AttributeType":"S"}, {"AttributeName":"version","AttributeType":"N"}],
        "KeySchema": [{"AttributeName":"id","KeyType":"HASH"}, {"AttributeName":"version","KeyType":"RANGE"}]
    });
    let mut created = false;
    for _ in 0..40 {
        if transport::seed_local(&endpoint, "DynamoDB_20120810.CreateTable", create.clone()).await {
            created = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(created, "DynamoDB Local did not create the table");
    for (version, amount) in [(1, 100), (2, 200)] {
        assert!(transport::seed_local(&endpoint, "DynamoDB_20120810.PutItem", json!({
            "TableName":"Inventory", "Item":{"id":{"S":"customer-1"}, "version":{"N":version.to_string()}, "amount":{"N":amount.to_string()}}
        })).await);
    }
    let mut config = config();
    config.key = vec!["id".into(), "version".into()];
    config.projection = vec![
        attr("id", AttributeKind::S, ColumnType::String),
        attr("version", AttributeKind::N, ColumnType::Int64),
        attr("amount", AttributeKind::N, ColumnType::Int64),
    ];
    let adapter =
        DynamoAdapter::with_transport(config, Transport::local(&endpoint, &egress()).unwrap())
            .unwrap();
    let schema = ResultSchema {
        columns: vec![
            Column::new("id", "id", ColumnType::String).key(),
            Column::new("version", "version", ColumnType::Int64).key(),
            Column::new("amount", "amount", ColumnType::Int64),
        ],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let params = BoundParameters {
        positional: vec![Value::String("customer-1".into()), Value::Int64(2)],
        index: [("customer".into(), 0), ("through".into(), 1)]
            .into_iter()
            .collect(),
    };
    let query_limits = Limits {
        max_rows: 10,
        timeout_ms: 30_000,
        ..limits()
    };
    let sql = "SELECT \"id\", \"version\", \"amount\" FROM \"Inventory\" WHERE \"id\" = ? AND \"version\" <= ?";
    let first = adapter
        .execute_with_schema(sql, &params, &identity(), query_limits, &schema)
        .await
        .expect("complete paginated read");
    assert_eq!(first.result.rows.len(), 2);
    assert!(!first.result.truncated);
    assert!(first
        .isolation
        .as_deref()
        .unwrap()
        .contains("no snapshot isolation"));
    let yaml = r#"
apiVersion: munarium.ioka.io/v1
kind: QueryContract
metadata: { name: customer-balances, version: 1 }
spec:
  source: fictional
  parameters:
    customer: { type: string, required: true }
    through: { type: int64, required: true }
  statementByDialect:
    dynamodb-partiql:
      inline: 'SELECT id, version, amount FROM Inventory WHERE id = :customer AND version <= :through'
  reads:
    tables: [Inventory]
    columns: [id, version, amount]
  result:
    columns:
      id: { type: string, key: true }
      version: { type: int64, key: true }
      amount: { type: int64 }
    columnOrder: [id, version, amount]
  verifiedQuestions:
    - question: customer balances
      parameters: { customer: customer-1, through: 2 }
      expect: { rows: 2 }
"#;
    let munarium_matrix_types::Asset::QueryContract(contract) =
        munarium_matrix_types::parse_asset(yaml).unwrap()
    else {
        panic!("expected a query contract");
    };
    let server = munarium_matrix_server_client::MockServer::new();
    let domains = std::collections::BTreeMap::new();
    let principal = identity();
    let context = munarium_matrix_workers::ExecuteContext {
        source_id: "fictional",
        source_version: 1,
        dialect: "dynamodb-partiql",
        pinned_domains: &domains,
        identity: &principal,
        authorization_class: munarium_matrix_core::AuthorizationClass::default(),
        source_limits: query_limits,
    };
    let (verified, fingerprint) = munarium_matrix_workers::verify_with_fingerprint(
        &adapter,
        &server,
        &contract,
        "fixture-tenant",
        &context,
    )
    .await
    .unwrap();
    assert_eq!(fingerprint, adapter.fingerprint.fingerprint);
    assert_eq!(verified.len(), 1);
    assert!(verified[0].ok, "{:?}", verified[0].failures);
    assert_eq!(server.evidence_count(), 1);
    assert!(verified[0].logical_result_hash.is_some());
    let limited = adapter
        .execute_with_schema(
            sql,
            &params,
            &identity(),
            Limits {
                max_rows: 1,
                ..query_limits
            },
            &schema,
        )
        .await
        .unwrap_err();
    assert_eq!(limited.code, "budget_exceeded");
    assert!(transport::seed_local(&endpoint, "DynamoDB_20120810.PutItem", json!({
        "TableName":"Inventory", "Item":{"id":{"S":"customer-1"}, "version":{"N":"2"}, "amount":{"N":"250"}}
    })).await);
    let second = adapter
        .execute_with_schema(sql, &params, &identity(), query_limits, &schema)
        .await
        .expect("second capture");
    assert_ne!(
        logical_result_hash(&first.result),
        logical_result_hash(&second.result)
    );
    drop(container);
    assert!(
        docker(&["inspect", &name]).is_none(),
        "emulator container should be removed"
    );
    eprintln!("DynamoDB Local PartiQL passed with {image}");
}
