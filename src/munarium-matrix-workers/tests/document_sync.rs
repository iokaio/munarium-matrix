// SPDX-License-Identifier: Apache-2.0
//! Stateful worker coverage. Run with the URL of a disposable Matrix database.

use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use chrono::Utc;
use munarium_matrix_docsource::{
    AclSupport, ChangeDetection, ChangePage, Cursor, DocCapabilities, DocChange, DocLimits,
    DocPosture, DocumentRef, DocumentSource, FetchedDocument, LogicalPath, PrincipalKind,
    ReadPrincipal, Result,
};
use munarium_matrix_server_client::{MockServer, ServerClient, ServerError};
use munarium_matrix_store::{document_sources::DocumentSourceKey, new_id, MatrixStore};
use munarium_matrix_types::{parse_asset, Asset};
use munarium_matrix_workers::document_sync::run_document_sync;

const ASSET: &str = r#"
apiVersion: munarium.ioka.io/v1
kind: DocumentSource
metadata: {name: manuals, version: 1}
spec:
  connector: box
  connection: {settings: {baseUrl: "https://example.com"}}
  egress: {allowHosts: [example.com]}
  scope: {id: "example-tenant/site-1", pathPrefix: manuals, mediaTypes: [text/plain]}
  maxBytes: 1024
  serverTargets:
    readers: {label: manuals, pathPrefix: uploads/readers, principal: loader, credentialRef: env:MANUAL_INGEST}
  aclMapping: { "group:reader-group": readers }
  unmapped: skip
"#;

struct Source {
    pages: BTreeMap<String, ChangePage>,
    cancel_on_fetch: Option<(String, Arc<AtomicBool>)>,
}

#[async_trait::async_trait]
impl DocumentSource for Source {
    fn kind(&self) -> &'static str {
        "box"
    }
    fn connector_version(&self) -> &'static str {
        "test"
    }
    fn capabilities(&self) -> DocCapabilities {
        DocCapabilities {
            change_detection: ChangeDetection::FeedWithDeletions,
            acl_support: AclSupport::PerItem,
            native_export: false,
            version_pinning: true,
        }
    }
    async fn probe(&self) -> Result<DocPosture> {
        unreachable!("sync never uses a probe as proof of item access")
    }
    async fn list_changes(&self, cursor: Option<&Cursor>, _: DocLimits) -> Result<ChangePage> {
        Ok(self.pages[cursor.map_or("", Cursor::as_str)].clone())
    }
    async fn fetch(&self, item: &DocumentRef, _: DocLimits) -> Result<FetchedDocument> {
        if let Some((id, flag)) = &self.cancel_on_fetch {
            if id == &item.id {
                flag.store(true, Ordering::Release);
            }
        }
        Ok(FetchedDocument {
            media_type: item.media_type.clone(),
            version: item.version.clone(),
            bytes: format!("content for {} {}", item.id, item.version).into_bytes(),
        })
    }
}

fn item(id: &str, mapped: bool) -> DocumentRef {
    DocumentRef {
        id: id.into(),
        scope: "example-tenant/site-1".into(),
        path: LogicalPath::new(format!("manuals/{id}.txt")).unwrap(),
        version: "version-1".into(),
        size: None,
        media_type: "text/plain".into(),
        modified_at: Utc::now(),
        export_media_type: None,
        read_principals: if mapped {
            vec![ReadPrincipal {
                kind: PrincipalKind::Group,
                id: "reader-group".into(),
            }]
        } else {
            vec![ReadPrincipal {
                kind: PrincipalKind::User,
                id: "unknown-reader".into(),
            }]
        },
    }
}

fn page(changes: Vec<DocChange>, next: &str, more: bool) -> ChangePage {
    ChangePage {
        changes,
        next_cursor: Some(Cursor::new(next)),
        skipped: Vec::new(),
        more,
    }
}

fn setup(pages: &[(&str, ChangePage)]) -> Source {
    Source {
        pages: pages
            .iter()
            .map(|(cursor, page)| (cursor.to_string(), page.clone()))
            .collect(),
        cancel_on_fetch: None,
    }
}

async fn store() -> MatrixStore {
    static MIGRATION_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let url = std::env::var("MUNARIUM_MATRIX_DOCSOURCE_TEST_DATABASE_URL")
        .expect("opt in by setting MUNARIUM_MATRIX_DOCSOURCE_TEST_DATABASE_URL for an owned disposable database");
    let store = MatrixStore::connect(&url, 2)
        .await
        .expect("test database is reachable");
    let _migration = MIGRATION_LOCK.lock().await;
    store.migrate().await.expect("migration 0008 applies");
    store
}

fn spec() -> Box<munarium_matrix_types::DocumentSourceDoc> {
    let parsed = parse_asset(ASSET).unwrap();
    assert!(parsed.validate().is_empty(), "{:?}", parsed.validate());
    let Asset::DocumentSource(doc) = parsed else {
        unreachable!()
    };
    doc
}

fn key() -> DocumentSourceKey {
    DocumentSourceKey {
        tenant: new_id("docsrc-test"),
        asset_ref: "manuals@1".into(),
    }
}

fn client(server: &MockServer) -> BTreeMap<String, Box<dyn ServerClient>> {
    BTreeMap::from([(
        "readers".into(),
        Box::new(server.clone()) as Box<dyn ServerClient>,
    )])
}

async fn cursor(store: &MatrixStore, key: &DocumentSourceKey) -> Option<String> {
    store
        .begin_document_page(key)
        .await
        .unwrap()
        .cursor()
        .map(str::to_owned)
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn upload_failure_preserves_cursor_and_replayed_page_is_idempotent() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = AtomicBool::new(false);
    let source = setup(&[(
        "",
        page(
            vec![DocChange::Upsert {
                item: item("a", true),
            }],
            "next",
            false,
        ),
    )]);

    *server.fail_next.lock().unwrap() =
        Some(ServerError::Transport("fixture-secret-marker".into()));
    let error = run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
        .await
        .unwrap_err();
    assert!(!format!("{error:?} {error}").contains("fixture-secret-marker"));
    assert_eq!(cursor(&store, &key).await, None);
    assert_eq!(server.document_count(), 0);

    run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(cursor(&store, &key).await.as_deref(), Some("next"));
    assert_eq!(server.document_count(), 1);

    let replay = setup(&[(
        "next",
        page(
            vec![DocChange::Upsert {
                item: item("a", true),
            }],
            "after-replay",
            false,
        ),
    )]);
    let result = run_document_sync(&store, &key, &replay, &spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(result.meter.skips["unchanged"], 1);
    assert_eq!(server.document_count(), 1);
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn deletion_and_acl_removal_queue_denial_without_deleting_or_falling_back() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = AtomicBool::new(false);
    let source = setup(&[
        (
            "",
            page(
                vec![
                    DocChange::Upsert {
                        item: item("revoked", true),
                    },
                    DocChange::Upsert {
                        item: item("deleted", true),
                    },
                ],
                "acl",
                true,
            ),
        ),
        (
            "acl",
            page(
                vec![
                    DocChange::AccessChanged {
                        item: item("revoked", false),
                    },
                    DocChange::Delete {
                        id: "deleted".into(),
                        scope: spec.scope.id.clone(),
                    },
                    DocChange::Upsert {
                        item: item("unmapped", false),
                    },
                ],
                "next",
                false,
            ),
        ),
    ]);
    let result = run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
        .await
        .unwrap();
    assert_eq!(result.meter.skips["unmapped"], 2);
    assert_eq!(server.document_count(), 2);
    let events = store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].reason, "acl_removed");
    assert_eq!(events[1].reason, "deleted");
    assert!(events.iter().all(
        |event| event.server_path.is_some() && event.mapped_class.as_deref() == Some("readers")
    ));
    assert!(store
        .acknowledge_document_denial("another-tenant", &events[0].id)
        .await
        .is_err());
    store
        .acknowledge_document_denial(&key.tenant, &events[0].id)
        .await
        .unwrap();
    store
        .acknowledge_document_denial(&key.tenant, &events[0].id)
        .await
        .unwrap();
    let remaining = store
        .list_document_denials(&key.tenant, "", 10)
        .await
        .unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, events[1].id);
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn tenant_site_and_path_mixups_refuse_the_page_before_any_upload() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = AtomicBool::new(false);
    for (scope, path) in [
        ("wrong-tenant/site-1", "manuals/b.txt"),
        ("example-tenant/wrong-site", "manuals/b.txt"),
        ("example-tenant/site-1", "manuals-other/b.txt"),
    ] {
        let mut bad = item("b", true);
        bad.scope = scope.into();
        bad.path = LogicalPath::new(path).unwrap();
        let source = setup(&[(
            "",
            page(
                vec![
                    DocChange::Upsert {
                        item: item("a", true),
                    },
                    DocChange::Upsert { item: bad },
                ],
                "next",
                false,
            ),
        )]);
        let refusal = run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
            .await
            .unwrap_err();
        assert_eq!(refusal.code, "policy_denied");
        assert_eq!(cursor(&store, &key).await, None);
        assert_eq!(server.document_count(), 0);
    }
}

#[tokio::test]
#[ignore = "requires an opt-in disposable PostgreSQL database"]
async fn cancellation_during_fetch_leaves_the_last_committed_page_and_no_partial_ingest() {
    let store = store().await;
    let key = key();
    let spec = spec().spec;
    let server = MockServer::new();
    let clients = client(&server);
    let cancel = Arc::new(AtomicBool::new(false));
    let mut source = setup(&[
        (
            "",
            page(
                vec![DocChange::Upsert {
                    item: item("a", true),
                }],
                "page-two",
                true,
            ),
        ),
        (
            "page-two",
            page(
                vec![
                    DocChange::Upsert {
                        item: item("b", true),
                    },
                    DocChange::Upsert {
                        item: item("c", true),
                    },
                ],
                "next",
                false,
            ),
        ),
    ]);
    source.cancel_on_fetch = Some(("c".into(), cancel.clone()));
    let outcome = run_document_sync(&store, &key, &source, &spec, &clients, &cancel)
        .await
        .unwrap();
    assert!(outcome.cancelled);
    assert_eq!(outcome.pages, 1);
    assert_eq!(cursor(&store, &key).await.as_deref(), Some("page-two"));
    assert_eq!(server.document_count(), 1);
}
