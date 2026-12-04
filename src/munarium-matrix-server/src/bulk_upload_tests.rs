// SPDX-License-Identifier: Apache-2.0

use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use munarium_matrix_server_client::{
    HttpServerClient, ServerClient, UploadDocument, UploadOutcome,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

#[tokio::test]
async fn bulk_upload_reports_session_totals_across_chunks() {
    let chunks_seen = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/v1/ingest/bulk",
            post(|| async {
                // The manifest diff already found row-0.md.
                let needed: Vec<_> = (1..=501).map(|id| format!("row-{id}.md")).collect();
                Json(json!({ "bulk_id": "fixture", "needed": needed }))
            }),
        )
        .route(
            "/v1/ingest/bulk/fixture/chunk",
            post(
                |State(chunks_seen): State<Arc<AtomicUsize>>, Json(request): Json<Value>| async move {
                    // One file fails in the first chunk. The second response
                    // includes that failure and the skip from the manifest diff.
                    let (expected_files, first_id, stored) =
                        match chunks_seen.fetch_add(1, Ordering::Relaxed) {
                            0 => (500, 1, 499),
                            1 => (1, 501, 500),
                            index => panic!("unexpected upload chunk {index}"),
                        };
                    let files = request["files"].as_array().unwrap();
                    assert_eq!(files.len(), expected_files);
                    assert_eq!(files[0]["filename"], format!("row-{first_id}.md"));
                    Json(json!({ "stored": stored, "skipped_existing": 1, "failed": 1 }))
                },
            ),
        )
        .route(
            "/v1/ingest/bulk/fixture/complete",
            post(|| async { StatusCode::NO_CONTENT }),
        )
        .with_state(Arc::clone(&chunks_seen));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let client = HttpServerClient::new_http1(&url, "fixture", Duration::from_secs(10)).unwrap();
    let documents: Vec<_> = (0..502)
        .map(|id| UploadDocument {
            path: format!("row-{id}.md"),
            bytes: b"fixture\n".to_vec(),
            media_type: "text/markdown".into(),
            metadata: vec![],
        })
        .collect();

    let outcome = tokio::select! {
        outcome = client.bulk_upload("fixture", &documents) => outcome.unwrap(),
        stopped = async { axum::serve(listener, app).await } => {
            panic!("bulk upload stub stopped: {stopped:?}")
        }
    };
    assert_eq!(chunks_seen.load(Ordering::Relaxed), 2);
    assert_eq!(
        outcome,
        UploadOutcome {
            stored: 500,
            skipped_existing: 1,
            failed: 1,
        }
    );
}
