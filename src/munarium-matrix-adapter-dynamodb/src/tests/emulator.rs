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
