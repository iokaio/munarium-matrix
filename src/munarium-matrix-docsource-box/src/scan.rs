// SPDX-License-Identifier: Apache-2.0
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use chrono::{DateTime, Utc};
use munarium_matrix_docsource::{
    ChangePage, Cursor, DocChange, DocError, DocSkip, DocumentRef, LogicalPath, PrincipalKind,
    ReadPrincipal, Result,
};
use reqwest::StatusCode;
use serde::{de::IgnoredAny, Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use crate::{
    acl::{normalize, Grantee, SharedLink},
    media_type,
    paging::{Marker, Traversal},
    transport, valid_id, valid_sha1, BoxSource, METADATA_LIMIT,
};

const FOLDER_FIELDS: &str = "id,type,shared_link,path_collection,item_status,trashed_at";
// Box's owned_by field is a User (Mini) resource that includes login.
const FILE_FIELDS: &str = "id,type,name,size,modified_at,file_version,sha1,owned_by,shared_link,path_collection,item_status,trashed_at,is_accessible_via_shared_link";
pub(crate) const MAX_CURSOR_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
pub(crate) struct MarkerPage<T> {
    entries: Option<Vec<T>>,
    next_marker: Option<String>,
    total_count: Option<usize>,
}

impl<T> MarkerPage<T> {
    pub(crate) fn into_parts(self) -> Result<(Vec<T>, Option<String>)> {
        // A missing collection cannot support a complete inventory or ACL.
        let entries = self.entries.ok_or(DocError::Invalid)?;
        // Offset responses carry total_count. Refuse one that could silently
        // truncate a folder or a set of read grants.
        if self.total_count.is_some_and(|count| count > entries.len())
            && self.next_marker.as_deref().is_none_or(str::is_empty)
        {
            return Err(DocError::Invalid);
        }
        Ok((entries, self.next_marker))
    }
}

#[derive(Deserialize)]
struct Events {
    entries: Option<Vec<IgnoredAny>>,
    chunk_size: Option<usize>,
    next_stream_position: Option<StreamPosition>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StreamPosition {
    Text(String),
    Integer(i64),
}

impl From<StreamPosition> for String {
    fn from(position: StreamPosition) -> Self {
        match position {
            StreamPosition::Text(value) => value,
            StreamPosition::Integer(value) => value.to_string(),
        }
    }
}

#[derive(Deserialize)]
struct Folder {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    item_status: Option<String>,
    trashed_at: Option<DateTime<Utc>>,
    path_collection: Option<PathCollection>,
    shared_link: Option<SharedLink>,
}

#[derive(Deserialize)]
struct Entry {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    name: Option<String>,
    path_collection: Option<PathCollection>,
    item_status: Option<String>,
    trashed_at: Option<DateTime<Utc>>,
    size: Option<u64>,
    modified_at: Option<DateTime<Utc>>,
    sha1: Option<String>,
    file_version: Option<FileVersion>,
    owned_by: Option<Grantee>,
    shared_link: Option<SharedLink>,
    is_accessible_via_shared_link: Option<bool>,
}

#[derive(Deserialize)]
struct FileVersion {
    id: String,
    sha1: Option<String>,
}

#[derive(Deserialize)]
struct PathCollection {
    total_count: Option<usize>,
    entries: Option<Vec<PathFolder>>,
}

#[derive(Deserialize)]
struct PathFolder {
    id: String,
    name: Option<String>,
    #[serde(rename = "type")]
    kind: String,
}

impl PathCollection {
    fn folders(&self) -> Result<&[PathFolder]> {
        let entries = self.entries.as_deref().ok_or(DocError::Invalid)?;
        let mut seen = BTreeSet::new();
        if self.total_count.is_some_and(|count| count != entries.len())
            || entries.iter().any(|entry| {
                entry.kind != "folder" || !valid_id(&entry.id) || !seen.insert(&entry.id)
            })
        {
            return Err(DocError::Invalid);
        }
        Ok(entries)
    }
}

#[derive(Deserialize)]
struct FileScope {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    path_collection: Option<PathCollection>,
    item_status: Option<String>,
    trashed_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, Deserialize)]
struct State {
    scope: String,
    position: Option<String>,
    reconciled_at: Option<DateTime<Utc>>,
    prior: BTreeMap<String, Fingerprint>,
    scan: Option<Scan>,
}

impl State {
    fn from_cursor(scope: &str, cursor: Option<&Cursor>) -> Result<Self> {
        let Some(cursor) = cursor else {
            return Ok(Self {
                scope: scope.to_owned(),
                position: None,
                reconciled_at: None,
                prior: BTreeMap::new(),
                scan: None,
            });
        };
        check_cursor_size(cursor.as_str())?;
        let state: Self = serde_json::from_str(cursor.as_str()).map_err(|_| DocError::Invalid)?;
        if state.scope != scope {
            return Err(DocError::OutOfScope);
        }
        Ok(state)
    }

    fn cursor(&self) -> Result<Cursor> {
        let encoded = serde_json::to_string(self).map_err(|_| DocError::Invalid)?;
        check_cursor_size(&encoded)?;
        Ok(Cursor::new(encoded))
    }
}

fn check_cursor_size(encoded: &str) -> Result<()> {
    if encoded.len() > MAX_CURSOR_BYTES {
        return Err(DocError::TooLarge);
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Scan {
    // Keep the existing wire shape until the worker owns the inventory.
    #[serde(flatten)]
    traversal: Traversal,
    #[serde(flatten)]
    items: ScanItems,
}

#[derive(Default)]
pub(crate) struct FolderCache {
    pass: Option<(Option<String>, Option<DateTime<Utc>>)>,
    ancestors: Vec<(String, Vec<ReadPrincipal>)>,
}

impl FolderCache {
    fn select_pass(&mut self, state: &State, starting: bool) {
        let pass = (state.position.clone(), state.reconciled_at);
        if starting || self.pass.as_ref() != Some(&pass) {
            self.ancestors.clear();
            self.pass = Some(pass);
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct ScanItems {
    current: BTreeMap<String, Option<Fingerprint>>,
    pending: VecDeque<DocChange>,
    #[serde(default)]
    incomplete: bool,
}

enum Observation {
    File {
        id: String,
        item: Result<DocumentRef>,
    },
    Skipped(DocSkip),
    FolderRestarted,
}

impl ScanItems {
    fn observe(
        &mut self,
        observation: Observation,
        prior: &mut BTreeMap<String, Fingerprint>,
        skipped: &mut Vec<DocSkip>,
    ) -> Result<()> {
        let (id, item) = match observation {
            Observation::File { id, item } => (id, item),
            Observation::Skipped(skip) => {
                self.incomplete |= skip.reason != DocError::UnsupportedMedia;
                skipped.push(skip);
                return Ok(());
            }
            Observation::FolderRestarted => {
                self.incomplete = true;
                return Ok(());
            }
        };
        if self.current.contains_key(&id) {
            self.incomplete = true;
            skipped.push(DocSkip {
                id: Some(id),
                reason: DocError::Invalid,
            });
            return Ok(());
        }
        let summary = match item {
            Ok(item) => Some(record_changes(&mut self.pending, item, prior.remove(&id))?),
            Err(reason) => {
                self.incomplete |= reason != DocError::UnsupportedMedia;
                skipped.push(DocSkip {
                    id: Some(id.clone()),
                    reason,
                });
                // A formerly supported file leaves coverage at pass completion.
                None
            }
        };
        self.current.insert(id, summary);
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Fingerprint {
    path: LogicalPath,
    content: String,
    acl: String,
}

impl Fingerprint {
    fn of(item: &DocumentRef) -> Result<Self> {
        Ok(Self {
            path: item.path.clone(),
            content: fingerprint(&(&item.version, item.size, &item.media_type, item.modified_at))?,
            acl: fingerprint(&item.read_principals)?,
        })
    }
}

fn fingerprint(value: &impl Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(value).map_err(|_| DocError::Invalid)?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

fn listing_signature(entries: &[Value]) -> Result<String> {
    let order: Vec<_> = entries
        .iter()
        .map(|entry| (entry.get("type"), entry.get("id")))
        .collect();
    fingerprint(&order)
}

impl BoxSource {
    pub(crate) async fn verify_file_scope(&self, id: &str, deadline: Instant) -> Result<()> {
        let file: FileScope = self
            .json(
                &format!("files/{id}"),
                &[("fields", "id,type,path_collection,item_status,trashed_at")],
                deadline,
            )
            .await?;
        if file.id != id
            || file.kind != "file"
            || file.item_status.as_deref() != Some("active")
            || file.trashed_at.is_some()
            || !file
                .path_collection
                .ok_or(DocError::OutOfScope)?
                .folders()?
                .iter()
                .any(|item| self.config.folder_ids.contains(&item.id))
        {
            return Err(DocError::OutOfScope);
        }
        Ok(())
    }

    pub(crate) async fn changes(
        &self,
        cursor: Option<&Cursor>,
        max_items: usize,
        deadline: Instant,
    ) -> Result<ChangePage> {
        let mut state = State::from_cursor(&self.scope, cursor)?;
        let mut changes = Vec::new();
        let mut skipped = Vec::new();
        let starting = state.scan.is_none() && self.reconcile(&mut state, deadline).await?;
        if starting {
            state.scan = Some(Scan {
                traversal: Traversal::start(&self.config.folder_ids),
                items: ScanItems::default(),
            });
        }
        if state.scan.is_some() {
            let mut cache = self.folder_cache.lock().await;
            cache.select_pass(&state, starting);
            let scan = state.scan.as_mut().ok_or(DocError::Invalid)?;
            // A folder-only response may open a new frame without producing
            // a document. Bound that traversal work for an individual call.
            for _ in 0..8 {
                if !scan.items.pending.is_empty()
                    || !skipped.is_empty()
                    || scan.traversal.is_empty()
                {
                    break;
                }
                for observation in self
                    .scan_page(&mut scan.traversal, &mut cache, max_items, deadline)
                    .await?
                {
                    scan.items
                        .observe(observation, &mut state.prior, &mut skipped)?;
                }
            }
            let available = max_items - skipped.len();
            changes.extend(
                scan.items
                    .pending
                    .drain(..available.min(scan.items.pending.len())),
            );
            if scan.traversal.is_empty() && scan.items.pending.is_empty() {
                if !scan.items.incomplete {
                    while changes.len() < available {
                        let Some((id, _)) = state.prior.pop_first() else {
                            break;
                        };
                        changes.push(DocChange::Delete {
                            id,
                            scope: self.scope.clone(),
                        });
                    }
                }
                if scan.items.incomplete || state.prior.is_empty() {
                    state.prior.extend(
                        std::mem::take(&mut scan.items.current)
                            .into_iter()
                            .filter_map(|(id, item)| item.map(|item| (id, item))),
                    );
                    state.scan = None;
                    state.reconciled_at = Some(Utc::now());
                }
            }
        }
        let page = ChangePage {
            changes,
            skipped,
            next_cursor: Some(state.cursor()?),
            more: state.scan.is_some(),
        };
        page.validate(cursor, max_items)?;
        Ok(page)
    }

    async fn reconcile(&self, state: &mut State, deadline: Instant) -> Result<bool> {
        let Some(position) = state.position.as_deref() else {
            state.position = self.events_tip(deadline).await?;
            return Ok(true);
        };
        let Some(events) = self.events(position, deadline).await? else {
            state.position = self.events_tip(deadline).await?;
            return Ok(true);
        };
        let activity = events.entries.is_some_and(|entries| !entries.is_empty())
            || events.chunk_size.is_some_and(|size| size > 0);
        if activity {
            // Enumeration covers the backlog, so catch up to the tip before
            // reading the tree instead of revisiting a chunk on every pass.
            let tip = self.events_tip(deadline).await?;
            state.position = tip.or_else(|| events.next_stream_position.map(Into::into));
            return Ok(true);
        }
        let due = state.reconciled_at.is_none_or(|last| {
            (Utc::now() - last).to_std().unwrap_or_default() >= self.reconcile_interval
        });
        if let Some(position) = events.next_stream_position.map(Into::into) {
            state.position = Some(position);
        }
        Ok(due)
    }

    async fn events_tip(&self, deadline: Instant) -> Result<Option<String>> {
        let event_page = self
            .events("now", deadline)
            .await?
            .ok_or(DocError::Invalid)?;
        Ok(event_page.next_stream_position.map(Into::into))
    }

    async fn events(&self, position: &str, deadline: Instant) -> Result<Option<Events>> {
        let response = self
            .get(
                "events",
                &[
                    ("stream_type", "changes"),
                    ("stream_position", position),
                    ("limit", "100"),
                ],
                deadline,
            )
            .await?;
        if response.status() == StatusCode::BAD_REQUEST {
            return if transport::rejects_parameter(response, "stream_position").await? {
                Ok(None)
            } else {
                Err(DocError::Invalid)
            };
        }
        transport::json(response, METADATA_LIMIT).await.map(Some)
    }

    async fn scan_page(
        &self,
        traversal: &mut Traversal,
        cache: &mut FolderCache,
        max_items: usize,
        deadline: Instant,
    ) -> Result<Vec<Observation>> {
        let frame = traversal.current()?.clone();
        let chain = traversal.chain();
        let inherited = self.folder_grants(&chain, cache, deadline).await?;
        let (mut token, mut offset, limit, replay_signature) = match frame.marker {
            Marker::Page(token) => (token, 0, max_items.min(1000), None),
            Marker::Within {
                token,
                offset,
                limit,
                signature,
            } => (token, offset, limit, Some(signature)),
            Marker::Complete => return Err(DocError::Invalid),
        };
        let mut page = self
            .folder_page(&frame.id, token.as_deref(), limit, deadline)
            .await?;
        let mut observations = Vec::new();
        let changed = match (&page, replay_signature) {
            (Some((entries, _)), Some(signature)) => listing_signature(entries)? != signature,
            _ => false,
        };
        if changed || page.is_none() {
            if token.take().is_some() {
                page = self.folder_page(&frame.id, None, limit, deadline).await?;
            }
            offset = 0;
            observations.push(Observation::FolderRestarted);
        }
        let (entries, next_marker) = page.ok_or(DocError::Invalid)?;
        if entries.len() > limit || offset > entries.len() {
            return Err(DocError::Invalid);
        }
        let count = entries.len();
        let mut visited = offset;
        let mut child = None;
        for raw in entries.iter().skip(offset).take(max_items) {
            visited += 1;
            let id = raw
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| valid_id(id))
                .map(str::to_owned);
            let Ok(entry) = Entry::deserialize(raw) else {
                observations.push(Observation::Skipped(DocSkip {
                    id,
                    reason: DocError::Invalid,
                }));
                continue;
            };
            let scope_ok = entry.path_collection.as_ref().is_none_or(|path| {
                path.folders().is_ok_and(|folders| {
                    folders.len() >= chain.len()
                        && folders[folders.len() - chain.len()..]
                            .iter()
                            .map(|parent| &parent.id)
                            .eq(&chain)
                })
            });
            if id.is_none()
                || !scope_ok
                || entry.item_status.as_deref() != Some("active")
                || entry.trashed_at.is_some()
            {
                observations.push(Observation::Skipped(DocSkip {
                    id,
                    reason: DocError::Invalid,
                }));
                continue;
            }
            match entry.kind.as_str() {
                "folder" => {
                    if let Err(reason) = traversal.check_child(&entry.id, &self.config.folder_ids) {
                        observations.push(Observation::Skipped(DocSkip { id, reason }));
                        continue;
                    }
                    child = Some(entry.id);
                    break;
                }
                "web_link" => observations.push(Observation::Skipped(DocSkip {
                    id: Some(format!("web_link:{}", entry.id)),
                    reason: DocError::UnsupportedMedia,
                })),
                "file" => {
                    observations.push(Observation::File {
                        id: entry.id.clone(),
                        item: self.document(entry, &chain, &inherited, deadline).await?,
                    });
                }
                _ => observations.push(Observation::Skipped(DocSkip {
                    id,
                    reason: DocError::Invalid,
                })),
            }
        }
        let marker = if visited < count {
            Marker::Within {
                token,
                offset: visited,
                limit,
                signature: listing_signature(&entries)?,
            }
        } else {
            Marker::next(token, next_marker)?
        };
        traversal.advance(marker, child, &self.config.folder_ids)?;
        Ok(observations)
    }

    // None denotes Box explicitly rejecting the supplied marker.
    async fn folder_page(
        &self,
        id: &str,
        marker: Option<&str>,
        limit: usize,
        deadline: Instant,
    ) -> Result<Option<(Vec<Value>, Option<String>)>> {
        let page_size = limit.to_string();
        let mut query = vec![
            ("usemarker", "true"),
            ("limit", &page_size),
            ("fields", FILE_FIELDS),
        ];
        if let Some(marker) = marker {
            query.push(("marker", marker));
        }
        let response = self
            .get(&format!("folders/{id}/items"), &query, deadline)
            .await?;
        if marker.is_some() && response.status() == StatusCode::BAD_REQUEST {
            return if transport::rejects_parameter(response, "marker").await? {
                Ok(None)
            } else {
                Err(DocError::Invalid)
            };
        }
        let page: MarkerPage<Value> = transport::json(response, METADATA_LIMIT).await?;
        page.into_parts().map(Some)
    }

    async fn folder_grants(
        &self,
        chain: &[String],
        cache: &mut FolderCache,
        deadline: Instant,
    ) -> Result<Vec<ReadPrincipal>> {
        let root = chain.first().ok_or(DocError::Invalid)?;
        if !self.config.folder_ids.contains(root) || !chain.iter().all(|id| valid_id(id)) {
            return Err(DocError::OutOfScope);
        }
        let shared = chain
            .iter()
            .zip(&cache.ancestors)
            .take_while(|(id, (cached, _))| *id == cached)
            .count();
        cache.ancestors.truncate(shared);
        for (index, id) in chain.iter().enumerate().skip(shared) {
            let folder: Folder = self
                .json(
                    &format!("folders/{id}"),
                    &[("fields", FOLDER_FIELDS)],
                    deadline,
                )
                .await?;
            let ancestors = match &folder.path_collection {
                Some(path) => path.folders()?,
                None if id == "0" => &[],
                None => return Err(DocError::OutOfScope),
            };
            let ids = &chain[..index];
            let prefix = ancestors
                .len()
                .checked_sub(ids.len())
                .ok_or(DocError::OutOfScope)?;
            if folder.id != *id
                || folder.kind != "folder"
                || folder.item_status.as_deref() != Some("active")
                || folder.trashed_at.is_some()
                || !ancestors[prefix..].iter().map(|entry| &entry.id).eq(ids)
                || ancestors[..prefix]
                    .iter()
                    .any(|entry| self.config.folder_ids.contains(&entry.id))
            {
                return Err(DocError::OutOfScope);
            }
            let mut grants = self.collaborators("folder", id, deadline).await?;
            grants.extend(folder.shared_link.and_then(|link| link.principal()));
            cache.ancestors.push((id.clone(), grants));
        }
        Ok(cache
            .ancestors
            .iter()
            .flat_map(|(_, grants)| grants.iter().cloned())
            .collect())
    }

    // The inner error describes an individual unsupported item. A failed
    // vendor read or incomplete ACL is an outer error and rolls back the page.
    async fn document(
        &self,
        entry: Entry,
        chain: &[String],
        inherited: &[ReadPrincipal],
        deadline: Instant,
    ) -> Result<Result<DocumentRef>> {
        let parents = match &entry.path_collection {
            Some(path) => {
                let parents = path.folders()?;
                &parents[parents.len() - chain.len() + 1..]
            }
            None if chain.len() == 1 => &[],
            None => return Ok(Err(DocError::Invalid)),
        };
        let Some(name) = entry.name.as_deref() else {
            return Ok(Err(DocError::Invalid));
        };
        let names = parents
            .iter()
            .map(|parent| parent.name.as_deref().unwrap_or_default());
        let prefix = (self.config.folder_ids.len() > 1).then_some(chain[0].as_str());
        let parts = prefix.into_iter().chain(names).chain(std::iter::once(name));
        let mut path = String::new();
        for part in parts {
            if part.contains('/') || part.is_empty() {
                return Ok(Err(DocError::Invalid));
            }
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(part);
        }
        let path = match LogicalPath::new(path) {
            Ok(path) => path,
            Err(error) => return Ok(Err(error)),
        };
        let media = match media_type(path.as_str()) {
            Ok(media) => media,
            Err(error) => return Ok(Err(error)),
        };
        let Some(version) = entry.file_version.as_ref() else {
            return Ok(Err(DocError::Invalid));
        };
        let hash = version
            .sha1
            .as_deref()
            .or(entry.sha1.as_deref())
            .filter(|sha| valid_sha1(sha));
        let (Some(hash), Some(modified_at)) = (hash, entry.modified_at) else {
            return Ok(Err(DocError::Invalid));
        };
        if !valid_id(&version.id)
            || entry
                .sha1
                .as_deref()
                .is_some_and(|sha| !sha.eq_ignore_ascii_case(hash))
        {
            return Ok(Err(DocError::Invalid));
        }
        let mut grants = self.collaborators("file", &entry.id, deadline).await?;
        grants.extend(entry.owned_by.and_then(Grantee::principal));
        grants.extend(
            inherited
                .iter()
                .filter(|grant| {
                    grant.kind != PrincipalKind::Link
                        || entry.is_accessible_via_shared_link == Some(true)
                })
                .cloned(),
        );
        grants.extend(entry.shared_link.and_then(|link| link.principal()));
        normalize(&mut grants);
        Ok(Ok(DocumentRef {
            id: entry.id,
            scope: self.scope.clone(),
            path,
            version: format!("{}:{}", version.id, hash.to_ascii_lowercase()),
            size: entry.size,
            media_type: media.to_owned(),
            modified_at,
            read_principals: grants,
            export_media_type: None,
        }))
    }
}

fn record_changes(
    pending: &mut VecDeque<DocChange>,
    item: DocumentRef,
    previous: Option<Fingerprint>,
) -> Result<Fingerprint> {
    let summary = Fingerprint::of(&item)?;
    if let Some(previous) = previous {
        if previous.acl != summary.acl {
            pending.push_back(DocChange::AccessChanged { item: item.clone() });
        }
        if previous.path != summary.path {
            pending.push_back(DocChange::Moved {
                item: item.clone(),
                old_path: previous.path,
            });
        }
        if previous.content != summary.content {
            pending.push_back(DocChange::Upsert { item });
        }
    } else {
        pending.push_back(DocChange::Upsert { item });
    }
    Ok(summary)
}
