// SPDX-License-Identifier: Apache-2.0
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use chrono::{DateTime, Utc};
use munarium_matrix_docsource::{
    ChangePage, Cursor, DocChange, DocError, DocSkip, DocumentRef, LogicalPath, PrincipalKind,
    ReadPrincipal, Result,
};
use serde::{de::IgnoredAny, Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use crate::{
    acl::{normalize, Grantee, SharedLink},
    advance_marker, media_type, valid_id, valid_sha1, BoxSource,
};

const FOLDER_FIELDS: &str = "id,type,shared_link,path_collection,item_status";
const FILE_FIELDS: &str = "id,type,name,size,modified_at,file_version,sha1,owned_by,shared_link,path_collection,item_status,is_accessible_via_shared_link";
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
    next_stream_position: Option<String>,
}

#[derive(Deserialize)]
struct Folder {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    item_status: Option<String>,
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

#[derive(Serialize, Deserialize)]
struct Traversal {
    todo: VecDeque<FolderPage>,
    folders: BTreeSet<String>,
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
struct FolderPage {
    chain: Vec<String>,
    marker: Option<String>,
    seen_markers: BTreeSet<String>,
}

impl FolderPage {
    fn new(chain: Vec<String>) -> Self {
        Self {
            chain,
            marker: None,
            seen_markers: BTreeSet::new(),
        }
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

impl BoxSource {
    pub(crate) async fn verify_file_scope(&self, id: &str, deadline: Instant) -> Result<()> {
        let file: FileScope = self
            .json(
                &format!("files/{id}"),
                &[("fields", "id,type,path_collection,item_status")],
                deadline,
            )
            .await?;
        if file.id != id
            || file.kind != "file"
            || file
                .item_status
                .as_deref()
                .is_some_and(|status| status != "active")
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
        if state.scan.is_none() && self.reconcile(&mut state, deadline).await? {
            state.scan = Some(Scan {
                traversal: Traversal {
                    todo: self
                        .config
                        .folder_ids
                        .iter()
                        .map(|id| FolderPage::new(vec![id.clone()]))
                        .collect(),
                    folders: self.config.folder_ids.iter().cloned().collect(),
                },
                items: ScanItems::default(),
            });
        }
        if let Some(scan) = &mut state.scan {
            // A folder-only response may open a new frame without producing
            // a document. Bound that traversal work for an individual call.
            for _ in 0..8 {
                if !scan.items.pending.is_empty()
                    || !skipped.is_empty()
                    || scan.traversal.todo.is_empty()
                {
                    break;
                }
                for observation in self
                    .scan_page(&mut scan.traversal, max_items, deadline)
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
            if scan.traversal.todo.is_empty() && scan.items.pending.is_empty() {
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
        let initial = state.position.is_none();
        let position = state.position.as_deref().unwrap_or("now");
        let (events, reset) = match self.events(position, deadline).await {
            // A rejected retained cursor can be recovered only with a fresh
            // baseline. Keep the old inventory until the new scan completes.
            Err(DocError::Invalid) if !initial => (self.events("now", deadline).await?, true),
            result => (result?, initial),
        };
        let due = state.reconciled_at.is_none_or(|last| {
            (Utc::now() - last).to_std().unwrap_or_default() >= self.reconcile_interval
        });
        let activity = events.entries.is_some_and(|entries| !entries.is_empty())
            || events.chunk_size.is_some_and(|size| size > 0);
        if let Some(position) = events.next_stream_position {
            state.position = Some(position);
        }
        Ok(reset || activity || due)
    }

    async fn events(&self, position: &str, deadline: Instant) -> Result<Events> {
        self.json(
            "events",
            &[
                ("stream_type", "changes"),
                ("stream_position", position),
                ("limit", "100"),
            ],
            deadline,
        )
        .await
    }

    async fn scan_page(
        &self,
        traversal: &mut Traversal,
        max_items: usize,
        deadline: Instant,
    ) -> Result<Vec<Observation>> {
        let mut frame = traversal.todo.pop_front().ok_or(DocError::Invalid)?;
        let inherited = self.folder_grants(&frame.chain, deadline).await?;
        let id = frame.chain.last().ok_or(DocError::Invalid)?;
        let limit = max_items.min(100);
        let page_size = limit.to_string();
        let mut query = vec![
            ("usemarker", "true"),
            ("limit", &page_size),
            ("fields", FILE_FIELDS),
        ];
        if let Some(marker) = &frame.marker {
            query.push(("marker", marker));
        }
        let page: MarkerPage<Value> = self
            .json(&format!("folders/{id}/items"), &query, deadline)
            .await?;
        let (entries, next_marker) = page.into_parts()?;
        if entries.len() > limit {
            return Err(DocError::Invalid);
        }
        let mut observations = Vec::new();
        for raw in entries {
            let id = raw
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| valid_id(id))
                .map(str::to_owned);
            let Ok(entry) = serde_json::from_value::<Entry>(raw) else {
                observations.push(Observation::Skipped(DocSkip {
                    id,
                    reason: DocError::Invalid,
                }));
                continue;
            };
            let scope_ok = entry.path_collection.as_ref().is_none_or(|path| {
                path.folders().is_ok_and(|folders| {
                    folders.len() >= frame.chain.len()
                        && folders[folders.len() - frame.chain.len()..]
                            .iter()
                            .map(|parent| &parent.id)
                            .eq(&frame.chain)
                })
            });
            if id.is_none()
                || !scope_ok
                || entry
                    .item_status
                    .as_deref()
                    .is_some_and(|status| status != "active")
            {
                observations.push(Observation::Skipped(DocSkip {
                    id,
                    reason: DocError::Invalid,
                }));
                continue;
            }
            match entry.kind.as_str() {
                "folder" => {
                    if !traversal.folders.insert(entry.id.clone()) {
                        observations.push(Observation::Skipped(DocSkip {
                            id,
                            reason: DocError::Invalid,
                        }));
                        continue;
                    }
                    let mut chain = frame.chain.clone();
                    chain.push(entry.id);
                    traversal.todo.push_back(FolderPage::new(chain));
                }
                "web_link" => observations.push(Observation::Skipped(DocSkip {
                    id: Some(format!("web_link:{}", entry.id)),
                    reason: DocError::UnsupportedMedia,
                })),
                "file" => {
                    observations.push(Observation::File {
                        id: entry.id.clone(),
                        item: self
                            .document(entry, &frame.chain, &inherited, deadline)
                            .await?,
                    });
                }
                _ => observations.push(Observation::Skipped(DocSkip {
                    id,
                    reason: DocError::Invalid,
                })),
            }
        }
        frame.marker = advance_marker(&mut frame.seen_markers, next_marker)?;
        if frame.marker.is_some() {
            traversal.todo.push_front(frame);
        }
        Ok(observations)
    }

    async fn folder_grants(
        &self,
        chain: &[String],
        deadline: Instant,
    ) -> Result<Vec<ReadPrincipal>> {
        let root = chain.first().ok_or(DocError::Invalid)?;
        if !self.config.folder_ids.contains(root) || !chain.iter().all(|id| valid_id(id)) {
            return Err(DocError::OutOfScope);
        }
        let mut grants = Vec::new();
        for (index, id) in chain.iter().enumerate() {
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
                || folder
                    .item_status
                    .as_deref()
                    .is_some_and(|status| status != "active")
                || !ancestors[prefix..].iter().map(|entry| &entry.id).eq(ids)
                || ancestors[..prefix]
                    .iter()
                    .any(|entry| self.config.folder_ids.contains(&entry.id))
            {
                return Err(DocError::OutOfScope);
            }
            grants.extend(self.collaborators("folder", id, deadline).await?);
            grants.extend(folder.shared_link.and_then(|link| link.principal()));
        }
        Ok(grants)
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
