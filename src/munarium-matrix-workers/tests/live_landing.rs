// SPDX-License-Identifier: Apache-2.0
//! Mode A against a disposable Server with two independent tenant credentials.

use munarium_matrix_adapter::Limits;
use munarium_matrix_adapter_landing::LandingAdapter;
use munarium_matrix_core::checkpoint::{Checkpoint, DriftPolicy};
use munarium_matrix_core::RENDER_VERSION;
use munarium_matrix_server_client::{HttpServerClient, ServerClient, ServerError};
use munarium_matrix_types::contract::ArtifactKind;
use munarium_matrix_types::{parse_asset, Asset};
use munarium_matrix_workers::{run_sync, ResolvedClass, SyncRequest};
use std::{path::Path, time::Duration};

#[tokio::test]
#[ignore = "requires a disposable live Server; see fixtures/clearview/README.md"]
async fn landing_upload_replay_and_count_evidence_survive_a_real_peer() {
    let url = std::env::var("MUNARIUM_MATRIX_LIVE_SERVER_URL").expect("test Server URL");
    let token = std::env::var("MUNARIUM_MATRIX_LIVE_SERVER_TOKEN").expect("test tenant credential");
    let other_token =
        std::env::var("MUNARIUM_MATRIX_LIVE_OTHER_TENANT_TOKEN").expect("other tenant credential");
    let tenant = std::env::var("MUNARIUM_MATRIX_LIVE_TENANT").expect("test tenant");
    let peer = HttpServerClient::new_http1(&url, &token, Duration::from_secs(30)).unwrap();
    let other = HttpServerClient::new_http1(&url, &other_token, Duration::from_secs(30)).unwrap();
    let Asset::DataSource(source) = parse_asset(include_str!(
        "../../../fixtures/clearview/landing/public.source.yaml"
    ))
    .unwrap() else {
        panic!("expected the public fixture DataSource");
    };
    let sync = source.spec.sync.as_ref().unwrap();
    let entity = &sync.entity.table;
    let source_id = source.metadata.name.as_str();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/clearview/landing");
    let original = LandingAdapter::new_file(source_id, root.join("public-v1"), "manifest.json");
    let revised = LandingAdapter::new_file(source_id, root.join("public-v2"), "manifest.json");
    let class = ResolvedClass {
        name: "public".into(),
        access_level: 0,
        compartments: vec![],
        credential_ref: Some("fixture-public-reader".into()),
    };
    let mut req = SyncRequest {
        tenant: &tenant,
        source_id,
        source_version: source.metadata.version,
        entity,
        projection: &sync.projection,
        key_columns: &sync.entity.key,
        mode: sync.mode,
        watermark: sync.watermark.as_ref(),
        class: &class,
        checkpoint: Checkpoint::start(source_id, entity, RENDER_VERSION),
        limits: Limits {
            max_rows: 100,
            max_bytes: 1 << 20,
            timeout_ms: 5000,
        },
        drift_policy: DriftPolicy::Refuse,
        known_fingerprint: None,
        retention_days: None,
    };

    let first = run_sync(&original, &peer, &req).await.unwrap();
    assert_eq!((first.documents_uploaded, first.documents_skipped), (2, 0));
    let id = first.count_evidence_id.as_deref().expect("sealed count");
    let manifest = peer.get_evidence(id).await.unwrap();
    assert_eq!(manifest.kind, ArtifactKind::Count);
    assert_eq!(manifest.tenant, tenant);
    assert_eq!(manifest.source.source_id, source_id);
    assert_eq!(manifest.completeness.rows_covered, Some(2));
    assert_eq!(
        manifest.snapshot_vector[0].marker.as_deref(),
        Some("public-v1")
    );
    let denied = other.get_evidence(id).await.unwrap_err();
    assert!(matches!(
        denied,
        ServerError::Problem {
            status: 403 | 404,
            ..
        }
    ));

    let replay = run_sync(&original, &peer, &req).await.unwrap();
    assert_eq!(
        (replay.documents_uploaded, replay.documents_skipped),
        (0, 2)
    );
    assert_eq!(replay.count_evidence_id.as_deref(), Some(id));

    req.checkpoint = first.next_checkpoint.unwrap();
    req.known_fingerprint = req.checkpoint.schema_fingerprint.clone();
    let advanced = run_sync(&revised, &peer, &req).await.unwrap();
    assert_eq!(
        (advanced.documents_uploaded, advanced.documents_skipped),
        (2, 1)
    );
    assert_eq!(
        advanced.next_checkpoint.unwrap().event_position.as_deref(),
        Some("public-v2")
    );
    let new_id = advanced
        .count_evidence_id
        .as_deref()
        .expect("revised count");
    assert_ne!(new_id, id);
    assert_eq!(
        peer.get_evidence(new_id)
            .await
            .unwrap()
            .completeness
            .rows_covered,
        Some(3)
    );
    assert_eq!(peer.get_evidence(id).await.unwrap(), manifest);
}
