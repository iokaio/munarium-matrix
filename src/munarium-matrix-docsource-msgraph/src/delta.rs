// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use munarium_matrix_docsource::{
    ChangePage, Cursor, DocChange, DocError, DocLimits, DocSkip, DocumentRef, LogicalPath, Result,
};
use reqwest::{header::LOCATION, StatusCode, Url};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::{
    fingerprint, http,
    model::{Collection, DriveItem},
    valid_component, Continuation, Folder, GraphSource, Scope,
};

const CURSOR_VERSION: u8 = 2;
pub(crate) const CURSOR_MAX_BYTES: usize = 64 * 1024;
const GRAPH_PAGE_SIZE: &str = "100";
const ITEM_READS_PER_PAGE: usize = 32;

#[derive(Serialize, Deserialize)]
struct State {
    version: u8,
    binding: String,
    drives: BTreeMap<String, DriveState>,
    inventory: Option<Inventory>,
    /// Drives remaining in this poll, including any in-progress vendor page.
    remaining: VecDeque<String>,
    pending_deletions: VecDeque<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Inventory {
    next: Option<String>,
    ids: BTreeSet<String>,
    visited: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
struct DriveState {
    link: Option<String>,
    files: BTreeMap<String, Tracked>,
    /// Present on initial or replacement enumerations. Retain the previous
    /// inventory until Graph delivers a terminal deltaLink for this drive.
    seen: Option<BTreeSet<String>>,
    tombstones: BTreeSet<String>,
    visited: BTreeSet<String>,
    work: Option<DriveWork>,
}

impl Default for DriveState {
    fn default() -> Self {
        Self {
            link: None,
            files: BTreeMap::new(),
            seen: Some(BTreeSet::new()),
            tombstones: BTreeSet::new(),
            visited: BTreeSet::new(),
            work: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct DriveWork {
    next: String,
    terminal: bool,
    items: VecDeque<String>,
}

#[derive(Serialize, Deserialize)]
struct Tracked {
    ancestors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    published: Option<Published>,
}

#[derive(Serialize, Deserialize)]
struct Published {
    version: String,
    path: LogicalPath,
    acl_hash: String,
    metadata_hash: String,
}

impl Published {
    fn from_item(item: &DocumentRef) -> Result<Self> {
        Ok(Self {
            version: item.version.clone(),
            path: item.path.clone(),
            acl_hash: fingerprint(&item.read_principals)?,
            metadata_hash: fingerprint(&(&item.media_type, item.size, item.modified_at))?,
        })
    }
}

struct Output {
    max_items: usize,
    changes: Vec<DocChange>,
    skipped: Vec<DocSkip>,
}

impl Output {
    fn full(&self) -> bool {
        self.changes.len().saturating_add(self.skipped.len()) >= self.max_items
    }
}

enum SkipReason {
    Invalid,
    UnsupportedMedia,
    MissingVersion,
}

impl From<SkipReason> for DocError {
    fn from(reason: SkipReason) -> Self {
        match reason {
            SkipReason::Invalid => Self::Invalid,
            SkipReason::UnsupportedMedia => Self::UnsupportedMedia,
            SkipReason::MissingVersion => Self::VersionChanged,
        }
    }
}

enum Delta {
    Page(Collection<DriveItem>),
    Expired(Url),
}

impl GraphSource {
    pub(crate) async fn list_inner(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        deadline: Instant,
    ) -> Result<ChangePage> {
        if limits.max_items == 0 {
            return Err(DocError::Invalid);
        }
        // Stop starting item reads halfway through the call budget. An item
        // already in progress can use the rest of the budget as usual.
        let started = Instant::now();
        let defer_at = started + deadline.saturating_duration_since(started) / 2;
        let mut state: State = match cursor {
            Some(cursor) if cursor.as_str().len() > CURSOR_MAX_BYTES => {
                return Err(DocError::TooLarge)
            }
            Some(cursor) => serde_json::from_str(cursor.as_str()).map_err(|_| DocError::Invalid)?,
            None => State {
                version: CURSOR_VERSION,
                binding: self.cursor_binding.clone(),
                drives: BTreeMap::new(),
                inventory: None,
                remaining: VecDeque::new(),
                pending_deletions: VecDeque::new(),
            },
        };
        if state.version != CURSOR_VERSION || state.binding != self.cursor_binding {
            return Err(DocError::OutOfScope);
        }
        let mut output = Output {
            max_items: limits.max_items,
            changes: Vec::new(),
            skipped: Vec::new(),
        };
        if state.pending_deletions.is_empty() && state.remaining.is_empty() {
            if let Some(drives) = self.inventory(&mut state, deadline).await? {
                state.drives.retain(|id, drive| {
                    if drives.contains(id) {
                        return true;
                    }
                    for (file_id, item) in &drive.files {
                        if item.published.is_some() {
                            state.pending_deletions.push_back(format!("{id}:{file_id}"));
                        }
                    }
                    false
                });
                for drive in &drives {
                    state.drives.entry(drive.clone()).or_default();
                }
                state.remaining.extend(drives);
            }
        }
        if state.pending_deletions.is_empty() {
            if let Some(drive) = state.remaining.front() {
                if !valid_component(drive) {
                    return Err(DocError::OutOfScope);
                }
                let drive_state = state.drives.get_mut(drive).ok_or(DocError::Invalid)?;
                let terminal = self
                    .apply_delta(
                        drive,
                        drive_state,
                        &mut state.pending_deletions,
                        &mut output,
                        defer_at,
                        deadline,
                    )
                    .await?;
                if terminal {
                    state.remaining.pop_front();
                }
            }
        }
        while !output.full() {
            let Some(id) = state.pending_deletions.pop_front() else {
                break;
            };
            output.changes.push(DocChange::Delete {
                id,
                scope: self.scope_id.clone(),
            });
        }
        let more = state.inventory.is_some()
            || !state.pending_deletions.is_empty()
            || !state.remaining.is_empty();
        let next_cursor = serde_json::to_string(&state).map_err(|_| DocError::Invalid)?;
        if next_cursor.len() > CURSOR_MAX_BYTES {
            return Err(DocError::TooLarge);
        }
        let page = ChangePage {
            changes: output.changes,
            skipped: output.skipped,
            next_cursor: Some(Cursor::new(next_cursor)),
            more,
        };
        page.validate(cursor, limits.max_items)?;
        Ok(page)
    }

    async fn inventory(
        &self,
        state: &mut State,
        deadline: Instant,
    ) -> Result<Option<BTreeSet<String>>> {
        let site_id = match &self.scope {
            Scope::Drive { drive_id, .. } => return Ok(Some(BTreeSet::from([drive_id.clone()]))),
            Scope::Site { site_id } => site_id,
        };
        let route = self.route(&["sites", site_id, "drives"])?;
        let mut inventory = state.inventory.take().unwrap_or_default();
        let url = match inventory.next.take() {
            Some(link) => self.continuation(&link, Continuation::SiteDrives(site_id))?,
            None => route.clone(),
        };
        inventory.visited.insert(url.to_string());
        let page = self.read_libraries(site_id, url, deadline).await?;
        inventory.ids.extend(page.ids);
        if let Some(next) = page.next {
            if inventory.visited.contains(next.as_str()) {
                return Err(DocError::Invalid);
            }
            inventory.next = Some(next.into());
            state.inventory = Some(inventory);
            return Ok(None);
        }
        Ok(Some(inventory.ids))
    }

    async fn delta(&self, drive: &str, route: &Url, url: Url, deadline: Instant) -> Result<Delta> {
        let response = self.http.get(url, deadline).await?;
        if response.status() == StatusCode::GONE {
            let restart = match response.headers().get(LOCATION) {
                Some(link) => self.continuation(
                    link.to_str().map_err(|_| DocError::Invalid)?,
                    Continuation::DriveDelta(drive),
                )?,
                None => route.clone(),
            };
            return Ok(Delta::Expired(restart));
        }
        Ok(Delta::Page(http::json(response).await?))
    }

    async fn apply_delta(
        &self,
        drive: &str,
        state: &mut DriveState,
        pending_deletions: &mut VecDeque<String>,
        output: &mut Output,
        defer_at: Instant,
        deadline: Instant,
    ) -> Result<bool> {
        let resuming = state.work.is_some();
        let mut work = match state.work.take() {
            Some(work) => work,
            None => self.prepare_delta(drive, state, deadline).await?,
        };
        let mut folders = BTreeMap::new();
        for index in 0..output.max_items.min(ITEM_READS_PER_PAGE) {
            if output.full() || (index > 0 || !resuming) && Instant::now() >= defer_at {
                break;
            }
            let Some(id) = work.items.pop_front() else {
                break;
            };
            if !valid_component(&id) {
                return Err(DocError::OutOfScope);
            }
            if !self
                .refresh_item(drive, &id, state, &mut folders, output, deadline)
                .await?
            {
                work.items.push_front(id);
                break;
            }
        }
        if !work.items.is_empty() {
            state.work = Some(work);
            return Ok(false);
        }
        if work.terminal {
            let seen = state.seen.take();
            state.files.retain(|id, item| {
                let absent = if let Some(seen) = &seen {
                    !seen.contains(id)
                } else {
                    state.tombstones.contains(id)
                        || item
                            .ancestors
                            .iter()
                            .any(|ancestor| state.tombstones.contains(ancestor))
                };
                if absent && item.published.is_some() {
                    pending_deletions.push_back(format!("{drive}:{id}"));
                }
                !absent
            });
            state.tombstones.clear();
            state.visited.clear();
        }
        state.link = Some(work.next);
        Ok(work.terminal)
    }

    async fn prepare_delta(
        &self,
        drive: &str,
        state: &mut DriveState,
        deadline: Instant,
    ) -> Result<DriveWork> {
        let mut route = self.route(&["drives", drive, "root", "delta"])?;
        route
            .query_pairs_mut()
            .append_pair("$top", GRAPH_PAGE_SIZE)
            .append_pair("$select", "id,file,folder,root,deleted,remoteItem,package");
        let mut url = match &state.link {
            Some(link) => self.continuation(link, Continuation::DriveDelta(drive))?,
            None => route.clone(),
        };
        let page = match self.delta(drive, &route, url.clone(), deadline).await? {
            Delta::Page(page) => page,
            Delta::Expired(restart) => {
                state.seen = Some(BTreeSet::new());
                state.tombstones.clear();
                state.visited.clear();
                url = restart;
                match self.delta(drive, &route, url.clone(), deadline).await? {
                    Delta::Page(page) => page,
                    Delta::Expired(_) => return Err(DocError::Unavailable),
                }
            }
        };
        let (next, terminal) = match (page.next, page.delta) {
            (Some(link), None) => (link, false),
            (None, Some(link)) => (link, true),
            _ => return Err(DocError::Invalid),
        };
        let next_url = self.continuation(&next, Continuation::DriveDelta(drive))?;
        state.visited.insert(url.into());
        if !terminal && state.visited.contains(next_url.as_str()) {
            return Err(DocError::Invalid);
        }

        // Graph may repeat IDs. Its last occurrence in the page wins.
        let mut latest = BTreeMap::new();
        for item in page.value {
            if !valid_component(&item.id) {
                return Err(DocError::Invalid);
            }
            latest.insert(item.id.clone(), item);
        }
        let mut changed_folders = BTreeSet::new();
        let mut changed_files = BTreeSet::new();
        for (id, item) in latest {
            if item.deleted.is_some() {
                state.tombstones.insert(id.clone());
                if let Some(seen) = &mut state.seen {
                    // Keep the old document until its absence is confirmed by
                    // the terminal page of the replacement enumeration.
                    seen.remove(&id);
                }
            } else {
                state.tombstones.remove(&id);
                if item.folder.is_some() && item.remote_item.is_none() && item.package.is_none() {
                    // A folder rename or move can change descendants whose IDs
                    // Graph does not repeat. Snapshot pages enumerate them all.
                    if state.seen.is_none() && item.root.is_none() {
                        changed_folders.insert(id);
                    }
                } else if item.root.is_none() {
                    changed_files.insert(id);
                }
            }
        }
        if !changed_folders.is_empty() {
            changed_files.extend(
                state
                    .files
                    .iter()
                    .filter(|(id, item)| {
                        !state.tombstones.contains(*id)
                            && !item
                                .ancestors
                                .iter()
                                .any(|ancestor| state.tombstones.contains(ancestor))
                            && item
                                .ancestors
                                .iter()
                                .any(|ancestor| changed_folders.contains(ancestor))
                    })
                    .map(|(id, _)| id.clone()),
            );
        }
        Ok(DriveWork {
            next,
            terminal,
            items: changed_files.into_iter().collect(),
        })
    }

    async fn refresh_item(
        &self,
        drive: &str,
        id: &str,
        state: &mut DriveState,
        folders: &mut BTreeMap<String, Folder>,
        output: &mut Output,
        deadline: Instant,
    ) -> Result<bool> {
        // A GET may see a later update than delta. A 404 alone is insufficient
        // to distinguish deletion, lost permission and a visibility race.
        let metadata = self
            .metadata(drive, id, deadline)
            .await?
            .ok_or(DocError::Unavailable)?;
        let location = self.locate(drive, &metadata, folders, deadline).await?;
        if let Some(seen) = &mut state.seen {
            seen.insert(id.to_owned());
        }
        let item_id = format!("{drive}:{id}");
        let mut skip = None;
        let current = match location.path {
            None => None,
            Some(path) => match document_fields(&metadata, path) {
                Ok((path, version, media_type)) => Some(DocumentRef {
                    id: item_id.clone(),
                    scope: self.scope_id.clone(),
                    path,
                    version,
                    size: metadata.size,
                    media_type,
                    modified_at: metadata.last_modified_date_time.ok_or(DocError::Invalid)?,
                    read_principals: self.permissions(drive, id, deadline).await?,
                    export_media_type: None,
                }),
                Err(reason) => {
                    skip = Some(reason);
                    None
                }
            },
        };
        let tracked = state.files.entry(id.to_owned()).or_insert(Tracked {
            ancestors: Vec::new(),
            published: None,
        });
        tracked.ancestors = location.ancestors;
        if let Some(item) = current {
            return record(&mut tracked.published, item, output);
        }
        if tracked.published.take().is_some() {
            output.changes.push(DocChange::Delete {
                id: item_id.clone(),
                scope: self.scope_id.clone(),
            });
        }
        if let Some(reason) = skip {
            if output.full() {
                return Ok(false);
            }
            output.skipped.push(DocSkip {
                id: Some(item_id),
                reason: reason.into(),
            });
        }
        Ok(true)
    }
}

fn document_fields(
    metadata: &DriveItem,
    path: Result<LogicalPath>,
) -> std::result::Result<(LogicalPath, String, String), SkipReason> {
    let path = path.map_err(|_| SkipReason::Invalid)?;
    let media = metadata.media().map_err(|_| SkipReason::UnsupportedMedia)?;
    let version = metadata.version().map_err(|_| SkipReason::MissingVersion)?;
    Ok((path, version.to_owned(), media.to_owned()))
}

// A small page may split the changes for one file. Keep the old fields for
// unapplied changes and re-read that ID when the next page starts.
fn record(
    published: &mut Option<Published>,
    item: DocumentRef,
    output: &mut Output,
) -> Result<bool> {
    let current = Published::from_item(&item)?;
    let Some(previous) = published else {
        *published = Some(current);
        output.changes.push(DocChange::Upsert { item });
        return Ok(true);
    };
    if previous.acl_hash != current.acl_hash {
        previous.acl_hash = current.acl_hash;
        output
            .changes
            .push(DocChange::AccessChanged { item: item.clone() });
    }
    if previous.path != current.path {
        if output.full() {
            return Ok(false);
        }
        let old_path = std::mem::replace(&mut previous.path, current.path);
        output.changes.push(DocChange::Moved {
            item: item.clone(),
            old_path,
        });
    }
    if previous.version != current.version || previous.metadata_hash != current.metadata_hash {
        if output.full() {
            return Ok(false);
        }
        previous.version = current.version;
        previous.metadata_hash = current.metadata_hash;
        output.changes.push(DocChange::Upsert { item });
    }
    Ok(true)
}
