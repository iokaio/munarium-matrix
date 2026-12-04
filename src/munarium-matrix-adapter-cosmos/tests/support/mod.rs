// SPDX-License-Identifier: Apache-2.0
use base64::{engine::general_purpose::STANDARD, Engine as _};
use munarium_matrix_adapter::{EffectiveIdentity, Limits};
use munarium_matrix_core::checkpoint::Checkpoint;
use munarium_matrix_types::assets::DataSourceDoc;
use serde_json::json;

pub const CONTAINER: &str = "orders";
pub const DATABASE: &str = "matrix_fixture";
pub const COLUMNS: [&str; 6] = ["id", "region", "_ts", "units", "amount", "active"];

pub fn source(origin: &str, partition: bool) -> DataSourceDoc {
    // This harness constructs the document before the host assigns adapter
    // kinds. The constructor under test consumes the source configuration.
    let mut source = json!({
        "apiVersion":"munarium.ioka.io/v1","kind":"DataSource",
        "metadata":{"name":"fictional-cosmos","version":1},
        "spec":{
            "adapter":"landing",
            "credentialRef":"env:MATRIX_COSMOS_FIXTURE_KEY",
            "egress":{"allowHosts":["127.0.0.1"],"allowPrivateRanges":true},
            "connection":{
                "auth":"emulator_key","emulatorEndpoint":origin,"database":DATABASE,
                "columns":[
                    {"name":"id","type":"string"},
                    {"name":"region","type":"string"},
                    {"name":"_ts","type":"int64"},
                    {"name":"units","type":"int64"},
                    {"name":"amount","type":"decimal","scale":28},
                    {"name":"active","type":"bool","nullable":true}
                ]
            },
            "sync":{
                "mode":"watermark","deletes":{"kind":"unsupported"},
                "entity":{"table":CONTAINER,"key":["id","region"]},
                "projection":COLUMNS,
                "watermark":{"column":"_ts","tieBreak":"id","inclusive":false}
            }
        }
    });
    if partition {
        source["spec"]["connection"]["partitionKey"] = json!(["west"]);
        source["spec"]["sync"]["entity"]["key"] = json!(["id"]);
    }
    serde_json::from_value(source).unwrap()
}

pub fn fictional_key() -> String {
    STANDARD.encode([7; 32])
}

pub fn identity() -> EffectiveIdentity {
    EffectiveIdentity {
        class: None,
        credential_ref: None,
        principal: "source-native".into(),
    }
}

pub fn start() -> Checkpoint {
    Checkpoint::start("fictional-cosmos", CONTAINER, "1")
}

pub fn limits() -> Limits {
    Limits {
        max_rows: 10,
        max_bytes: 16 * 1024,
        timeout_ms: 8_000,
    }
}
