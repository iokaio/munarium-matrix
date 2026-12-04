// SPDX-License-Identifier: Apache-2.0
mod support;

use std::process::Command;
use std::time::{Duration, Instant};

use munarium_matrix_adapter::{ReadMode, SourceAdapter};
use munarium_matrix_adapter_cosmos::CosmosAdapter;
use munarium_matrix_core::checkpoint::SyncMode;
use reqwest::{Client, StatusCode};
use serde_json::json;
use support::{fictional_key, identity, limits, source, start, CONTAINER, DATABASE};

const MCR: &str = "mcr.microsoft.com/cosmosdb/linux/azure-cosmos-emulator";
const AMD64: &str = "sha256:56ceb8385f33c873fddecb36a2ed6a9b13b44b083c68f2cc5629c96934035cd6";
const ARM64: &str = "sha256:33cbb11869b805a0a7d8af16680ae5f57602268b6291ac86ff4c5d36975cb";

struct Container(String);

impl Drop for Container {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["stop", &self.0]).output();
    }
}

#[tokio::test]
#[ignore = "opt in with --ignored --nocapture to start the Microsoft Linux emulator"]
async fn official_emulator_snapshot_and_watermark() {
    let Ok(info) = Command::new("docker")
        .args(["info", "--format", "{{.OSType}}/{{.Architecture}}"])
        .output()
    else {
        eprintln!("SKIP: Docker CLI unavailable");
        return;
    };
    if !info.status.success() {
        eprintln!("SKIP: Docker daemon unavailable");
        return;
    }
    let platform = String::from_utf8(info.stdout).unwrap();
    let digest = match platform.trim() {
        "linux/x86_64" | "linux/amd64" => AMD64,
        "linux/aarch64" | "linux/arm64" => ARM64,
        _ => {
            eprintln!(
                "SKIP: the pinned Cosmos emulator requires a Linux AMD64 or ARM64 Docker daemon"
            );
            return;
        }
    };
    let name = format!("cv-cosmos-nosql-{}", std::process::id());
    let image = format!("{MCR}@{digest}");
    let result = Command::new("docker")
        .args([
            "run",
            "--rm",
            "-d",
            "--name",
            &name,
            "-p",
            "127.0.0.1::8081",
            &image,
        ])
        .output()
        .expect("Docker CLI is available");
    assert!(
        result.status.success(),
        "could not start the pinned Cosmos emulator container"
    );
    let container = Container(name);
    let port = Command::new("docker")
        .args(["port", &container.0, "8081/tcp"])
        .output()
        .unwrap();
    assert!(
        port.status.success(),
        "could not discover the emulator loopback port"
    );
    let binding = String::from_utf8(port.stdout).unwrap();
    let port = binding
        .trim()
        .strip_prefix("127.0.0.1:")
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let origin = format!("http://127.0.0.1:{port}");

    // Only the disposable test setup issues writes. vNext does not enforce
    // authorization. The adapter still sends its normal emulator HMAC header.
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let started = Instant::now();
    loop {
        let response = client
            .post(format!("{origin}/dbs"))
            .header("x-ms-version", "2018-12-31")
            .json(&json!({"id":DATABASE}))
            .send()
            .await;
        match response {
            Ok(response) if response.status() == StatusCode::CREATED => break,
            Ok(response) if response.status().is_client_error() => {
                panic!(
                    "emulator rejected database fixture with HTTP {}",
                    response.status()
                );
            }
            _ => assert!(
                started.elapsed() < Duration::from_secs(75),
                "emulator never became ready"
            ),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let container_url = format!("{origin}/dbs/{DATABASE}/colls");
    let response = client.post(&container_url)
        .header("x-ms-version", "2018-12-31")
        .header("x-ms-offer-throughput", "400")
        .json(&json!({
            "id":CONTAINER,
            "partitionKey":{"paths":["/region"],"kind":"Hash","version":2},
            "indexingPolicy":{
                "automatic":true,"indexingMode":"consistent",
                "includedPaths":[{"path":"/*"}],"excludedPaths":[],
                "compositeIndexes":[[{"path":"/_ts","order":"ascending"},{"path":"/id","order":"ascending"}]]
            }
        }))
        .send().await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::CREATED,
        "emulator collection fixture"
    );
    for (id, region) in [("a", "west"), ("b", "west"), ("a", "east")] {
        let response = client.post(format!("{container_url}/{CONTAINER}/docs"))
            .header("x-ms-version", "2018-12-31")
            .header("x-ms-documentdb-partitionkey", json!([region]).to_string())
            .json(&json!({"id":id,"region":region,"units":5,"amount":0.125,"active":null,"undeclared":"ignored"}))
            .send().await.unwrap();
        assert_eq!(
            response.status(),
            StatusCode::CREATED,
            "emulator document fixture"
        );
    }

    let cross = source(&origin, false);
    let adapter = CosmosAdapter::from_source(&cross, |_| Ok::<_, ()>(fictional_key())).unwrap();
    assert!(adapter.probe().await.unwrap().reachable);
    let projection = &cross.spec.sync.as_ref().unwrap().projection;
    let all = adapter
        .read_batch(
            CONTAINER,
            projection,
            &start(),
            ReadMode::of(SyncMode::Snapshot),
            &identity(),
            limits(),
        )
        .await
        .unwrap();
    assert_eq!(all.records.len(), 3);
    assert_eq!(all.excluded, 0);
    assert!(all.snapshot_marker.is_none());
    assert!(all.records.iter().any(|record| record.row_key == "a~east"));
    assert!(all.records.iter().any(|record| record.row_key == "a~west"));
    assert_eq!(all.records[0].cells.len(), 6);
    assert_eq!(
        all.records[0].cells[4].canonical_text().as_deref(),
        Some("0.1250000000000000000000000000")
    );

    let west = source(&origin, true);
    let adapter = CosmosAdapter::from_source(&west, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let sync = west.spec.sync.unwrap();
    let read = ReadMode::watermark(sync.watermark.as_ref().unwrap());
    let mut budget = limits();
    budget.max_rows = 1;
    let batch = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            read,
            &identity(),
            budget,
        )
        .await
        .unwrap();
    assert_eq!(batch.records.len(), 1);
    assert_eq!(batch.records[0].row_key, "a");
    assert_eq!(batch.excluded, 1);
    let checkpoint = batch.next_checkpoint.unwrap();
    let second = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &checkpoint,
            read,
            &identity(),
            budget,
        )
        .await
        .unwrap();
    assert_eq!(second.records.len(), 1);
    assert_eq!(second.records[0].row_key, "b");
    assert_eq!(second.excluded, 0);
    let checkpoint = second.next_checkpoint.unwrap();
    let resumed = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &checkpoint,
            read,
            &identity(),
            limits(),
        )
        .await
        .unwrap();
    assert!(resumed.records.is_empty());
    assert!(resumed.next_checkpoint.is_none());
}
