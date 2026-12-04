// SPDX-License-Identifier: Apache-2.0

use std::{collections::BTreeMap, time::Duration};

use base64::Engine;
use munarium_matrix_docsource::testkit::{
    assert_conformance, ConnectorFixture, FakeHttp, RecordedRequest, Scenario, ScriptedResponse,
};
use munarium_matrix_docsource::DocChange;
use reqwest::{
    header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER},
    Method, StatusCode, Url,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::*;
use crate::http::TOKEN_PATH;

const MARKER: &str = "fictional-drive-redaction-marker";
const IDENTITY: &str = "fictional-reader";
const ROOT: &str = "folder-root";
const SHARED: &str = "drive-fictional";
const DOC: &str = "file-report";
const TEXT: &str = "text/plain";
const FIRST: &str = "first report";
const SECOND: &str = "revised report";
const FILE_NEXT: &str = "https://example.com/opaque?Continue=A%2FB+C%25";
const FILE_LAST: &str = "/vendor/path?PAGE_token=Ab/=+%25";
const ACL_NEXT: &str = "acl%2F+=&mixedCase=1";
const FEED_NEXT: &str = "https://example.com/another/path?PaGeToKeN=a%20b+";
const READER_ACCOUNT: &str = "reader@example.iam.gserviceaccount.com";
const FEDERATED_AUDIENCE: &str =
    "//iam.googleapis.com/projects/1234567890123/locations/global/workloadIdentityPools/example-pool/providers/example-provider";
const LIMITS: DocLimits = DocLimits {
    max_items: 32,
    max_bytes: 1024 * 1024,
    timeout: Duration::from_secs(10),
};

#[derive(Default)]
struct Script {
    responses: Vec<ScriptedResponse>,
    requests: Vec<Expected>,
    shared: bool,
    bearer: Option<&'static str>,
}

struct Expected {
    method: Method,
    path: String,
    query: Vec<(&'static str, String)>,
    bearer: Option<&'static str>,
}

impl Script {
    fn push(&mut self, path: &str, query: &[(&'static str, &str)], response: ScriptedResponse) {
        self.requests.push(Expected {
            method: Method::GET,
            path: path.into(),
            query: query
                .iter()
                .map(|(key, value)| (*key, (*value).to_owned()))
                .collect(),
            bearer: self.bearer,
        });
        self.responses.push(response);
    }

    fn root_id(&self) -> &'static str {
        if self.shared {
            SHARED
        } else {
            ROOT
        }
    }

    fn token(&mut self, token: &'static str) {
        self.token_with_identity(token, IDENTITY);
    }

    fn token_with_identity(&mut self, token: &'static str, identity: &'static str) {
        self.bearer = None;
        self.push(
            TOKEN_PATH,
            &[
                ("enforce_scopes", "true"),
                ("scopes", DriveAccess::Content.scope()),
            ],
            metadata_token(token),
        );
        self.about(token, identity);
    }

    fn about(&mut self, token: &'static str, identity: &'static str) {
        self.bearer = Some(token);
        self.push(
            "/drive/v3/about",
            &[("fields", "user(permissionId)")],
            ScriptedResponse::json(json!({"user":{"permissionId":identity}})),
        );
    }

    fn iam_token(&mut self, from: &'static str, to: &'static str) {
        self.bearer = Some(from);
        self.post(
            &format!("/v1/projects/-/serviceAccounts/{READER_ACCOUNT}:generateAccessToken"),
            ScriptedResponse::json(json!({"accessToken":to,"expireTime":"2099-01-01T00:00:00Z"})),
        );
    }

    fn post(&mut self, path: &str, response: ScriptedResponse) {
        self.push(path, &[], response);
        self.requests.last_mut().unwrap().method = Method::POST;
    }

    fn start_token(&mut self, response: ScriptedResponse) {
        let mut query = vec![("supportsAllDrives", "true")];
        if self.shared {
            query.push(("driveId", SHARED));
        }
        self.push("/drive/v3/changes/startPageToken", &query, response);
    }

    fn start_position(&mut self) {
        self.start_token(ScriptedResponse::json(json!({"startPageToken":"change-1"})));
    }

    fn root(&mut self) {
        let mut root = folder(self.root_id(), "Root", &[]);
        if self.shared {
            root["driveId"] = json!(SHARED);
        }
        self.metadata(self.root_id(), root);
    }

    fn metadata(&mut self, id: &str, file: Value) {
        self.push(
            &format!("/drive/v3/files/{id}"),
            &[("supportsAllDrives", "true"), ("fields", FILE_FIELDS)],
            ScriptedResponse::json(file),
        );
    }

    fn snapshot(
        &mut self,
        parent: &str,
        incoming: Option<&str>,
        outgoing: Option<&str>,
        files: Vec<Value>,
    ) {
        let filter = format!("'{parent}' in parents and trashed = false");
        let fields = format!("nextPageToken,incompleteSearch,files({FILE_FIELDS})");
        let mut query = vec![
            ("supportsAllDrives", "true"),
            (
                "includeItemsFromAllDrives",
                if self.shared { "true" } else { "false" },
            ),
            ("corpora", if self.shared { "drive" } else { "user" }),
            ("spaces", "drive"),
            ("pageSize", "32"),
            ("q", &filter),
            ("fields", &fields),
        ];
        if self.shared {
            query.push(("driveId", SHARED));
        }
        if let Some(token) = incoming {
            query.push(("pageToken", token));
        }
        let mut response =
            json!({"kind":"drive#fileList", "incompleteSearch":false, "files":files});
        if let Some(token) = outgoing {
            response["nextPageToken"] = json!(token);
        }
        self.push("/drive/v3/files", &query, ScriptedResponse::json(response));
    }

    fn change(&mut self, from: &str, to: &str, more: bool, changes: Vec<Value>) {
        let mut body = json!({"kind":"drive#changeList", "changes":changes});
        body[if more {
            "nextPageToken"
        } else {
            "newStartPageToken"
        }] = json!(to);
        self.feed_response(from, ScriptedResponse::json(body));
    }

    fn feed_response(&mut self, token: &str, response: ScriptedResponse) {
        let fields = format!("nextPageToken,newStartPageToken,changes(changeType,fileId,driveId,removed,file({FILE_FIELDS}))");
        let mut query = vec![
            ("pageToken", token),
            ("pageSize", "32"),
            ("fields", &fields),
            ("supportsAllDrives", "true"),
            (
                "includeItemsFromAllDrives",
                if self.shared { "true" } else { "false" },
            ),
            ("includeRemoved", "true"),
            ("includeCorpusRemovals", "true"),
            ("spaces", "drive"),
        ];
        if self.shared {
            query.push(("driveId", SHARED));
        }
        self.push("/drive/v3/changes", &query, response);
    }

    fn permissions(&mut self, id: &str, grants: Vec<Value>) {
        self.permission_page(id, None, None, grants);
    }

    fn permission_page(
        &mut self,
        id: &str,
        incoming: Option<&str>,
        outgoing: Option<&str>,
        permissions: Vec<Value>,
    ) {
        let mut body = json!({"kind":"drive#permissionList","permissions":permissions});
        if let Some(token) = outgoing {
            body["nextPageToken"] = json!(token);
        }
        let mut query = vec![
            ("fields", PERMISSION_FIELDS),
            ("supportsAllDrives", "true"),
            ("pageSize", "100"),
        ];
        if let Some(token) = incoming {
            query.push(("pageToken", token));
        }
        self.push(
            &format!("/drive/v3/files/{id}/permissions"),
            &query,
            ScriptedResponse::json(body),
        );
    }

    fn direct_document(&mut self, file: Value, grants: Vec<Value>) {
        let id = file["id"].as_str().unwrap().to_owned();
        self.root();
        self.snapshot(self.root_id(), None, None, vec![file]);
        self.root();
        self.permissions(&id, grants);
    }

    fn media(&mut self, body: &'static str) {
        self.push(
            &format!("/drive/v3/files/{DOC}"),
            &[("alt", "media"), ("supportsAllDrives", "true")],
            content(TEXT, body),
        );
    }

    fn fetch(&mut self, file: Value, body: &'static str) {
        self.metadata(DOC, file.clone());
        self.root();
        self.media(body);
        self.metadata(DOC, file);
        self.root();
    }
}

fn endpoints(fake: &FakeHttp) -> Endpoints {
    Endpoints {
        drive: fake.base_url.join("drive/v3/").unwrap(),
        metadata: fake.base_url.join(TOKEN_PATH).unwrap(),
        cloud_run_metadata: fake.base_url.join(TOKEN_PATH).unwrap(),
        oauth: fake.base_url.join("token").unwrap(),
        iam: fake.base_url.join("v1/").unwrap(),
        sts: fake.base_url.join("v1/token").unwrap(),
    }
}

fn source(fake: &FakeHttp, shared: bool, allow: bool) -> GoogleDrive {
    let root = if shared {
        DriveRoot::SharedDrive {
            drive_id: SHARED.into(),
        }
    } else {
        DriveRoot::MyDriveFolder {
            folder_id: ROOT.into(),
        }
    };
    GoogleDrive::with_endpoints(
        DriveConfig {
            root,
            expected_permission_id: IDENTITY.into(),
            access: DriveAccess::Content,
            auth: DriveAuth::ComputeMetadata,
            allow_hosts: if allow {
                vec!["127.0.0.1".into()]
            } else {
                vec!["example.com".into()]
            },
        },
        endpoints(fake),
    )
    .unwrap()
}

fn metadata_token(token: &str) -> ScriptedResponse {
    ScriptedResponse::json(json!({"access_token":token,"expires_in":3600,"token_type":"Bearer"}))
}

fn content(media: &str, bytes: &'static str) -> ScriptedResponse {
    let mut reply = ScriptedResponse::new(StatusCode::OK, bytes);
    reply.headers.insert(CONTENT_TYPE, media.parse().unwrap());
    reply
}

fn error(status: StatusCode, reason: &str) -> ScriptedResponse {
    let mut response = ScriptedResponse::new(
        status,
        json!({
            "error":{"code":status.as_u16(), "message":MARKER,
                "errors":[{"domain":"usageLimits","reason":reason,"message":MARKER}]}
        })
        .to_string(),
    );
    response
        .headers
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

fn folder(id: &str, name: &str, parents: &[&str]) -> Value {
    json!({"id":id, "name":name, "mimeType":FOLDER, "parents":parents, "trashed":false})
}

fn file(id: &str, name: &str, parent: &str, version: &str, contents: &str) -> Value {
    json!({"id":id,"name":name,"parents":[parent],"mimeType":TEXT,"trashed":false,
        "version":version,"headRevisionId":format!("revision-{version}"),
        "size": contents.len().to_string(), "modifiedTime":"2026-12-01T10:00:00Z",
        "md5Checksum":hex::encode(md5::Md5::digest(contents)),
        "capabilities":{"canDownload":true}})
}

fn report(parent: &str, version: &str, body: &str) -> Value {
    file(DOC, "report.txt", parent, version, body)
}

fn grant(id: &str, kind: &str) -> Value {
    json!({"id":id,"type":kind,"role":"reader"})
}

fn entry(file: Value) -> Value {
    json!({"kind":"drive#change", "changeType":"file","fileId":file["id"],"removed":false, "file":file})
}

fn assert_requests(fake: &FakeHttp, expected: &[Expected]) -> Vec<RecordedRequest> {
    let records = fake.requests();
    assert_eq!(records.len(), expected.len());
    assert_eq!(fake.remaining(), 0);
    for (record, expected) in records.iter().zip(expected) {
        let url = fake.base_url.join(&record.path_and_query).unwrap();
        assert_eq!(record.method, expected.method);
        assert_eq!(url.path(), expected.path);
        let query: BTreeMap<_, _> = url
            .query_pairs()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.into_owned()))
            .collect();
        for (key, value) in &expected.query {
            assert_eq!(
                query.get(&key.to_ascii_lowercase()),
                Some(value),
                "{key} in {}",
                url.path()
            );
        }
        assert_eq!(url.query_pairs().count(), query.len());
        assert_eq!(query.len(), expected.query.len());
        if let Some(token) = expected.bearer {
            assert!(record
                .headers
                .get(AUTHORIZATION)
                .is_some_and(|header| header == &format!("Bearer {token}")));
        } else {
            assert!(!record.headers.contains_key(AUTHORIZATION));
        }
        if url.path() == TOKEN_PATH {
            assert_eq!(record.headers["Metadata-Flavor"], "Google");
        }
        if expected.method == Method::GET {
            assert!(record.body.is_empty());
        }
    }
    records
}

#[derive(Default)]
struct Fixture {
    http: Option<FakeHttp>,
    expected: Vec<Expected>,
    during: Option<Scenario>,
    inventory: Arc<AppliedItems>,
}

#[derive(Default)]
struct AppliedItems(Mutex<BTreeMap<(String, String), DocumentRef>>);

impl AppliedItems {
    async fn apply(&self, page: &ChangePage) {
        let mut items = self.0.lock().await;
        for change in &page.changes {
            match change {
                DocChange::Upsert { item }
                | DocChange::Moved { item, .. }
                | DocChange::AccessChanged { item } => {
                    items.insert((item.scope.clone(), item.id.clone()), item.clone());
                }
                DocChange::Delete { scope, id } => {
                    items.remove(&(scope.clone(), id.clone()));
                }
            }
        }
    }
}

#[async_trait]
impl KnownDriveItems for AppliedItems {
    async fn get(&self, scope: &str, id: &str) -> Result<Option<DocumentRef>> {
        Ok(self.0.lock().await.get(&(scope.into(), id.into())).cloned())
    }
}

struct FixtureSource {
    source: GoogleDrive,
    inventory: Arc<AppliedItems>,
}

#[async_trait]
impl DocumentSource for FixtureSource {
    fn kind(&self) -> &'static str {
        self.source.kind()
    }
    fn connector_version(&self) -> &'static str {
        self.source.connector_version()
    }
    fn capabilities(&self) -> DocCapabilities {
        self.source.capabilities()
    }
    async fn probe(&self) -> Result<DocPosture> {
        self.source.probe().await
    }
    async fn fetch(&self, item: &DocumentRef, limits: DocLimits) -> Result<FetchedDocument> {
        self.source.fetch(item, limits).await
    }

    async fn list_changes(&self, cursor: Option<&Cursor>, limits: DocLimits) -> Result<ChangePage> {
        let page = self.source.list_changes(cursor, limits).await?;
        self.inventory.apply(&page).await;
        Ok(page)
    }
}

impl Fixture {
    fn script(scenario: Scenario) -> Script {
        let mut s = Script::default();
        if scenario == Scenario::WrongHost {
            return s;
        }
        s.token(MARKER);
        match scenario {
            Scenario::Throttled => {
                for _ in 0..3 {
                    let mut reply = error(StatusCode::TOO_MANY_REQUESTS, "rateLimitExceeded");
                    reply
                        .headers
                        .insert(RETRY_AFTER, HeaderValue::from_static("3"));
                    s.start_token(reply);
                }
                return s;
            }
            Scenario::TokenRefresh => {
                s.start_token(error(StatusCode::UNAUTHORIZED, "authError"));
                s.token("fictional-replacement-token");
            }
            Scenario::Redaction => {
                s.start_token(error(StatusCode::FORBIDDEN, "insufficientFilePermissions"));
                return s;
            }
            _ => {}
        }
        s.start_position();
        let initial = report(ROOT, "1", FIRST);
        let reader = grant("reader-one", "user");
        let group = grant("group-one", "group");
        match scenario {
            Scenario::Pagination => {
                for (i, (incoming, outgoing)) in [
                    (None, Some(FILE_NEXT)),
                    (Some(FILE_NEXT), Some(FILE_LAST)),
                    (Some(FILE_LAST), None),
                ]
                .into_iter()
                .enumerate()
                {
                    if i > 0 {
                        s.token(MARKER);
                    }
                    let id = format!("item-{i}");
                    s.root();
                    s.snapshot(
                        ROOT,
                        incoming,
                        outgoing,
                        vec![file(&id, "report.txt", ROOT, "1", FIRST)],
                    );
                    s.root();
                    s.permissions(&id, vec![reader.clone()]);
                }
            }
            Scenario::MidPageFailure => {
                s.direct_document(initial, vec![reader.clone()]);
                let entries = vec![
                    entry(report(ROOT, "2", SECOND)),
                    entry(file("file-next", "next.txt", ROOT, "1", FIRST)),
                ];
                for replay in [false, true] {
                    if replay {
                        s.token(MARKER);
                    }
                    s.change("change-1", "change-2", false, entries.clone());
                    s.root();
                    s.permissions(DOC, vec![reader.clone()]);
                    s.root();
                    if replay {
                        s.permissions("file-next", vec![reader.clone()]);
                    } else {
                        let mut response = error(StatusCode::SERVICE_UNAVAILABLE, "backendError");
                        response
                            .headers
                            .insert(RETRY_AFTER, HeaderValue::from_static("11"));
                        s.push(
                            "/drive/v3/files/file-next/permissions",
                            &[
                                ("fields", PERMISSION_FIELDS),
                                ("supportsAllDrives", "true"),
                                ("pageSize", "100"),
                            ],
                            response,
                        );
                    }
                }
            }
            Scenario::TokenRefresh => {
                s.direct_document(initial, vec![reader]);
                s.feed_response("change-1", error(StatusCode::UNAUTHORIZED, "authError"));
                s.token("fictional-rejected-token");
                s.feed_response("change-1", error(StatusCode::UNAUTHORIZED, "authError"));
            }
            Scenario::Rename => {
                let old = folder("folder-old", "old", &[ROOT]);
                s.root();
                s.snapshot(ROOT, None, None, vec![old.clone()]);
                s.metadata("folder-old", old.clone());
                s.root();
                s.snapshot(
                    "folder-old",
                    None,
                    None,
                    vec![report("folder-old", "1", FIRST)],
                );
                s.metadata("folder-old", old);
                s.root();
                s.permissions(DOC, vec![reader.clone()]);
                s.change(
                    "change-1",
                    "change-2",
                    false,
                    vec![entry(report("folder-new", "2", FIRST))],
                );
                s.metadata("folder-new", folder("folder-new", "new", &[ROOT]));
                s.root();
                s.permissions(DOC, vec![reader]);
            }
            Scenario::Replacement => {
                s.direct_document(initial.clone(), vec![reader.clone()]);
                s.fetch(initial, FIRST);
                let second = report(ROOT, "2", SECOND);
                s.change("change-1", "change-2", false, vec![entry(second.clone())]);
                s.root();
                s.permissions(DOC, vec![reader]);
                s.fetch(second, SECOND);
            }
            Scenario::VersionRace => {
                s.direct_document(initial, vec![reader]);
                s.metadata(DOC, report(ROOT, "2", SECOND));
            }
            Scenario::Deletion => {
                s.direct_document(initial, vec![reader]);
                s.change(
                    "change-1",
                    "change-2",
                    false,
                    vec![json!({
                        "kind":"drive#change","changeType":"file","fileId":DOC,"removed":true
                    })],
                );
            }
            Scenario::AclRemoval => {
                s.direct_document(initial.clone(), vec![reader.clone(), group]);
                s.change("change-1", "change-2", false, vec![entry(initial)]);
                s.root();
                s.permissions(DOC, vec![reader]);
            }
            Scenario::WrongScope | Scenario::Oversize => s.direct_document(initial, vec![reader]),
            Scenario::UnsupportedMedia | Scenario::InvalidPath => {
                let mut file = initial;
                if scenario == Scenario::InvalidPath {
                    file["name"] = json!("../report");
                } else {
                    file["mimeType"] = json!("application/vnd.google-apps.shortcut");
                    file["shortcutDetails"] =
                        json!({"targetId":"unrelated-target","targetMimeType":TEXT});
                }
                s.root();
                s.snapshot(ROOT, None, None, vec![file]);
                s.root();
            }
            Scenario::WrongHost | Scenario::Redaction | Scenario::Throttled => unreachable!(),
        }
        s
    }
}

#[async_trait]
impl ConnectorFixture for Fixture {
    async fn start(&mut self, scenario: Scenario) -> Box<dyn DocumentSource> {
        let script = Self::script(scenario);
        self.http = Some(FakeHttp::start(script.responses).await);
        self.expected = script.requests;
        self.during = Some(scenario);
        self.inventory = Arc::default();
        self.reopen().await
    }

    async fn reopen(&mut self) -> Box<dyn DocumentSource> {
        let connector = source(
            self.http.as_ref().unwrap(),
            false,
            self.during != Some(Scenario::WrongHost),
        )
        .with_known_items(self.inventory.clone());
        Box::new(FixtureSource {
            source: connector,
            inventory: self.inventory.clone(),
        })
    }

    fn verify_requests(&self, scenario: Scenario) {
        let records = assert_requests(self.http.as_ref().unwrap(), &self.expected);
        assert!(records.iter().all(|record| record.method == Method::GET));
        if scenario == Scenario::Throttled {
            let lists = &records[2..];
            for window in lists.windows(2) {
                assert!(
                    window[1].received_at.duration_since(window[0].received_at)
                        >= Duration::from_secs(3)
                );
            }
        }
    }

    fn redaction_marker(&self) -> &str {
        MARKER
    }
}

#[tokio::test]
async fn runs_the_foundation_conformance_suite() {
    assert_conformance(&mut Fixture::default()).await;
}

fn first_item(page: &ChangePage) -> &DocumentRef {
    let DocChange::Upsert { item } = &page.changes[0] else {
        panic!("expected upsert");
    };
    item
}

#[tokio::test]
async fn shared_drive_uses_drive_corpus_and_preserves_effective_permission_kinds() {
    let mut s = Script {
        shared: true,
        ..Script::default()
    };
    s.token(MARKER);
    s.start_position();
    let mut file = report(SHARED, "1", FIRST);
    file["driveId"] = json!(SHARED);
    file["sha256Checksum"] = json!(hex::encode(Sha256::digest(FIRST)));
    file["md5Checksum"] = json!("intentionally-unused");
    let mut inherited = grant("user-one", "user");
    inherited["permissionDetails"] = json!([
        {"inherited":true,"inheritedFrom":SHARED,"permissionType":"member","role":"reader"},
        {"inherited":false,"permissionType":"file","role":"writer"}
    ]);
    s.root();
    s.snapshot(SHARED, None, None, vec![file.clone()]);
    s.root();
    s.permission_page(DOC, None, Some(ACL_NEXT), vec![
        inherited, grant("group-one", "group"),
        json!({"id":"public","type":"anyone","role":"reader","allowFileDiscovery":true}),
        json!({"id":"published","type":"anyone","role":"reader","allowFileDiscovery":true,"view":"published"}),
    ]);
    s.permission_page(DOC, Some(ACL_NEXT), None, vec![
        json!({"id":"org-link","type":"domain","domain":"example.com","role":"reader","allowFileDiscovery":false}),
        json!({"id":"domain-grant","type":"domain","domain":"example.com","role":"reader","allowFileDiscovery":true}),
        json!({"id":"public-link","type":"anyone","role":"reader","allowFileDiscovery":false}),
        json!({"id":"old-account","type":"user","role":"reader","deleted":true}),
        json!({"id":"old-grant","type":"user","role":"reader","expirationTime":"2000-01-01T00:00:00Z"}),
    ]);
    s.fetch(file.clone(), FIRST);
    s.change("change-1", FEED_NEXT, true, vec![]);
    file["trashed"] = json!(true);
    s.token(MARKER);
    s.change(FEED_NEXT, "change-final", false, vec![entry(file)]);
    let fake = FakeHttp::start(s.responses).await;
    let inventory = Arc::new(AppliedItems::default());
    let drive = source(&fake, true, true).with_known_items(inventory.clone());
    let initial = drive.list_changes(None, LIMITS).await.unwrap();
    inventory.apply(&initial).await;
    let item = first_item(&initial);
    use munarium_matrix_docsource::PrincipalKind::*;
    for (kind, id) in [
        (User, "user-one"),
        (Group, "group-one"),
        (Anyone, "public"),
        (Link, "anyone:public-link"),
        (Link, "domain:example.com:org-link"),
    ] {
        assert!(item.read_principals.contains(&ReadPrincipal {
            kind,
            id: id.into()
        }));
    }
    assert_eq!(item.read_principals.len(), 5);
    assert_eq!(
        drive.fetch(item, LIMITS).await.unwrap().bytes,
        FIRST.as_bytes()
    );
    let next = drive
        .list_changes(initial.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(next.more);
    let reopened = source(&fake, true, true).with_known_items(inventory);
    let wrong_scope = source(&fake, false, true);
    assert_eq!(
        wrong_scope
            .list_changes(next.next_cursor.as_ref(), LIMITS)
            .await,
        Err(DocError::OutOfScope)
    );
    let terminal = reopened
        .list_changes(next.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(!terminal.more);
    assert_eq!(
        terminal.changes,
        vec![DocChange::Delete {
            id: DOC.into(),
            scope: item.scope.clone()
        }]
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn removed_folder_starts_an_enumeration_without_synthesizing_deletions() {
    let mut s = Script::default();
    let folder_id = "child-folder";
    let child = folder(folder_id, "child", &[ROOT]);
    let descendant = report(folder_id, "1", FIRST);
    let surviving = file("surviving-file", "consent.txt", ROOT, "1", FIRST);
    s.token(MARKER);
    s.start_position();
    s.root();
    s.snapshot(ROOT, None, None, vec![child.clone(), surviving.clone()]);
    s.root();
    s.permissions("surviving-file", vec![]);
    s.metadata(folder_id, child.clone());
    s.root();
    s.snapshot(folder_id, None, None, vec![descendant]);
    s.metadata(folder_id, child);
    s.root();
    s.permissions(DOC, vec![grant("reader-one", "user")]);
    s.change(
        "change-1",
        "change-2",
        false,
        vec![json!({
            "changeType":"file","fileId":folder_id,"removed":true
        })],
    );
    s.root();
    s.snapshot(ROOT, None, None, vec![surviving]);
    s.root();
    s.permissions("surviving-file", vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let inventory = Arc::new(AppliedItems::default());
    let drive = source(&fake, false, true).with_known_items(inventory.clone());
    let first = drive.list_changes(None, LIMITS).await.unwrap();
    assert!(first.more);
    inventory.apply(&first).await;
    let descendant_page = drive
        .list_changes(first.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    let item = first_item(&descendant_page);
    inventory.apply(&descendant_page).await;
    let trigger = drive
        .list_changes(descendant_page.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(trigger.more && trigger.changes.is_empty());
    let scan = drive
        .list_changes(trigger.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(!scan.more);
    assert_eq!(scan.changes.len(), 1);
    assert_eq!(first_item(&scan), first_item(&first));
    assert_eq!(
        inventory.get(&item.scope, DOC).await.unwrap().as_ref(),
        Some(item)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn bytes_with_the_wrong_digest_are_never_returned() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let file = report(ROOT, "1", FIRST);
    s.direct_document(file.clone(), vec![]);
    s.metadata(DOC, file);
    s.root();
    s.media(SECOND);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let page = drive.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        drive.fetch(first_item(&page), LIMITS).await,
        Err(DocError::VersionChanged)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn enforces_the_binary_stream_limit_without_content_length() {
    use axum::body::{Body, Bytes};
    let chunks = tokio_stream::iter([
        Ok::<_, std::io::Error>(Bytes::from_static(b"first ")),
        Ok(Bytes::from_static(b"report, extra bytes")),
    ]);
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let mut file = report(ROOT, "1", FIRST);
    file.as_object_mut().unwrap().remove("size");
    s.direct_document(file.clone(), vec![]);
    s.metadata(DOC, file);
    s.root();
    let mut media = ScriptedResponse::new(StatusCode::OK, Body::from_stream(chunks));
    media
        .headers
        .insert(CONTENT_TYPE, HeaderValue::from_static(TEXT));
    s.push(
        &format!("/drive/v3/files/{DOC}"),
        &[("alt", "media"), ("supportsAllDrives", "true")],
        media,
    );
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let initial = drive.list_changes(None, LIMITS).await.unwrap();
    let limits = DocLimits {
        max_bytes: FIRST.len() as u64,
        ..LIMITS
    };
    assert_eq!(
        drive.fetch(first_item(&initial), limits).await,
        Err(DocError::TooLarge)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn checks_live_ancestry_and_does_not_turn_an_egress_refusal_into_a_delete() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let file = report(ROOT, "1", FIRST);
    s.direct_document(file.clone(), vec![]);
    let moved = report("other-folder", "1", FIRST);
    s.metadata(DOC, moved.clone());
    s.metadata("other-folder", folder("other-folder", "Other tree", &[]));
    s.change("change-1", "change-2", false, vec![entry(moved)]);
    let mut redirect = ScriptedResponse::new(StatusCode::FOUND, "");
    redirect.headers.insert(
        "location",
        HeaderValue::from_static("https://example.com/other-folder"),
    );
    s.push(
        "/drive/v3/files/other-folder",
        &[("supportsAllDrives", "true"), ("fields", FILE_FIELDS)],
        redirect,
    );
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let first = drive.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(
        drive.fetch(first_item(&first), LIMITS).await,
        Err(DocError::OutOfScope)
    );
    assert_eq!(
        drive.list_changes(first.next_cursor.as_ref(), LIMITS).await,
        Err(DocError::OutOfScope)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn permission_removal_and_replacement_survive_a_one_item_page_and_restart() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let first = report(ROOT, "1", FIRST);
    s.direct_document(first, vec![grant("reader-one", "user")]);
    let second = report(ROOT, "2", SECOND);
    s.change("change-1", "change-2", false, vec![entry(second)]);
    let size = s
        .requests
        .last_mut()
        .unwrap()
        .query
        .iter_mut()
        .find(|(key, _)| *key == "pageSize")
        .unwrap();
    size.1 = "1".into();
    s.root();
    s.permissions(DOC, vec![]);
    s.token(MARKER);
    s.change("change-2", "change-3", false, vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let inventory = Arc::new(AppliedItems::default());
    let drive = source(&fake, false, true).with_known_items(inventory.clone());
    let first = drive.list_changes(None, LIMITS).await.unwrap();
    inventory.apply(&first).await;
    let limits = DocLimits {
        max_items: 1,
        ..LIMITS
    };
    let acl = drive
        .list_changes(first.next_cursor.as_ref(), limits)
        .await
        .unwrap();
    let [DocChange::AccessChanged { item }] = acl.changes.as_slice() else {
        panic!("expected one complete access change");
    };
    assert!(item.read_principals.is_empty());
    assert_ne!(first_item(&first).version, item.version);
    let encoded = acl.next_cursor.as_ref().unwrap().as_str();
    assert!(
        !encoded.contains("reader-one")
            && !encoded.contains("report.txt")
            && !encoded.contains(DOC)
    );
    assert!(!acl.more);
    inventory.apply(&acl).await;
    let reopened = source(&fake, false, true).with_known_items(inventory);
    let follow_up = reopened
        .list_changes(acl.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert!(follow_up.changes.is_empty());
    assert!(!follow_up.more);
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn native_exports_record_the_office_format_and_enforce_the_vendor_limit() {
    use StatusCode as Status;
    for (native, target, response, expected) in [
        (
            "document",
            "wordprocessingml.document",
            content(
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                "fictional export",
            ),
            DocError::VersionChanged,
        ),
        (
            "spreadsheet",
            "spreadsheetml.sheet",
            error(Status::FORBIDDEN, "exportSizeLimitExceeded"),
            DocError::TooLarge,
        ),
        (
            "presentation",
            "presentationml.presentation",
            {
                let mut reply =
                    ScriptedResponse::new(Status::OK, vec![b'x'; EXPORT_LIMIT as usize + 1]);
                reply.headers.insert(
                    CONTENT_TYPE,
                    HeaderValue::from_static(
                        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
                    ),
                );
                reply
            },
            DocError::TooLarge,
        ),
    ] {
        let mut s = Script::default();
        s.token(MARKER);
        s.start_position();
        let mut file = report(ROOT, "1", FIRST);
        file["mimeType"] = json!(format!("application/vnd.google-apps.{native}"));
        file.as_object_mut().unwrap().remove("headRevisionId");
        s.direct_document(file.clone(), vec![]);
        s.metadata(DOC, file);
        s.root();
        let target = format!("application/vnd.openxmlformats-officedocument.{target}");
        s.push(
            &format!("/drive/v3/files/{DOC}/export"),
            &[("mimeType", &target)],
            response,
        );
        let fake = FakeHttp::start(s.responses).await;
        let drive = source(&fake, false, true);
        let page = drive.list_changes(None, LIMITS).await.unwrap();
        let item = first_item(&page);
        assert_eq!(item.export_media_type.as_deref(), Some(target.as_str()));
        assert_eq!(item.size, None);
        let limits = DocLimits {
            max_bytes: EXPORT_LIMIT * 2,
            ..LIMITS
        };
        assert_eq!(drive.fetch(item, limits).await, Err(expected));
        assert_requests(&fake, &s.requests);
    }
}

#[tokio::test]
async fn retries_google_rate_limit_reasons_with_exponential_backoff() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_token(ScriptedResponse::new(
        StatusCode::FORBIDDEN,
        json!({
            "error":{"code":403,"errors":[{},{"reason":"rateLimitExceeded"}]}
        })
        .to_string(),
    ));
    s.start_token(error(StatusCode::FORBIDDEN, "userRateLimitExceeded"));
    s.start_position();
    s.direct_document(report(ROOT, "1", FIRST), vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let page = drive.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(first_item(&page).id, DOC);
    let records = assert_requests(&fake, &s.requests);
    assert!(
        records[3]
            .received_at
            .duration_since(records[2].received_at)
            >= Duration::from_secs(1)
    );
    assert!(
        records[4]
            .received_at
            .duration_since(records[3].received_at)
            >= Duration::from_secs(2)
    );
}

#[tokio::test]
async fn retries_the_documented_server_statuses_and_respects_retry_after() {
    for status in [
        StatusCode::INTERNAL_SERVER_ERROR,
        StatusCode::BAD_GATEWAY,
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::GATEWAY_TIMEOUT,
    ] {
        let mut s = Script::default();
        s.token(MARKER);
        let mut response = error(status, "backendError");
        let delay = if status == StatusCode::SERVICE_UNAVAILABLE {
            response
                .headers
                .insert(RETRY_AFTER, HeaderValue::from_static("2"));
            Duration::from_secs(2)
        } else {
            Duration::from_secs(1)
        };
        s.start_token(response);
        s.start_position();
        s.direct_document(report(ROOT, "1", FIRST), vec![]);
        let fake = FakeHttp::start(s.responses).await;
        let drive = source(&fake, false, true);
        assert_eq!(
            first_item(&drive.list_changes(None, LIMITS).await.unwrap()).id,
            DOC
        );
        let requests = assert_requests(&fake, &s.requests);
        assert!(
            requests[3]
                .received_at
                .duration_since(requests[2].received_at)
                >= delay
        );
    }
    let mut s = Script::default();
    s.token(MARKER);
    let mut response = error(StatusCode::TOO_MANY_REQUESTS, "rateLimitExceeded");
    let then = std::time::SystemTime::now() + Duration::from_secs(60);
    response
        .headers
        .insert(RETRY_AFTER, httpdate::fmt_http_date(then).parse().unwrap());
    s.start_token(response);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    assert!(matches!(drive.list_changes(None, LIMITS).await,
        Err(DocError::Throttled { retry_after }) if retry_after > LIMITS.timeout));
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn token_identity_mismatch_and_blocked_oauth_egress_fail_before_drive_reads() {
    let mut s = Script::default();
    s.token_with_identity(MARKER, "different-user");
    let fake = FakeHttp::start(s.responses).await;
    let mut drive = source(&fake, false, true);
    assert_eq!(
        drive.list_changes(None, LIMITS).await,
        Err(DocError::OutOfScope)
    );
    assert_requests(&fake, &s.requests);
    drive.config.auth = DriveAuth::ServiceAccount {
        client_email: "service@example.com".into(),
        private_key_ref: MARKER.into(),
        delegated_subject: None,
    };
    drive.endpoints.oauth = Url::parse("https://example.com/token").unwrap();
    assert_eq!(
        drive.list_changes(None, LIMITS).await,
        Err(DocError::OutOfScope)
    );
    assert_requests(&fake, &s.requests);
    assert!(!format!("{drive:?} {:?}", drive.config.auth).contains(MARKER));
}

#[tokio::test]
async fn gke_and_cloud_run_exchange_metadata_tokens_for_the_requested_drive_scope() {
    for cloud_run in [false, true] {
        let mut s = Script::default();
        s.push(TOKEN_PATH, &[], metadata_token("fictional-platform-token"));
        s.iam_token("fictional-platform-token", MARKER);
        s.about(MARKER, IDENTITY);
        s.root();
        let fake = FakeHttp::start(s.responses).await;
        let mut drive = source(&fake, false, true);
        let unused = Url::parse("https://example.com/token").unwrap();
        drive.config.auth = if cloud_run {
            drive.endpoints.metadata = unused;
            DriveAuth::CloudRunMetadata {
                service_account: READER_ACCOUNT.into(),
            }
        } else {
            drive.endpoints.cloud_run_metadata = unused;
            DriveAuth::GkeMetadata {
                service_account: READER_ACCOUNT.into(),
            }
        };
        drive.config.access = DriveAccess::MetadataOnly;
        let posture = drive.probe().await.unwrap();
        assert!(posture.read_only_proven);
        assert_eq!(
            posture.granted_scopes,
            vec![DriveAccess::MetadataOnly.scope()]
        );
        let records = assert_requests(&fake, &s.requests);
        assert_eq!(
            serde_json::from_slice::<Value>(&records[1].body).unwrap(),
            json!({"scope":[DriveAccess::MetadataOnly.scope()]})
        );
        let item = drive
            .make_ref(
                &serde_json::from_value(report(ROOT, "1", FIRST)).unwrap(),
                LogicalPath::new("report.txt").unwrap(),
            )
            .unwrap();
        assert_eq!(drive.fetch(&item, LIMITS).await, Err(DocError::Denied));
        assert_requests(&fake, &s.requests);
    }
}

async fn projected_token_file() -> (tempfile::TempDir, std::path::PathBuf) {
    tokio::task::spawn_blocking(|| {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::tempdir_in(root).unwrap();
        let path = directory.path().join("token");
        std::fs::write(&path, "fictional.jwt.initial\n").unwrap();
        (directory, path)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn workload_identity_rereads_the_projected_token_on_refresh() {
    let mut s = Script::default();
    for (i, federated, drive_token) in [
        (0, "fictional-sts-first", MARKER),
        (1, "fictional-sts-second", "fictional-drive-second"),
    ] {
        s.bearer = None;
        s.post("/v1/token", ScriptedResponse::json(json!({
            "access_token":federated,"issued_token_type":"urn:ietf:params:oauth:token-type:access_token",
            "token_type":"Bearer","expires_in":3600
        })));
        s.iam_token(federated, drive_token);
        s.about(drive_token, IDENTITY);
        if i == 0 {
            s.root();
            s.start_token(error(StatusCode::UNAUTHORIZED, "authError"));
        }
    }
    s.start_position();
    s.direct_document(report(ROOT, "1", FIRST), vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let mut drive = source(&fake, false, true);
    let (directory, path) = projected_token_file().await;
    drive.config.auth = DriveAuth::WorkloadIdentity {
        audience: FEDERATED_AUDIENCE.into(),
        subject_token_ref: format!("file:{}", path.display()),
        service_account: READER_ACCOUNT.into(),
    };
    drive.probe().await.unwrap();
    tokio::task::spawn_blocking(move || std::fs::write(path, "fictional.jwt.rotated\n").unwrap())
        .await
        .unwrap();
    let page = drive.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(first_item(&page).id, DOC);
    let records = assert_requests(&fake, &s.requests);
    for (index, subject) in [(0, "fictional.jwt.initial"), (5, "fictional.jwt.rotated")] {
        assert_eq!(
            serde_json::from_slice::<Value>(&records[index].body).unwrap(),
            json!({
                "grantType":"urn:ietf:params:oauth:grant-type:token-exchange",
                "audience":FEDERATED_AUDIENCE,
                "scope":"https://www.googleapis.com/auth/iam",
                "requestedTokenType":"urn:ietf:params:oauth:token-type:access_token",
                "subjectToken":subject,"subjectTokenType":"urn:ietf:params:oauth:token-type:jwt"
            })
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&records[index + 1].body).unwrap(),
            json!({"scope":[DriveAccess::Content.scope()]})
        );
    }
    tokio::task::spawn_blocking(move || directory.close().unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn every_token_endpoint_requires_its_host_to_be_allowed() {
    let fake = FakeHttp::start([]).await;
    let blocked = Url::parse("https://example.com/token").unwrap();
    for blocked_endpoint in ["oauth", "compute", "gke", "run", "iam", "sts"] {
        let mut drive = source(&fake, false, true);
        let account = READER_ACCOUNT.to_owned();
        drive.config.auth = match blocked_endpoint {
            "oauth" => {
                drive.endpoints.oauth = blocked.clone();
                DriveAuth::ServiceAccount {
                    client_email: account,
                    private_key_ref: MARKER.into(),
                    delegated_subject: None,
                }
            }
            "compute" => {
                drive.endpoints.metadata = blocked.clone();
                DriveAuth::ComputeMetadata
            }
            "gke" => {
                drive.endpoints.metadata = blocked.clone();
                DriveAuth::GkeMetadata {
                    service_account: account,
                }
            }
            "run" => {
                drive.endpoints.cloud_run_metadata = blocked.clone();
                DriveAuth::CloudRunMetadata {
                    service_account: account,
                }
            }
            "iam" => {
                drive.endpoints.iam = blocked.clone();
                DriveAuth::GkeMetadata {
                    service_account: account,
                }
            }
            "sts" => {
                drive.endpoints.sts = blocked.clone();
                DriveAuth::WorkloadIdentity {
                    audience: FEDERATED_AUDIENCE.into(),
                    subject_token_ref: MARKER.into(),
                    service_account: account,
                }
            }
            _ => unreachable!(),
        };
        assert_eq!(
            drive.probe().await,
            Err(DocError::OutOfScope),
            "{blocked_endpoint}"
        );
    }
    assert!(fake.requests().is_empty());
    let production = Endpoints::google();
    for (url, host) in [
        (&production.metadata, crate::http::METADATA_IP),
        (&production.cloud_run_metadata, crate::http::METADATA_HOST),
    ] {
        let allowed = Http::new(vec![host.into()]).unwrap();
        assert_eq!(allowed.check(url, true), Ok(()));
        assert_eq!(allowed.check(url, false), Err(DocError::OutOfScope));
        assert_eq!(
            Http::new(vec![]).unwrap().check(url, true),
            Err(DocError::OutOfScope)
        );
    }
}

#[tokio::test]
async fn refuses_unproved_token_responses_and_missing_secrets() {
    let missing_kind = ScriptedResponse::json(json!({
        "access_token":MARKER,"expires_in":3600
    }));
    let mut zero_lifetime = ScriptedResponse::json(json!({
        "access_token":MARKER,"expires_in":0,"token_type":"Bearer"
    }));
    zero_lifetime
        .headers
        .insert("Metadata-Flavor", HeaderValue::from_static("Google"));
    for response in [
        missing_kind,
        zero_lifetime,
        error(StatusCode::BAD_REQUEST, "invalid_request"),
    ] {
        let fake = FakeHttp::start([response]).await;
        let drive = source(&fake, false, true);
        assert_eq!(drive.probe().await, Err(DocError::Denied));
        assert_eq!(fake.requests().len(), 1);
    }
    let fake = FakeHttp::start([]).await;
    let mut drive = source(&fake, false, true);
    drive.config.auth = DriveAuth::ServiceAccount {
        client_email: READER_ACCOUNT.into(),
        private_key_ref: format!("file:{MARKER}/missing.pem"),
        delegated_subject: None,
    };
    let error = drive.probe().await.unwrap_err();
    assert_eq!(error, DocError::Denied);
    assert!(!format!("{error:?} {error} {:?}", drive.config.auth).contains(MARKER));
    drive.config.auth = DriveAuth::WorkloadIdentity {
        audience: "https://example.com/not-a-provider".into(),
        subject_token_ref: MARKER.into(),
        service_account: READER_ACCOUNT.into(),
    };
    assert_eq!(drive.probe().await, Err(DocError::Invalid));
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn rejected_or_ambiguous_positions_do_not_advance_the_cursor() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    s.direct_document(report(ROOT, "1", FIRST), vec![]);
    s.change("change-1", "change-1", true, vec![]);
    s.feed_response("change-1", error(StatusCode::BAD_REQUEST, "invalid"));
    s.change(
        "change-1",
        "change-2",
        false,
        vec![json!({
            "changeType":"file","fileId":DOC,"removed":false,
            "file":report(ROOT,"2",SECOND),
        })],
    );
    s.root();
    s.permission_page(DOC, None, Some("acl-stalled"), vec![]);
    s.permission_page(DOC, Some("acl-stalled"), Some("acl-stalled"), vec![]);
    s.change(
        "change-1",
        "change-2",
        false,
        vec![entry(report(ROOT, "2", SECOND))],
    );
    s.root();
    s.permissions(DOC, vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    assert_eq!(
        drive
            .list_changes(Some(&Cursor::new("invalid cursor")), LIMITS)
            .await,
        Err(DocError::Invalid)
    );
    assert_eq!(
        drive
            .list_changes(Some(&Cursor::new("x".repeat(64 * 1024 + 1))), LIMITS)
            .await,
        Err(DocError::TooLarge)
    );
    assert_eq!(
        drive
            .list_changes(
                None,
                DocLimits {
                    max_items: 0,
                    ..LIMITS
                }
            )
            .await,
        Err(DocError::Invalid)
    );
    for cursor in [
        json!({"format":1,"scope":drive.scope,"feed":"change-1","feed_has_more":false,"phase":"Feed"}),
        json!({"format":2,"scope":drive.scope,"feed":"change-1","feed_has_more":false,"phase":"Feed","items":{}}),
    ] {
        assert_eq!(
            drive
                .list_changes(Some(&Cursor::new(cursor.to_string())), LIMITS)
                .await,
            Err(DocError::Invalid)
        );
    }
    let first = drive.list_changes(None, LIMITS).await.unwrap();
    for _ in 0..3 {
        assert_eq!(
            drive.list_changes(first.next_cursor.as_ref(), LIMITS).await,
            Err(DocError::Invalid)
        );
    }
    let next = drive
        .list_changes(first.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_ne!(first_item(&first).version, first_item(&next).version);
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn refuses_an_outgoing_cursor_over_the_byte_limit() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_token(ScriptedResponse::json(json!({
        "startPageToken": "x".repeat(64 * 1024)
    })));
    s.root();
    s.snapshot(ROOT, None, None, vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    assert_eq!(drive.capabilities().change_detection, ChangeDetection::None);
    assert_eq!(
        drive.list_changes(None, LIMITS).await,
        Err(DocError::TooLarge)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn incomplete_snapshot_refuses_the_page() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    s.root();
    s.snapshot(ROOT, None, None, vec![]);
    *s.responses.last_mut().unwrap() = ScriptedResponse::json(json!({"incompleteSearch":true}));
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    assert_eq!(
        drive.list_changes(None, LIMITS).await,
        Err(DocError::Unavailable)
    );
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn sparse_or_malformed_records_keep_other_files_changes_and_permissions() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let mut first = report(ROOT, "1", FIRST);
    first.as_object_mut().unwrap().remove("trashed");
    s.root();
    s.snapshot(
        ROOT,
        None,
        None,
        vec![
            json!({"id":"bad-date","modifiedTime":"invalid time","parents":[ROOT]}),
            json!({"name":"missing file ID"}),
            file(
                "other-file",
                "off-scope.txt",
                "different-parent",
                "1",
                FIRST,
            ),
            first.clone(),
        ],
    );
    s.root();
    s.permissions(DOC, vec![
        json!({"type":"user","role":"reader"}),
        json!({"id":"unknown-role","type":"user"}),
        json!({"id":"bad-expiry","type":"user","role":"reader","expirationTime":"invalid time"}),
        grant("valid-user", "user"),
    ]);
    first.as_object_mut().unwrap().remove("parents");
    let valid = file("next-file", "next.txt", ROOT, "2", SECOND);
    s.change("change-1", "change-2", false, vec![
        entry(first),
        json!({"changeType":"file","fileId":"missing-resource"}),
        json!({"changeType":"file","fileId":"malformed-resource","file":{"id":"malformed-resource","parents":4}}),
        entry(valid),
    ]);
    s.root();
    s.permissions("next-file", vec![]);
    let fake = FakeHttp::start(s.responses).await;
    let inventory = Arc::new(AppliedItems::default());
    let drive = source(&fake, false, true).with_known_items(inventory.clone());
    let baseline = drive.list_changes(None, LIMITS).await.unwrap();
    assert_eq!(baseline.skipped.len(), 3);
    assert!(baseline
        .skipped
        .iter()
        .any(|skip| skip.reason == DocError::OutOfScope && skip.id.is_none()));
    let item = first_item(&baseline);
    assert_eq!(item.read_principals.len(), 1);
    assert_eq!(item.read_principals[0].id, "valid-user");
    inventory.apply(&baseline).await;
    let page = drive
        .list_changes(baseline.next_cursor.as_ref(), LIMITS)
        .await
        .unwrap();
    assert_eq!(page.skipped.len(), 3);
    assert!(page
        .skipped
        .iter()
        .any(|skip| skip.id.as_deref() == Some(DOC)));
    assert_eq!(page.changes.len(), 1);
    assert_eq!(first_item(&page).id, "next-file");
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn verifies_a_blob_without_content_type_or_optional_download_capability() {
    let mut s = Script::default();
    s.token(MARKER);
    s.start_position();
    let mut file = report(ROOT, "1", FIRST);
    file["capabilities"] = json!({});
    s.direct_document(file.clone(), vec![]);
    s.metadata(DOC, file.clone());
    s.root();
    s.media(FIRST);
    *s.responses.last_mut().unwrap() = ScriptedResponse::new(StatusCode::OK, FIRST);
    s.metadata(DOC, file);
    s.root();
    let fake = FakeHttp::start(s.responses).await;
    let drive = source(&fake, false, true);
    let initial = drive.list_changes(None, LIMITS).await.unwrap();
    let fetched = drive.fetch(first_item(&initial), LIMITS).await.unwrap();
    assert_eq!(fetched.bytes, FIRST.as_bytes());
    assert_eq!(fetched.media_type, TEXT);
    assert_requests(&fake, &s.requests);
}

#[tokio::test]
async fn fetch_refuses_download_restrictions_media_mismatch_and_post_read_revision_changes() {
    for (bad_media, denied, expected) in [
        (false, true, DocError::Denied),
        (true, false, DocError::UnsupportedMedia),
        (false, false, DocError::VersionChanged),
    ] {
        let mut s = Script::default();
        s.token(MARKER);
        s.start_position();
        let listed = report(ROOT, "1", FIRST);
        s.direct_document(listed.clone(), vec![]);
        let mut before = listed;
        before["capabilities"]["canDownload"] = json!(!denied);
        if bad_media {
            before["mimeType"] = json!("text/html");
        }
        s.metadata(DOC, before);
        s.root();
        if !denied && !bad_media {
            s.media(FIRST);
            s.metadata(DOC, report(ROOT, "2", SECOND));
        }
        let fake = FakeHttp::start(s.responses).await;
        let drive = source(&fake, false, true);
        let page = drive.list_changes(None, LIMITS).await.unwrap();
        assert_eq!(drive.fetch(first_item(&page), LIMITS).await, Err(expected));
        assert_requests(&fake, &s.requests);
    }
}

#[tokio::test]
#[ignore = "requires Node.js to generate an ephemeral RSA key"]
async fn service_account_posts_a_signed_assertion_with_optional_delegation() {
    let generated = std::process::Command::new("node")
        .args([
            "-e",
            r#"
        const { generateKeyPairSync } = require('node:crypto');
        const { privateKey, publicKey } = generateKeyPairSync('rsa', { modulusLength: 2048 });
        process.stdout.write(JSON.stringify({
            pem: privateKey.export({type:'pkcs8',format:'pem'}),
            publicDer: publicKey.export({type:'pkcs1',format:'der'}).toString('base64')
        }));
    "#,
        ])
        .output()
        .unwrap();
    assert!(generated.status.success());
    let generated: Value = serde_json::from_slice(&generated.stdout).unwrap();
    let secret = "MATRIX_GDRIVE_EPHEMERAL_JWT_TEST_KEY";
    std::env::set_var(secret, generated["pem"].as_str().unwrap());
    for subject in [None, Some("delegated@example.com")] {
        let mut s = Script::default();
        s.push(
            "/token",
            &[],
            ScriptedResponse::json(json!({
                "access_token":MARKER,"expires_in":3600,"token_type":"Bearer"
            })),
        );
        s.requests.last_mut().unwrap().method = Method::POST;
        s.bearer = Some(MARKER);
        s.push(
            "/drive/v3/about",
            &[("fields", "user(permissionId)")],
            ScriptedResponse::json(json!({"user":{"permissionId":IDENTITY}})),
        );
        s.root();
        let fake = FakeHttp::start(s.responses).await;
        let mut drive = source(&fake, false, true);
        drive.config.auth = DriveAuth::ServiceAccount {
            client_email: "service@example.com".into(),
            private_key_ref: format!("env:{secret}"),
            delegated_subject: subject.map(str::to_owned),
        };
        drive.probe().await.unwrap();
        let records = assert_requests(&fake, &s.requests);
        let form: BTreeMap<_, _> = url_form(&records[0].body).collect();
        assert_eq!(
            form["grant_type"],
            "urn:ietf:params:oauth:grant-type:jwt-bearer"
        );
        let (input, signature) = form["assertion"].rsplit_once('.').unwrap();
        let (header, claims) = input.split_once('.').unwrap();
        let decode = |value| {
            serde_json::from_slice::<Value>(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(value)
                    .unwrap(),
            )
            .unwrap()
        };
        assert_eq!(decode(header), json!({"alg":"RS256","typ":"JWT"}));
        let claims = decode(claims);
        assert_eq!(claims["scope"], DriveAccess::Content.scope());
        assert_eq!(claims["aud"], "https://oauth2.googleapis.com/token");
        assert_eq!(claims["iss"], "service@example.com");
        assert_eq!(claims.get("sub").and_then(Value::as_str), subject);
        assert_eq!(
            claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(),
            3600
        );
        let signature = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(signature)
            .unwrap();
        let public = base64::engine::general_purpose::STANDARD
            .decode(generated["publicDer"].as_str().unwrap())
            .unwrap();
        ring::signature::UnparsedPublicKey::new(
            &ring::signature::RSA_PKCS1_2048_8192_SHA256,
            public,
        )
        .verify(input.as_bytes(), &signature)
        .unwrap();
    }
    std::env::remove_var(secret);
}

fn url_form(body: &[u8]) -> impl Iterator<Item = (String, String)> {
    let mut url = Url::parse("http://example.com/").unwrap();
    url.set_query(Some(std::str::from_utf8(body).unwrap()));
    url.query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect::<Vec<_>>()
        .into_iter()
}
