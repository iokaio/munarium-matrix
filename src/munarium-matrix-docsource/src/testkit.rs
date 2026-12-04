// SPDX-License-Identifier: Apache-2.0
//! Scripted HTTP fixtures and the connector conformance runner. The fixture
//! supplies vendor-specific responses, while the runner owns the assertions.

use std::{
    collections::{BTreeSet, VecDeque},
    fmt,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use axum::{
    body::{to_bytes, Body},
    extract::State,
    http::{HeaderMap, Method, Request, Response, StatusCode},
    Router,
};
use reqwest::Url;

use crate::{
    AclSupport, ChangeDetection, Cursor, DocChange, DocError, DocLimits, DocumentRef,
    DocumentSource, LogicalPath,
};

pub struct ScriptedResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Body,
}

impl ScriptedResponse {
    pub fn new(status: StatusCode, body: impl Into<Body>) -> Self {
        Self {
            status,
            headers: HeaderMap::new(),
            body: body.into(),
        }
    }

    pub fn json(value: serde_json::Value) -> Self {
        let mut response = Self::new(StatusCode::OK, value.to_string());
        response
            .headers
            .insert("content-type", "application/json".parse().unwrap());
        response
    }
}

#[derive(Clone)]
pub struct RecordedRequest {
    pub method: Method,
    pub path_and_query: String,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    pub received_at: tokio::time::Instant,
}

impl fmt::Debug for RecordedRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordedRequest")
            .field("method", &self.method)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Script {
    responses: VecDeque<ScriptedResponse>,
    requests: Vec<RecordedRequest>,
}

/// Binds only an ephemeral numeric loopback port. Automatically aborts its
/// task when dropped. Unexpected calls are recorded and receive HTTP 500.
pub struct FakeHttp {
    pub base_url: Url,
    script: Arc<Mutex<Script>>,
    task: tokio::task::JoinHandle<()>,
}

impl FakeHttp {
    pub async fn start(responses: impl IntoIterator<Item = ScriptedResponse>) -> Self {
        let script = Arc::new(Mutex::new(Script {
            responses: responses.into_iter().collect(),
            ..Script::default()
        }));
        let router = Router::new().fallback(handle).with_state(script.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            base_url,
            script,
            task,
        }
    }

    pub fn push(&self, response: ScriptedResponse) {
        self.script.lock().unwrap().responses.push_back(response);
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.script.lock().unwrap().requests.clone()
    }

    pub fn remaining(&self) -> usize {
        self.script.lock().unwrap().responses.len()
    }
}

impl Drop for FakeHttp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn handle(State(state): State<Arc<Mutex<Script>>>, request: Request<Body>) -> Response<Body> {
    let received_at = tokio::time::Instant::now();
    let (parts, body) = request.into_parts();
    let body = match to_bytes(body, 16 * 1024 * 1024).await {
        Ok(body) => body.to_vec(),
        Err(_) => return Response::builder().status(413).body(Body::empty()).unwrap(),
    };
    let mut state = state.lock().unwrap();
    state.requests.push(RecordedRequest {
        method: parts.method,
        path_and_query: parts.uri.to_string(),
        headers: parts.headers,
        body,
        received_at,
    });
    let reply = state
        .responses
        .pop_front()
        .unwrap_or_else(|| ScriptedResponse::new(StatusCode::INTERNAL_SERVER_ERROR, ""));
    let mut response = Response::new(reply.body);
    *response.status_mut() = reply.status;
    *response.headers_mut() = reply.headers;
    response
}

/// The fixture scripts one independent scenario per call. Keep the fake
/// alive in the fixture while the runner holds (or reopens) a connector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scenario {
    /// Three or more pages. Each has at least one distinct upsert.
    Pagination,
    /// A page fails after some metadata was seen. Reopen from the same
    /// cursor and return the full, ordered page on the next attempt.
    MidPageFailure,
    /// Final 429 with a documented Retry-After of three seconds.
    Throttled,
    /// Expire the initial token. The first list succeeds with its replacement.
    /// The second list is rejected twice, surfacing Denied.
    TokenRefresh,
    /// The first page contains an item `old/report.txt`. The second contains
    /// a move of that item to `new/report.txt`.
    Rename,
    /// An upsert followed by a fetch of a different version.
    VersionRace,
    /// Two pages upserting the same ID with different bytes and versions.
    Replacement,
    /// Two pages, upsert followed by delete when supported.
    Deletion,
    /// Two pages, upsert followed by a strictly smaller read ACL when supported.
    AclRemoval,
    /// Upsert a valid item. The runner spoofs the item's scope before fetch.
    WrongScope,
    /// The first listed item exceeds the runner's fetch byte limit.
    Oversize,
    /// No changes and at least one UnsupportedMedia skip.
    UnsupportedMedia,
    /// No changes and at least one Invalid skip or a typed Invalid refusal.
    InvalidPath,
    /// The configured route attempts to use a host outside allowHosts.
    WrongHost,
    /// Refuse a request whose URL, token or error body contains the marker.
    Redaction,
}

#[async_trait]
pub trait ConnectorFixture: Send {
    /// Start the vendor-shaped fixture and open its source.
    async fn start(&mut self, scenario: Scenario) -> Box<dyn DocumentSource>;

    /// Rebuild the connector from the same configured source and fake state,
    /// with no connector state carried from the previous instance.
    async fn reopen(&mut self) -> Box<dyn DocumentSource>;

    /// Assert protocol behavior for the completed scenario using the fake's
    /// recorded calls, e.g. actual refreshed authorization, request count,
    /// Retry-After wait, tenant boundary and supported conditional headers.
    fn verify_requests(&self, scenario: Scenario);

    fn redaction_marker(&self) -> &str;
}

fn upsert(change: &DocChange) -> &DocumentRef {
    match change {
        DocChange::Upsert { item } => item,
        other => panic!("expected an upsert, got {other:?}"),
    }
}

/// Panics at the first failing invariant. Use it in each connector crate's
/// async tests, in addition to tests of vendor-specific requests and responses.
pub async fn assert_conformance(fixture: &mut impl ConnectorFixture) {
    let limits = DocLimits {
        max_items: 32,
        max_bytes: 1024 * 1024,
        timeout: Duration::from_secs(10),
    };
    use Scenario::*;

    for scenario in [
        Pagination,
        MidPageFailure,
        Throttled,
        TokenRefresh,
        Rename,
        VersionRace,
        Replacement,
        Deletion,
        AclRemoval,
        WrongScope,
        Oversize,
        UnsupportedMedia,
        InvalidPath,
        WrongHost,
        Redaction,
    ] {
        let mut source = fixture.start(scenario).await;
        match scenario {
            Pagination => {
                let mut ids = BTreeSet::new();
                let mut pages = 0;
                let mut cursor: Option<Cursor> = None;
                loop {
                    let page = source.list_changes(cursor.as_ref(), limits).await.unwrap();
                    page.validate(cursor.as_ref(), limits.max_items).unwrap();
                    assert!(!page.changes.is_empty());
                    for change in &page.changes {
                        assert!(ids.insert(upsert(change).id.clone()));
                    }
                    pages += 1;
                    assert!(pages < 64, "pagination did not terminate");
                    if !page.more {
                        break;
                    }
                    // Persist and reopen across page boundaries. Fakes must
                    // check each requested position, not just serve a queue.
                    let persisted = serde_json::to_vec(&page.next_cursor).unwrap();
                    cursor = serde_json::from_slice(&persisted).unwrap();
                    drop(source);
                    source = fixture.reopen().await;
                }
                assert!(pages >= 3);
            }
            MidPageFailure => {
                let first = source.list_changes(None, limits).await.unwrap();
                let cursor = first
                    .next_cursor
                    .expect("first page must have a resume cursor");
                assert!(matches!(
                    source.list_changes(Some(&cursor), limits).await,
                    Err(DocError::Unavailable)
                ));
                drop(source);
                let source = fixture.reopen().await;
                let second = source.list_changes(Some(&cursor), limits).await.unwrap();
                assert!(!second.changes.is_empty());
                second.validate(Some(&cursor), limits.max_items).unwrap();
            }
            Throttled => assert_eq!(
                source.list_changes(None, limits).await,
                Err(DocError::Throttled {
                    retry_after: Duration::from_secs(3)
                })
            ),
            TokenRefresh => {
                let first = source.list_changes(None, limits).await.unwrap();
                assert_eq!(
                    source
                        .list_changes(first.next_cursor.as_ref(), limits)
                        .await,
                    Err(DocError::Denied)
                );
            }
            Rename | Replacement | Deletion | AclRemoval => {
                let first = source.list_changes(None, limits).await.unwrap();
                let initial = upsert(&first.changes[0]);
                let first_bytes = if scenario == Replacement {
                    let fetched = source.fetch(initial, limits).await.unwrap();
                    fetched.validate(initial, limits.max_bytes).unwrap();
                    Some(fetched.bytes)
                } else {
                    None
                };
                let cursor = first
                    .next_cursor
                    .as_ref()
                    .expect("fixture needs two positions");
                let second = source.list_changes(Some(cursor), limits).await.unwrap();
                match scenario {
                    Rename => {
                        let DocChange::Moved { item, old_path } = &second.changes[0] else {
                            panic!("rename must surface as Moved");
                        };
                        assert_eq!(initial.path, LogicalPath::new("old/report.txt").unwrap());
                        assert_eq!(item.path, LogicalPath::new("new/report.txt").unwrap());
                        assert_eq!(
                            (&item.id, &item.scope, old_path),
                            (&initial.id, &initial.scope, &initial.path)
                        );
                    }
                    Replacement => {
                        let new = upsert(&second.changes[0]);
                        assert_eq!((&initial.id, &initial.scope), (&new.id, &new.scope));
                        assert_ne!(initial.version, new.version);
                        let fetched = source.fetch(new, limits).await.unwrap();
                        fetched.validate(new, limits.max_bytes).unwrap();
                        assert_ne!(first_bytes.unwrap(), fetched.bytes);
                    }
                    Deletion if source.capabilities().change_detection == ChangeDetection::None => {
                        assert!(!second
                            .changes
                            .iter()
                            .any(|e| matches!(e, DocChange::Delete { .. })));
                    }
                    Deletion => assert!(second.changes.contains(&DocChange::Delete {
                        id: initial.id.clone(),
                        scope: initial.scope.clone(),
                    })),
                    AclRemoval if source.capabilities().acl_support == AclSupport::None => {
                        assert!(initial.read_principals.is_empty());
                        assert!(!second
                            .changes
                            .iter()
                            .any(|e| matches!(e, DocChange::AccessChanged { .. })));
                    }
                    AclRemoval => {
                        let DocChange::AccessChanged { item } = &second.changes[0] else {
                            panic!("ACL removal must surface as AccessChanged");
                        };
                        assert_eq!((&initial.id, &initial.scope), (&item.id, &item.scope));
                        assert!(item.read_principals.len() < initial.read_principals.len());
                        assert!(item
                            .read_principals
                            .iter()
                            .all(|p| initial.read_principals.contains(p)));
                    }
                    _ => unreachable!(),
                }
            }
            VersionRace | WrongScope | Oversize => {
                let page = source.list_changes(None, limits).await.unwrap();
                let mut item = upsert(&page.changes[0]).clone();
                let mut limits = limits;
                let expected = match scenario {
                    VersionRace => DocError::VersionChanged,
                    WrongScope => {
                        item.scope.push_str("-other-tenant");
                        DocError::OutOfScope
                    }
                    Oversize => {
                        limits.max_bytes = 1;
                        DocError::TooLarge
                    }
                    _ => unreachable!(),
                };
                assert_eq!(source.fetch(&item, limits).await, Err(expected));
            }
            UnsupportedMedia | InvalidPath => {
                let reason = if scenario == UnsupportedMedia {
                    DocError::UnsupportedMedia
                } else {
                    DocError::Invalid
                };
                match source.list_changes(None, limits).await {
                    Err(DocError::Invalid) if scenario == InvalidPath => {}
                    result => {
                        let page = result.unwrap();
                        assert!(page.changes.is_empty());
                        assert!(page.skipped.iter().any(|skip| skip.reason == reason));
                    }
                }
            }
            WrongHost => assert_eq!(
                source.list_changes(None, limits).await,
                Err(DocError::OutOfScope)
            ),
            Redaction => {
                let error = source.list_changes(None, limits).await.unwrap_err();
                let marker = fixture.redaction_marker();
                assert!(!marker.is_empty());
                assert!(!format!("{error} {error:?} {:?}", error.to_refusal()).contains(marker));
            }
        }
        fixture.verify_requests(scenario);
    }
}
