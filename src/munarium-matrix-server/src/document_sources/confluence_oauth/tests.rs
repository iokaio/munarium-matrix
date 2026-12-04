// SPDX-License-Identifier: Apache-2.0

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use axum::{http::StatusCode, routing::post, Json, Router};
use chrono::{TimeDelta, Utc};
use munarium_matrix_docsource::http::{EgressPolicy, HttpClient};
use munarium_matrix_store::{registry::confluence_grant_id, MatrixStore};
use munarium_matrix_types::{parse_asset, Asset};
use tokio::{sync::Notify, task::JoinHandle};

use super::*;
use crate::document_sources::confluence::tests::ASSET;

const INITIAL: &str = "fictional-initial-grant";
const ROTATED: &str = "fictional-rotated-grant";

struct Fixture {
    db: MatrixStore,
    store: PostgresRefreshStore,
    key_var: String,
    initial_var: String,
}

impl Fixture {
    async fn new() -> Self {
        static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
        let url = std::env::var("MUNARIUM_MATRIX_DOCSOURCE_TEST_DATABASE_URL")
            .expect("requires the disposable -Postgres database");
        let db = MatrixStore::connect(&url, 5)
            .await
            .expect("connect to test database");
        MIGRATED
            .get_or_init(|| async {
                db.migrate().await.expect("test migrations");
            })
            .await;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let key_id = format!("CONF_KEY_{id}").to_uppercase();
        let key_var = format!("MUNARIUM_MATRIX_SECRET_{key_id}");
        let initial_var = format!("MUNARIUM_MATRIX_TEST_CONF_INITIAL_{id}");
        std::env::set_var(&key_var, hex::encode([3; 32]));
        std::env::set_var(&initial_var, INITIAL);
        let tenant = format!("confluence-{id}");
        let asset = parse_asset(ASSET).unwrap();
        let Asset::DocumentSource(source) = &asset else {
            unreachable!()
        };
        assert!(asset.validate().is_empty());
        db.apply_asset(&tenant, &asset, ASSET).await.unwrap();
        let store = PostgresRefreshStore {
            pool: db.pool().clone(),
            tenant,
            asset_name: source.metadata.name.clone(),
            asset_version: 1,
            grant_id: confluence_grant_id(source).unwrap(),
            key_id,
            initial_ref: format!("env:{initial_var}"),
        };
        Self {
            db,
            store,
            key_var,
            initial_var,
        }
    }

    async fn seed(&self) -> OAuthSession {
        self.store
            .refresh(None, rotation(INITIAL))
            .await
            .expect("initial exchange")
    }

    async fn row(&self) -> Option<(i64, Vec<u8>)> {
        sqlx::query_as(
            "SELECT generation, sealed_tokens FROM matrix.confluence_oauth_tokens
             WHERE tenant_id = $1 AND asset_name = $2",
        )
        .bind(&self.store.tenant)
        .bind(&self.store.asset_name)
        .fetch_optional(self.db.pool())
        .await
        .unwrap()
    }

    async fn apply_version(&self, yaml: &str) -> PostgresRefreshStore {
        let asset = parse_asset(yaml).unwrap();
        let Asset::DocumentSource(source) = &asset else {
            unreachable!()
        };
        self.db
            .apply_asset(&self.store.tenant, &asset, yaml)
            .await
            .unwrap();
        PostgresRefreshStore {
            asset_version: source.metadata.version.try_into().unwrap(),
            grant_id: confluence_grant_id(source).unwrap(),
            ..self.store.clone()
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::env::remove_var(&self.key_var);
        std::env::remove_var(&self.initial_var);
    }
}

fn rotation(expected: &'static str) -> RefreshExchange {
    Box::new(move |value| {
        Box::pin(async move {
            assert!(
                value == expected,
                "exchange used the wrong refresh credential"
            );
            Ok(OAuthRotation {
                refresh_token: ROTATED.into(),
                access: Some(access()),
            })
        })
    })
}

fn access() -> OAuthAccess {
    OAuthAccess {
        token: "fictional-access".into(),
        scope: "read:page:confluence".into(),
        expires_at: Utc::now() + TimeDelta::minutes(5),
    }
}

fn no_exchange() -> RefreshExchange {
    Box::new(|_| panic!("unexpected OAuth exchange"))
}

struct Endpoint {
    address: String,
    calls: Arc<AtomicUsize>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    task: JoinHandle<()>,
}

impl Endpoint {
    async fn start(status: StatusCode, pause_first: bool) -> Self {
        let calls = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let handler = {
            let (calls, entered, release) = (calls.clone(), entered.clone(), release.clone());
            move |Json(token): Json<String>| async move {
                assert!(
                    token == ROTATED,
                    "HTTP exchange used the wrong refresh credential"
                );
                let call = calls.fetch_add(1, Ordering::SeqCst);
                if pause_first && call == 0 {
                    entered.notify_one();
                    release.notified().await;
                }
                status
            }
        };
        let app = Router::new().route("/token", post(handler));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/token", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            address,
            calls,
            entered,
            release,
            task,
        }
    }

    fn exchange(&self) -> RefreshExchange {
        let url = self.address.parse().unwrap();
        let http = HttpClient::new(
            EgressPolicy::new(vec!["127.0.0.1".into()]),
            Default::default(),
        )
        .unwrap();
        Box::new(move |token| {
            Box::pin(async move {
                let request = http.request(axum::http::Method::POST, url).json(&token);
                let response =
                    http.send_without_token(request, DB_TIMEOUT)
                        .await
                        .map_err(|error| {
                            if error == DocError::Invalid {
                                DocError::Denied
                            } else {
                                error
                            }
                        })?;
                if response.status() != StatusCode::OK {
                    return Err(DocError::Denied);
                }
                Ok(OAuthRotation {
                    refresh_token: "fictional-next-grant".into(),
                    access: Some(access()),
                })
            })
        })
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_refreshers_share_one_committed_generation() {
    let fixture = Fixture::new().await;
    let seed = fixture.seed().await;
    let endpoint = Endpoint::start(StatusCode::OK, true).await;
    let refresh = || {
        let store = fixture.store.clone();
        let exchange = endpoint.exchange();
        tokio::spawn(async move { store.refresh(Some(seed.generation), exchange).await })
    };
    let first = refresh();
    tokio::time::timeout(DB_TIMEOUT, endpoint.entered.notified())
        .await
        .unwrap();
    let second = refresh();
    // Observe the PostgreSQL row wait while the first transaction is still
    // inside HTTP. A second HTTP call would complete before the first is released.
    let waited = tokio::time::timeout(DB_TIMEOUT, async {
        loop {
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                     SELECT 1 FROM pg_stat_activity
                     WHERE datname = current_database() AND wait_event = 'transactionid'
                       AND query LIKE '%FROM matrix.confluence_oauth_tokens%'
                 )",
            )
            .fetch_one(fixture.db.pool())
            .await
            .unwrap();
            if blocked || second.is_finished() {
                break blocked;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    endpoint.release.notify_one();
    let a = first.await.unwrap();
    let b = second.await.unwrap();
    assert_eq!(
        endpoint.calls.load(Ordering::SeqCst),
        1,
        "two HTTP refreshes for one generation"
    );
    assert!(
        waited.unwrap(),
        "the second replica never waited on the row"
    );
    let a = a.expect("the first replica got a session");
    let b = b.expect("the second replica got a session");
    assert_eq!(a.generation, seed.generation + 1);
    assert_eq!(a.generation, b.generation);
    assert!(a.access.token == b.access.token);
    assert_eq!(fixture.row().await.unwrap().0, a.generation);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn failed_http_exchange_rolls_back_rotation() {
    let fixture = Fixture::new().await;
    let seed = fixture.seed().await;
    let old = fixture.row().await.unwrap();
    let endpoint = Endpoint::start(StatusCode::BAD_REQUEST, false).await;
    let result = fixture
        .store
        .refresh(Some(seed.generation), endpoint.exchange())
        .await;
    assert_eq!(result.err(), Some(DocError::Denied));
    assert_eq!(endpoint.calls.load(Ordering::SeqCst), 1);
    assert!(
        fixture.row().await.unwrap() == old,
        "failed HTTP exchange changed the row"
    );
    assert!(fixture
        .store
        .refresh(Some(seed.generation), rotation(ROTATED))
        .await
        .is_ok());
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn failed_commit_reports_rebootstrap_and_does_not_replay() {
    let fixture = Fixture::new().await;
    let seed = fixture.seed().await;
    let previous = fixture.row().await.unwrap();
    let name = format!("test_confluence_commit_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!(
        "CREATE FUNCTION matrix.{name}() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN RAISE EXCEPTION 'test deferred commit failure'; END; $$",
    ))
    .execute(fixture.db.pool())
    .await
    .unwrap();
    sqlx::query(&format!(
        "CREATE CONSTRAINT TRIGGER {name} AFTER UPDATE ON matrix.confluence_oauth_tokens
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.tenant_id = '{}')
         EXECUTE FUNCTION matrix.{name}()",
        fixture.store.tenant
    ))
    .execute(fixture.db.pool())
    .await
    .unwrap();
    let endpoint = Endpoint::start(StatusCode::OK, false).await;
    let result = fixture
        .store
        .refresh(Some(seed.generation), endpoint.exchange())
        .await;
    sqlx::query(&format!(
        "DROP TRIGGER {name} ON matrix.confluence_oauth_tokens"
    ))
    .execute(fixture.db.pool())
    .await
    .unwrap();
    sqlx::query(&format!("DROP FUNCTION matrix.{name}()"))
        .execute(fixture.db.pool())
        .await
        .unwrap();
    assert_eq!(result.err(), Some(DocError::OAuthRebootstrapRequired));
    assert_eq!(endpoint.calls.load(Ordering::SeqCst), 1);
    assert!(
        fixture.row().await.unwrap() == previous,
        "a failed commit changed the row"
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn wrong_key_and_cross_grant_ciphertext_fail_closed() {
    let fixture = Fixture::new().await;
    fixture.seed().await;
    std::env::set_var(&fixture.key_var, hex::encode([4; 32]));
    assert_eq!(
        fixture.store.refresh(None, no_exchange()).await.err(),
        Some(DocError::Denied)
    );
    std::env::set_var(&fixture.key_var, hex::encode([3; 32]));
    let (generation, sealed) = fixture.row().await.unwrap();
    let next = fixture
        .apply_version(
            &ASSET
                .replace("version: 1", "version: 2")
                .replace("identity: sample-grant", "identity: another-grant"),
        )
        .await;
    assert!(
        fixture.row().await.is_none(),
        "retired grant retained its row"
    );
    sqlx::query(
        "INSERT INTO matrix.confluence_oauth_tokens
         (tenant_id, asset_name, asset_version, grant_id, key_id, generation, sealed_tokens)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(&next.tenant)
    .bind(&next.asset_name)
    .bind(next.asset_version)
    .bind(&next.grant_id)
    .bind(&next.key_id)
    .bind(generation)
    .bind(sealed)
    .execute(fixture.db.pool())
    .await
    .unwrap();
    assert_eq!(
        next.refresh(None, no_exchange()).await.err(),
        Some(DocError::Denied)
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn asset_versions_preserve_the_same_grant_and_removal_deletes_it() {
    let fixture = Fixture::new().await;
    let seed = fixture.seed().await;
    let next = fixture
        .apply_version(&ASSET.replace("version: 1", "version: 2").replace(
            "fullScanIntervalSeconds: \"60\"",
            "fullScanIntervalSeconds: \"120\"",
        ))
        .await;
    let kept = next
        .refresh(None, no_exchange())
        .await
        .expect("same grant was preserved");
    assert_eq!(kept.generation, seed.generation);
    assert_eq!(
        fixture.store.refresh(None, no_exchange()).await.err(),
        Some(DocError::Denied)
    );
    sqlx::query(
        "DELETE FROM matrix.assets WHERE tenant_id = $1 AND kind = 'DocumentSource' AND name = $2",
    )
    .bind(&next.tenant)
    .bind(&next.asset_name)
    .execute(fixture.db.pool())
    .await
    .unwrap();
    assert!(
        fixture.row().await.is_none(),
        "asset deletion retained its credential"
    );
    assert_eq!(
        next.refresh(None, no_exchange()).await.err(),
        Some(DocError::Denied)
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn bootstrap_reads_the_reference_until_the_first_commit() {
    let fixture = Fixture::new().await;
    std::env::remove_var(&fixture.initial_var);
    assert_eq!(
        fixture.store.refresh(None, no_exchange()).await.err(),
        Some(DocError::Denied)
    );
    assert!(fixture.row().await.is_none());
    std::env::set_var(&fixture.initial_var, INITIAL);
    let seed = fixture.seed().await;
    assert_eq!(seed.generation, 1);
    let (_, sealed) = fixture.row().await.unwrap();
    assert!(!sealed
        .windows(ROTATED.len())
        .any(|window| window == ROTATED.as_bytes()));
    std::env::remove_var(&fixture.initial_var);
    let renewed = fixture
        .store
        .refresh(Some(seed.generation), rotation(ROTATED))
        .await;
    assert_eq!(renewed.unwrap().generation, 2);
}
