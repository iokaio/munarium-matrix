// SPDX-License-Identifier: Apache-2.0

use std::collections::VecDeque;

use munarium_matrix_docsource::{
    ChangePage, Cursor, DocChange, DocError, DocSkip, DocumentRef, Result,
};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::{
    http::{json, Failure, META_LIMIT},
    model::{
        check_id, decode_row, Change, FeedPage, File, FilePage, StartPage, FILE_FIELDS, FOLDER,
    },
    segment, GoogleDrive, ScopePath,
};

const CURSOR_LIMIT: usize = 64 * 1024;
const CURSOR_FORMAT: u8 = 2;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Position {
    format: u8,
    scope: String,
    feed: String,
    feed_has_more: bool,
    phase: Phase,
}

#[derive(Deserialize, Serialize)]
enum Phase {
    Scan(VecDeque<Folder>),
    Feed,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Folder {
    id: String,
    page: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Observation {
    Enumeration,
    Feed,
}

impl Position {
    fn begin_scan(&mut self, root: &str) {
        self.phase = Phase::Scan(VecDeque::from([Folder {
            id: root.to_owned(),
            page: None,
        }]));
    }
}

impl GoogleDrive {
    async fn known_item(&self, id: &str) -> Result<Option<DocumentRef>> {
        let Some(lookup) = &self.known_items else {
            return Ok(None);
        };
        let item = lookup.get(&self.scope, id).await?;
        if item
            .as_ref()
            .is_some_and(|item| item.scope != self.scope || item.id != id)
        {
            return Err(DocError::OutOfScope);
        }
        Ok(item)
    }

    fn delete(&self, id: &str) -> DocChange {
        DocChange::Delete {
            id: id.to_owned(),
            scope: self.scope.clone(),
        }
    }

    pub(crate) async fn advance(
        &self,
        previous: Option<&Cursor>,
        max_items: usize,
        deadline: Instant,
    ) -> Result<ChangePage> {
        if max_items == 0 {
            return Err(DocError::Invalid);
        }
        let mut position = match previous {
            Some(cursor) => {
                if cursor.as_str().len() > CURSOR_LIMIT {
                    return Err(DocError::TooLarge);
                }
                let position: Position =
                    serde_json::from_str(cursor.as_str()).map_err(|_| DocError::Invalid)?;
                if position.format != CURSOR_FORMAT {
                    return Err(DocError::Invalid);
                }
                if position.scope != self.scope {
                    return Err(DocError::OutOfScope);
                }
                position
            }
            None => {
                let mut query = vec![("supportsAllDrives", "true")];
                self.add_drive(&mut query);
                let response = self
                    .get(&["changes", "startPageToken"], &query, deadline)
                    .await?;
                let token = json::<StartPage>(response, META_LIMIT)
                    .await?
                    .start_page_token
                    .filter(|token| !token.is_empty())
                    .ok_or(DocError::Invalid)?;
                let mut position = Position {
                    format: CURSOR_FORMAT,
                    scope: self.scope.clone(),
                    feed: token,
                    feed_has_more: false,
                    phase: Phase::Feed,
                };
                position.begin_scan(self.config.root.id());
                position
            }
        };
        let mut page = ChangePage {
            changes: Vec::new(),
            skipped: Vec::new(),
            next_cursor: None,
            more: false,
        };
        let count = max_items.min(100);
        let phase = std::mem::replace(&mut position.phase, Phase::Feed);
        match phase {
            Phase::Scan(mut folders) => {
                // A folder-only page can lead straight to a document page.
                // Bound the work even when the tree contains no documents.
                for pass in 0..16 {
                    self.scan(folders, &mut position, &mut page, count, deadline)
                        .await?;
                    if !page.changes.is_empty() || !page.skipped.is_empty() || pass == 15 {
                        break;
                    }
                    match std::mem::replace(&mut position.phase, Phase::Feed) {
                        Phase::Scan(next) => folders = next,
                        other => {
                            position.phase = other;
                            break;
                        }
                    }
                }
            }
            Phase::Feed => self.feed(&mut position, &mut page, count, deadline).await?,
        }
        finish(position, page, previous, max_items)
    }

    fn add_drive<'a>(&'a self, query: &mut Vec<(&'a str, &'a str)>) {
        if let Some(drive) = self.config.root.drive_id() {
            query.push(("driveId", drive));
        }
    }

    async fn scan(
        &self,
        mut folders: VecDeque<Folder>,
        position: &mut Position,
        result: &mut ChangePage,
        count: usize,
        deadline: Instant,
    ) -> Result<()> {
        result.more = false;
        let mut folder = folders.pop_front().ok_or(DocError::Invalid)?;
        let root = folder.id == self.config.root.id();
        check_id(&folder.id)?;
        let verified = if root {
            self.root_visible(deadline).await
        } else {
            match self.file(&folder.id, deadline).await {
                Ok(file) if file.mime_type == FOLDER => match self.path(&file, deadline).await? {
                    ScopePath::Present(_) => Ok(true),
                    ScopePath::Absent => Ok(false),
                    ScopePath::Unrepresentable => {
                        result.skipped.push(DocSkip {
                            id: Some(folder.id.clone()),
                            reason: DocError::Invalid,
                        });
                        Ok(false)
                    }
                },
                Ok(_) => Err(DocError::Invalid),
                Err(Failure::Missing) => Ok(false),
                Err(error) => Err(error.into()),
            }
        }?;
        if verified {
            let size = count.to_string();
            let fields = format!("nextPageToken,incompleteSearch,files({FILE_FIELDS})");
            let filter = format!("'{}' in parents and trashed = false", folder.id);
            let shared = self.config.root.drive_id().is_some();
            let mut query = vec![
                ("q", filter.as_str()),
                ("fields", fields.as_str()),
                ("pageSize", size.as_str()),
                ("spaces", "drive"),
                ("supportsAllDrives", "true"),
                (
                    "includeItemsFromAllDrives",
                    if shared { "true" } else { "false" },
                ),
                ("corpora", if shared { "drive" } else { "user" }),
            ];
            self.add_drive(&mut query);
            if let Some(cursor) = folder.page.as_deref() {
                query.push(("pageToken", cursor));
            }
            let response = self.get(&["files"], &query, deadline).await?;
            let page: FilePage = json(response, META_LIMIT).await?;
            if page.incomplete_search {
                return Err(DocError::Unavailable);
            }
            if page.files.len() > count {
                return Err(DocError::Invalid);
            }
            for row in page.files {
                let file = match decode_row::<File>(row, "id") {
                    Ok(file) => file,
                    Err(skip) => {
                        result.skipped.push(skip);
                        continue;
                    }
                };
                if check_id(&file.id).is_err() {
                    result.skipped.push(DocSkip {
                        id: None,
                        reason: DocError::Invalid,
                    });
                    continue;
                }
                if file.parents.as_deref() != Some(std::slice::from_ref(&folder.id))
                    || !self.config.root.contains(&file)
                    || file.trashed
                {
                    result.skipped.push(DocSkip {
                        id: None,
                        reason: DocError::OutOfScope,
                    });
                    continue;
                }
                if file.mime_type == FOLDER {
                    if file.id == folder.id || file.id == self.config.root.id() {
                        result.skipped.push(DocSkip {
                            id: Some(file.id),
                            reason: DocError::Invalid,
                        });
                    } else if segment(&file.name).is_ok() {
                        folders.push_back(Folder {
                            id: file.id,
                            page: None,
                        });
                    } else {
                        result.skipped.push(DocSkip {
                            id: Some(file.id),
                            reason: DocError::Invalid,
                        });
                    }
                } else {
                    self.observe(&file, Observation::Enumeration, result, deadline)
                        .await?;
                }
            }
            if let Some(next) = page.next_page_token.filter(|token| !token.is_empty()) {
                if Some(&next) == folder.page.as_ref() {
                    return Err(DocError::Invalid);
                }
                folder.page = Some(next);
                folders.push_front(folder);
            }
        } else if root {
            return Err(DocError::OutOfScope);
        }
        // Keep enumeration separate from the change feed. Absence from a
        // scan is for the worker to reconcile once it can track a full pass.
        if !folders.is_empty() {
            position.phase = Phase::Scan(folders);
            result.more = true;
        } else {
            result.more = position.feed_has_more;
        }
        Ok(())
    }

    async fn feed(
        &self,
        position: &mut Position,
        result: &mut ChangePage,
        count: usize,
        deadline: Instant,
    ) -> Result<()> {
        let size = count.to_string();
        let fields = format!("nextPageToken,newStartPageToken,changes(changeType,fileId,driveId,removed,file({FILE_FIELDS}))");
        let mut query = vec![
            ("pageToken", position.feed.as_str()),
            ("pageSize", size.as_str()),
            ("fields", fields.as_str()),
            ("includeRemoved", "true"),
            ("includeCorpusRemovals", "true"),
            ("spaces", "drive"),
            ("supportsAllDrives", "true"),
            (
                "includeItemsFromAllDrives",
                if self.config.root.drive_id().is_some() {
                    "true"
                } else {
                    "false"
                },
            ),
        ];
        self.add_drive(&mut query);
        let response = self.get(&["changes"], &query, deadline).await?;
        let page: FeedPage = json(response, META_LIMIT).await?;
        if page.changes.len() > count {
            return Err(DocError::Invalid);
        }
        let (next, more) = match (
            page.next_page_token.filter(|token| !token.is_empty()),
            page.new_start_page_token.filter(|token| !token.is_empty()),
        ) {
            (Some(next), None) if next != position.feed => (next, true),
            (None, Some(next)) => (next, false),
            _ => return Err(DocError::Invalid),
        };
        let mut rescan = false;
        for row in page.changes {
            let change = match decode_row::<Change>(row, "fileId") {
                Ok(change) => change,
                Err(skip) => {
                    result.skipped.push(skip);
                    continue;
                }
            };
            match change.change_type.as_str() {
                "drive"
                    if change.drive_id.as_deref() == self.config.root.drive_id()
                        && change.drive_id.is_some() =>
                {
                    rescan = true;
                }
                "drive" => {}
                "file" => {
                    let Some(id) = change.file_id.filter(|id| check_id(id).is_ok()) else {
                        result.skipped.push(DocSkip {
                            id: None,
                            reason: DocError::Invalid,
                        });
                        continue;
                    };
                    if change.removed {
                        if self.known_item(&id).await?.is_some() {
                            result.changes.push(self.delete(&id));
                        } else {
                            // Drive can omit the removed item's MIME type.
                            rescan = true;
                        }
                        continue;
                    }
                    let Some(file) = change.file.filter(|file| file.id == id) else {
                        result.skipped.push(DocSkip {
                            id: Some(id),
                            reason: DocError::Invalid,
                        });
                        continue;
                    };
                    if file.mime_type == FOLDER {
                        // Moves and permission changes can affect descendants even
                        // when Drive emits an entry only for the folder.
                        if self.known_item(&id).await?.is_some() {
                            result.changes.push(self.delete(&id));
                        }
                        // A folder can move out of the corpus along with all
                        // its descendants. The pass will recheck membership.
                        rescan = true;
                    } else {
                        self.observe(&file, Observation::Feed, result, deadline)
                            .await?;
                    }
                }
                _ => result.skipped.push(DocSkip {
                    id: change.file_id.filter(|id| check_id(id).is_ok()),
                    reason: DocError::Invalid,
                }),
            }
        }
        position.feed = next;
        position.feed_has_more = more;
        if rescan {
            position.begin_scan(self.config.root.id());
        }
        result.more = more || rescan;
        Ok(())
    }

    async fn observe(
        &self,
        file: &File,
        observation: Observation,
        page: &mut ChangePage,
        deadline: Instant,
    ) -> Result<()> {
        let item = match self.path(file, deadline).await? {
            ScopePath::Present(path) => self.make_ref(file, path),
            ScopePath::Absent => {
                if observation == Observation::Feed && self.known_item(&file.id).await?.is_some() {
                    page.changes.push(self.delete(&file.id));
                }
                return Ok(());
            }
            ScopePath::Unrepresentable => Err(DocError::Invalid),
        };
        match item {
            Ok(mut item) => {
                item.read_principals = self.principals(&file.id, deadline).await?;
                let previous = self.known_item(&file.id).await?;
                page.changes
                    .extend(compare_item(previous.as_ref(), item, observation));
            }
            Err(
                reason
                @ (DocError::Invalid | DocError::UnsupportedMedia | DocError::VersionChanged),
            ) => {
                page.skipped.push(DocSkip {
                    id: Some(file.id.clone()),
                    reason,
                });
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }
}

fn compare_item(
    old: Option<&DocumentRef>,
    item: DocumentRef,
    observation: Observation,
) -> Option<DocChange> {
    if let Some(old) = old {
        // Each event carries the complete replacement, even when its kind
        // prioritizes a revoked grant or a changed path.
        if old
            .read_principals
            .iter()
            .any(|principal| !item.read_principals.contains(principal))
        {
            return Some(DocChange::AccessChanged { item });
        }
        if old.path != item.path {
            return Some(DocChange::Moved {
                item,
                old_path: old.path.clone(),
            });
        }
        if observation == Observation::Feed && old == &item {
            return None;
        }
    }
    Some(DocChange::Upsert { item })
}

fn finish(
    position: Position,
    mut page: ChangePage,
    previous: Option<&Cursor>,
    max_items: usize,
) -> Result<ChangePage> {
    let encoded = serde_json::to_string(&position).map_err(|_| DocError::Invalid)?;
    if encoded.len() > CURSOR_LIMIT {
        return Err(DocError::TooLarge);
    }
    page.next_cursor = Some(Cursor::new(encoded));
    page.validate(previous, max_items)?;
    Ok(page)
}
