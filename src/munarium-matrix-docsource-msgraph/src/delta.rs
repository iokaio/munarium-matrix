// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use munarium_matrix_docsource::{
    ChangePage, Cursor, DocChange, DocError, DocLimits, DocSkip, DocumentRef, LogicalPath, Result,
};
use reqwest::{header::LOCATION, StatusCode, Url};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::{
    http,
    model::{Collection, DriveItem},
    valid_component, Folder, GraphSource, Scope,
};

const CURSOR_VERSION: u8 = 1;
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
    pending: VecDeque<Event>,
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
    published: Option<DocumentRef>,
}

#[derive(Serialize, Deserialize)]
enum Event {
    Change(DocChange),
    Skip { id: String, reason: SkipReason },
}

#[derive(Serialize, Deserialize)]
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
            Some(cursor) => serde_json::from_str(cursor.as_str()).map_err(|_| DocError::Invalid)?,
            None => State {
                version: CURSOR_VERSION,
                binding: self.cursor_binding.clone(),
                drives: BTreeMap::new(),
                inventory: None,
                remaining: VecDeque::new(),
                pending: VecDeque::new(),
            },
        };
        if state.version != CURSOR_VERSION || state.binding != self.cursor_binding {
            return Err(DocError::OutOfScope);
        }
        if state.pending.is_empty() && state.remaining.is_empty() {
            if let Some(drives) = self.inventory(&mut state, deadline).await? {
                state.drives.retain(|id, drive| {
                    if drives.contains(id) {
                        return true;
                    }
                    for item in std::mem::take(&mut drive.files).into_values() {
                        state.pending.extend(item.published.map(deleted));
                    }
                    false
                });
                for drive in &drives {
                    state.drives.entry(drive.clone()).or_default();
                }
                state.remaining.extend(drives);
            }
        }
        if state.pending.is_empty() {
            if let Some(drive) = state.remaining.front() {
                if !valid_component(drive) {
                    return Err(DocError::OutOfScope);
                }
                let drive_state = state.drives.get_mut(drive).ok_or(DocError::Invalid)?;
                let terminal = self
                    .apply_delta(
                        drive,
                        drive_state,
                        &mut state.pending,
                        limits.max_items,
                        defer_at,
                        deadline,
                    )
                    .await?;
                if terminal {
                    state.remaining.pop_front();
                }
            }
        }
        let mut changes = Vec::new();
        let mut skipped = Vec::new();
        for event in state
            .pending
            .drain(..limits.max_items.min(state.pending.len()))
        {
            match event {
                Event::Change(change) => changes.push(change),
                Event::Skip { id, reason } => skipped.push(DocSkip {
                    id: Some(id),
                    reason: reason.into(),
                }),
            }
        }
        let more =
            state.inventory.is_some() || !state.pending.is_empty() || !state.remaining.is_empty();
        let next_cursor = serde_json::to_string(&state).map_err(|_| DocError::Invalid)?;
        let page = ChangePage {
            changes,
            skipped,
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
            Some(link) => self.continuation(&link, &route, false)?,
            None => route.clone(),
        };
        inventory.visited.insert(url.to_string());
        let page = self.read_libraries(&route, url, deadline).await?;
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

    async fn delta(&self, route: &Url, url: Url, deadline: Instant) -> Result<Delta> {
        let response = self.http.get(url, deadline).await?;
        if response.status() == StatusCode::GONE {
            let restart = match response.headers().get(LOCATION) {
                Some(link) => {
                    self.continuation(link.to_str().map_err(|_| DocError::Invalid)?, route, true)?
                }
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
        events: &mut VecDeque<Event>,
        max_items: usize,
        defer_at: Instant,
        deadline: Instant,
    ) -> Result<bool> {
        let resuming = state.work.is_some();
        let mut work = match state.work.take() {
            Some(work) => work,
            None => self.prepare_delta(drive, state, deadline).await?,
        };
        let mut folders = BTreeMap::new();
        for index in 0..max_items.min(ITEM_READS_PER_PAGE) {
            if events.len() >= max_items || (index > 0 || !resuming) && Instant::now() >= defer_at {
                break;
            }
            let Some(id) = work.items.pop_front() else {
                break;
            };
            if !valid_component(&id) {
                return Err(DocError::OutOfScope);
            }
            self.refresh_item(drive, &id, state, &mut folders, events, deadline)
                .await?;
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
                if absent {
                    events.extend(item.published.take().map(deleted));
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
            Some(link) => self.continuation(link, &route, true)?,
            None => route.clone(),
        };
        let page = match self.delta(&route, url.clone(), deadline).await? {
            Delta::Page(page) => page,
            Delta::Expired(restart) => {
                state.seen = Some(BTreeSet::new());
                state.tombstones.clear();
                state.visited.clear();
                url = restart;
                match self.delta(&route, url.clone(), deadline).await? {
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
        let next = self.continuation(&next, &route, true)?;
        state.visited.insert(url.into());
        if !terminal && state.visited.contains(next.as_str()) {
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
            next: next.into(),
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
        events: &mut VecDeque<Event>,
        deadline: Instant,
    ) -> Result<()> {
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
        let published = match location.path {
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
                    events.push_back(Event::Skip {
                        id: item_id,
                        reason,
                    });
                    None
                }
            },
        };
        let previous = state.files.insert(
            id.to_owned(),
            Tracked {
                ancestors: location.ancestors,
                published: published.clone(),
            },
        );
        record(previous.and_then(|old| old.published), published, events);
        Ok(())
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

fn deleted(item: DocumentRef) -> Event {
    Event::Change(DocChange::Delete {
        id: item.id,
        scope: item.scope,
    })
}

fn record(
    previous: Option<DocumentRef>,
    current: Option<DocumentRef>,
    events: &mut VecDeque<Event>,
) {
    let Some(item) = current else {
        events.extend(previous.map(deleted));
        return;
    };
    let Some(previous) = previous else {
        events.push_back(Event::Change(DocChange::Upsert { item }));
        return;
    };
    if previous.read_principals != item.read_principals {
        events.push_back(Event::Change(DocChange::AccessChanged {
            item: item.clone(),
        }));
    }
    if previous.path != item.path {
        events.push_back(Event::Change(DocChange::Moved {
            item: item.clone(),
            old_path: previous.path,
        }));
    }
    if previous.version != item.version
        || previous.media_type != item.media_type
        || previous.size != item.size
        || previous.modified_at != item.modified_at
    {
        events.push_back(Event::Change(DocChange::Upsert { item }));
    }
}
