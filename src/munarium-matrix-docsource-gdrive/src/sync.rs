// SPDX-License-Identifier: Apache-2.0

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
const CURSOR_FORMAT: u8 = 3;
const MAX_SCAN_DEPTH: u8 = 32;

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
    Scan {
        stack: Vec<Folder>,
        page_size: usize,
    },
    Feed,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Folder {
    id: String,
    page: Option<String>,
    depth: u8,
    offset: usize,
    after_id: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Observation {
    Enumeration,
    Feed,
}

impl Position {
    fn begin_scan(&mut self, root: &str, page_size: usize) {
        self.phase = Phase::Scan {
            stack: vec![Folder::new(root.to_owned(), 1)],
            page_size,
        };
    }
}

impl Folder {
    fn new(id: String, depth: u8) -> Self {
        Self {
            id,
            page: None,
            depth,
            offset: 0,
            after_id: None,
        }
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

    async fn start_token(&self, deadline: Instant) -> Result<String> {
        let mut query = vec![("supportsAllDrives", "true")];
        self.add_drive(&mut query);
        let response = self
            .get(&["changes", "startPageToken"], &query, deadline)
            .await?;
        json::<StartPage>(response, META_LIMIT)
            .await?
            .start_page_token
            .filter(|token| !token.is_empty())
            .ok_or(DocError::Invalid)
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
        let count = max_items.min(100);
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
                let mut position = Position {
                    format: CURSOR_FORMAT,
                    scope: self.scope.clone(),
                    feed: self.start_token(deadline).await?,
                    feed_has_more: false,
                    phase: Phase::Feed,
                };
                position.begin_scan(self.config.root.id(), count);
                position
            }
        };
        let mut page = ChangePage {
            changes: Vec::new(),
            skipped: Vec::new(),
            next_cursor: None,
            more: false,
        };
        let phase = std::mem::replace(&mut position.phase, Phase::Feed);
        match phase {
            Phase::Scan {
                mut stack,
                page_size,
            } => {
                if stack.is_empty()
                    || stack.len() > usize::from(MAX_SCAN_DEPTH)
                    || !(1..=100).contains(&page_size)
                {
                    return Err(DocError::Invalid);
                }
                // A folder-only page can lead straight to a document page.
                // Bound the work even when the tree contains no documents.
                for _ in 0..16 {
                    self.scan(&mut stack, &mut page, page_size, count, deadline)
                        .await?;
                    if !page.changes.is_empty() || !page.skipped.is_empty() || stack.is_empty() {
                        break;
                    }
                }
                // Enumeration is separate from the feed so the worker can
                // reconcile absence once it can track a full pass.
                page.more = !stack.is_empty() || position.feed_has_more;
                if !stack.is_empty() {
                    position.phase = Phase::Scan { stack, page_size };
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
        stack: &mut Vec<Folder>,
        result: &mut ChangePage,
        page_size: usize,
        count: usize,
        deadline: Instant,
    ) -> Result<()> {
        let mut folder = stack.pop().ok_or(DocError::Invalid)?;
        let root = folder.id == self.config.root.id();
        check_id(&folder.id)?;
        if !(1..=MAX_SCAN_DEPTH).contains(&folder.depth) || folder.offset > page_size {
            return Err(DocError::Invalid);
        }
        let verified = if root {
            let file = self
                .root_file(deadline)
                .await?
                .ok_or(DocError::OutOfScope)?;
            if file.listing_denied() {
                result.skipped.push(DocSkip {
                    id: Some(folder.id),
                    reason: DocError::Denied,
                });
                return Ok(());
            }
            Ok(true)
        } else {
            match self.file(&folder.id, deadline).await {
                Ok(file) if file.mime_type == FOLDER => match self.path(&file, deadline).await? {
                    ScopePath::Present(_) if !file.listing_denied() => Ok(true),
                    ScopePath::Present(_) => {
                        result.skipped.push(DocSkip {
                            id: Some(folder.id.clone()),
                            reason: DocError::Denied,
                        });
                        Ok(false)
                    }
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
            let size = page_size.to_string();
            let fields = format!("nextPageToken,incompleteSearch,files({FILE_FIELDS})");
            let parent = folder.id.replace('\\', "\\\\").replace('\'', "\\'");
            let filter = format!("'{parent}' in parents and trashed = false");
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
            if page.files.len() > page_size {
                return Err(DocError::Invalid);
            }
            let length = page.files.len();
            let offset = match &folder.after_id {
                Some(id) => page
                    .files
                    .iter()
                    .position(|row| row.get("id").and_then(serde_json::Value::as_str) == Some(id))
                    .map_or(0, |index| index + 1),
                None => {
                    if folder.offset <= length {
                        folder.offset
                    } else {
                        0
                    }
                }
            };
            folder.offset = offset;
            let mut child = None;
            for (index, row) in page.files.into_iter().enumerate().skip(offset) {
                if result.changes.len() + result.skipped.len() == count {
                    break;
                }
                folder.offset = index + 1;
                folder.after_id = row
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .filter(|id| check_id(id).is_ok())
                    .map(str::to_owned);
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
                    if file.id == folder.id
                        || stack.iter().any(|frame| frame.id == file.id)
                        || file.id == self.config.root.id()
                        || segment(&file.name).is_err()
                    {
                        result.skipped.push(DocSkip {
                            id: Some(file.id),
                            reason: DocError::Invalid,
                        });
                    } else if file.listing_denied() {
                        result.skipped.push(DocSkip {
                            id: Some(file.id),
                            reason: DocError::Denied,
                        });
                    } else if folder.depth == MAX_SCAN_DEPTH {
                        result.skipped.push(DocSkip {
                            id: Some(file.id),
                            reason: DocError::TooLarge,
                        });
                    } else {
                        child = Some(Folder::new(file.id, folder.depth + 1));
                        break;
                    }
                } else {
                    self.observe(&file, Observation::Enumeration, result, deadline)
                        .await?;
                }
            }
            if folder.offset < length {
                stack.push(folder);
            } else if let Some(next) = page.next_page_token.filter(|token| !token.is_empty()) {
                if Some(&next) == folder.page.as_ref() {
                    return Err(DocError::Invalid);
                }
                folder.page = Some(next);
                folder.offset = 0;
                folder.after_id = None;
                stack.push(folder);
            }
            if let Some(child) = child {
                stack.push(child);
            }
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
        let response = match self.get(&["changes"], &query, deadline).await {
            Ok(response) => response,
            Err(Failure::Missing | Failure::Gone) => {
                position.feed = self.start_token(deadline).await?;
                position.feed_has_more = false;
                position.begin_scan(self.config.root.id(), count);
                result.more = true;
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };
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
                    if change.removed {
                        result.skipped.push(DocSkip {
                            id: change.drive_id,
                            reason: DocError::Denied,
                        });
                    } else {
                        rescan = true;
                    }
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
                    let file = change.file.filter(|file| file.id == id);
                    if change.removed {
                        let known = self.known_item(&id).await?.is_some();
                        if known {
                            result.changes.push(self.delete(&id));
                        }
                        if id == self.config.root.id() {
                            rescan = true;
                        } else if let Some(folder) = file.filter(|file| file.mime_type == FOLDER) {
                            rescan |= self.folder_in_scope(folder, deadline).await?;
                        }
                        continue;
                    }
                    let Some(file) = file else {
                        result.skipped.push(DocSkip {
                            id: Some(id),
                            reason: DocError::Invalid,
                        });
                        continue;
                    };
                    if file.mime_type == FOLDER {
                        // Moves and permission changes can affect descendants even
                        // when Drive emits an entry only for the folder.
                        let known = self.known_item(&id).await?.is_some();
                        if known {
                            result.changes.push(self.delete(&id));
                        }
                        rescan |= known || self.folder_in_scope(file, deadline).await?;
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
            position.begin_scan(self.config.root.id(), count);
        }
        result.more = more || rescan;
        Ok(())
    }

    async fn folder_in_scope(&self, mut folder: File, deadline: Instant) -> Result<bool> {
        if folder.id == self.config.root.id() {
            return Ok(true);
        }
        // A trashed folder can still carry its former parent in the feed.
        folder.trashed = false;
        Ok(matches!(
            self.path(&folder, deadline).await?,
            ScopePath::Present(_)
        ))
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
                match self.principals(&file.id, deadline).await {
                    Ok(principals) => item.read_principals = principals,
                    Err(DocError::Denied) => {
                        page.skipped.push(DocSkip {
                            id: Some(file.id.clone()),
                            reason: DocError::Denied,
                        });
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                }
                let previous = self.known_item(&file.id).await?;
                page.changes
                    .extend(compare_item(previous.as_ref(), item, observation));
            }
            Err(
                reason @ (DocError::Invalid
                | DocError::UnsupportedMedia
                | DocError::VersionChanged
                | DocError::TooLarge),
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
