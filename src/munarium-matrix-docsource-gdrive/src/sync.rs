// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, VecDeque};

use munarium_matrix_docsource::{
    ChangePage, Cursor, DocChange, DocError, DocSkip, DocumentRef, Result,
};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::{
    http::{json, Failure, META_LIMIT},
    model::{check_id, FeedPage, File, FilePage, StartPage, FILE_FIELDS, FOLDER},
    segment, GoogleDrive, ScopePath,
};

const CURSOR_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
struct Position {
    format: u8,
    scope: String,
    feed: String,
    feed_has_more: bool,
    phase: Phase,
    items: BTreeMap<String, Known>,
    pending: VecDeque<DocChange>,
}

#[derive(Deserialize, Serialize)]
enum Phase {
    Scan(VecDeque<Folder>),
    Audit { after: Option<String> },
    Feed,
}

#[derive(Deserialize, Serialize)]
struct Folder {
    id: String,
    page: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Known {
    seen: bool,
    item: DocumentRef,
}

impl Position {
    fn begin_scan(&mut self, root: &str) {
        self.items.values_mut().for_each(|known| known.seen = false);
        self.phase = Phase::Scan(VecDeque::from([Folder {
            id: root.to_owned(),
            page: None,
        }]));
    }

    fn delete(&mut self, id: &str, page: &mut ChangePage) -> bool {
        if self.items.remove(id).is_some() {
            page.changes.push(DocChange::Delete {
                id: id.to_owned(),
                scope: self.scope.clone(),
            });
            return true;
        }
        false
    }

    fn observe(&mut self, item: DocumentRef, page: &mut ChangePage) {
        if let Some(old) = self.items.get(&item.id).map(|known| &known.item) {
            let access_removed = old
                .read_principals
                .iter()
                .any(|principal| !item.read_principals.contains(principal));
            if access_removed {
                page.changes
                    .push(DocChange::AccessChanged { item: item.clone() });
            }
            if old.path != item.path {
                page.changes.push(DocChange::Moved {
                    item: item.clone(),
                    old_path: old.path.clone(),
                });
            }
            if old.version != item.version
                || old.media_type != item.media_type
                || old.export_media_type != item.export_media_type
                || (old.path == item.path && !access_removed && old != &item)
            {
                page.changes.push(DocChange::Upsert { item: item.clone() });
            }
        } else {
            page.changes.push(DocChange::Upsert { item: item.clone() });
        }
        self.items
            .insert(item.id.clone(), Known { seen: true, item });
    }
}

impl GoogleDrive {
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
                if position.format != 1 {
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
                    .start_page_token;
                if token.is_empty() {
                    return Err(DocError::Invalid);
                }
                let mut position = Position {
                    format: 1,
                    scope: self.scope.clone(),
                    feed: token,
                    feed_has_more: false,
                    phase: Phase::Feed,
                    items: BTreeMap::new(),
                    pending: VecDeque::new(),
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
        if !position.pending.is_empty() {
            let _ = self.authorization(deadline, None).await?;
            let count = count.min(position.pending.len());
            page.changes.extend(position.pending.drain(..count));
            page.more = !position.pending.is_empty()
                || !matches!(position.phase, Phase::Feed)
                || position.feed_has_more;
            return finish(position, page, previous, max_items);
        }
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
            Phase::Audit { after } => {
                self.audit(after.as_deref(), &mut position, &mut page, count, deadline)
                    .await?
            }
            Phase::Feed => self.feed(&mut position, &mut page, count, deadline).await?,
        }
        let budget = max_items.saturating_sub(page.skipped.len());
        if page.changes.len() > budget {
            position.pending.extend(page.changes.drain(budget..));
            page.more = true;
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
            for file in page.files {
                if file.parents != [folder.id.as_str()]
                    || !self.config.root.contains(&file)
                    || file.trashed
                {
                    return Err(DocError::Invalid);
                }
                check_id(&file.id)?;
                if file.mime_type == FOLDER {
                    if file.id == folder.id || file.id == self.config.root.id() {
                        return Err(DocError::Invalid);
                    }
                    if segment(&file.name).is_ok() {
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
                    self.observe(&file, position, result, deadline).await?;
                }
            }
            if let Some(next) = page.next_page_token {
                if next.is_empty() || Some(&next) == folder.page.as_ref() {
                    return Err(DocError::Invalid);
                }
                folder.page = Some(next);
                folders.push_front(folder);
            }
        } else if root && position.items.is_empty() {
            return Err(DocError::OutOfScope);
        }
        // A folder can leave the source while its snapshot is in flight.
        // Audit every missing document before inferring a deletion.
        if !folders.is_empty() {
            position.phase = Phase::Scan(folders);
            result.more = true;
        } else if position.items.values().any(|known| !known.seen) {
            position.phase = Phase::Audit { after: None };
            result.more = true;
        } else {
            result.more = position.feed_has_more;
        }
        Ok(())
    }

    async fn audit(
        &self,
        after: Option<&str>,
        position: &mut Position,
        result: &mut ChangePage,
        count: usize,
        deadline: Instant,
    ) -> Result<()> {
        use std::ops::Bound::{Excluded, Unbounded};
        let mut remaining = position
            .items
            .range::<str, _>((after.map_or(Unbounded, Excluded), Unbounded))
            .filter(|(_, known)| !known.seen)
            .map(|(id, _)| id.clone());
        let ids: Vec<_> = remaining.by_ref().take(count).collect();
        let more = remaining.next().is_some();
        for id in &ids {
            match self.file(id, deadline).await {
                Ok(file) => self.observe(&file, position, result, deadline).await?,
                Err(Failure::Missing) => {
                    position.delete(id, result);
                }
                Err(error) => return Err(error.into()),
            }
        }
        if more {
            position.phase = Phase::Audit {
                after: ids.into_iter().last(),
            };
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
        let (next, more) = match (page.next_page_token, page.new_start_page_token) {
            (Some(next), None) if next != position.feed => (next, true),
            (None, Some(next)) => (next, false),
            _ => return Err(DocError::Invalid),
        };
        if next.is_empty() {
            return Err(DocError::Invalid);
        }
        let mut rescan = false;
        for change in page.changes {
            match change.change_type.as_str() {
                "drive"
                    if change.drive_id.as_deref() == self.config.root.drive_id()
                        && change.drive_id.is_some() =>
                {
                    rescan = true;
                }
                "drive" => {}
                "file" => {
                    let id = change.file_id.ok_or(DocError::Invalid)?;
                    check_id(&id)?;
                    if change.removed {
                        if !position.delete(&id, result) {
                            rescan |= !position.items.is_empty() || id == self.config.root.id();
                        }
                        continue;
                    }
                    let file = change.file.ok_or(DocError::Invalid)?;
                    if file.id != id {
                        return Err(DocError::Invalid);
                    }
                    if file.mime_type == FOLDER {
                        // Moves and permission changes can affect descendants even
                        // when Drive emits an entry only for the folder.
                        rescan |= position.items.contains_key(&id)
                            || id == self.config.root.id()
                            || self.config.root.contains(&file);
                        position.delete(&id, result);
                    } else {
                        self.observe(&file, position, result, deadline).await?;
                    }
                }
                _ => return Err(DocError::Invalid),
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
        position: &mut Position,
        page: &mut ChangePage,
        deadline: Instant,
    ) -> Result<()> {
        let item = match self.path(file, deadline).await? {
            ScopePath::Present(path) => self.make_ref(file, path),
            ScopePath::Absent => {
                position.delete(&file.id, page);
                return Ok(());
            }
            ScopePath::Unrepresentable => Err(DocError::Invalid),
        };
        match item {
            Ok(mut item) => {
                item.read_principals = self.principals(&file.id, deadline).await?;
                position.observe(item, page);
            }
            Err(
                reason
                @ (DocError::Invalid | DocError::UnsupportedMedia | DocError::VersionChanged),
            ) => {
                if !position.delete(&file.id, page) {
                    page.skipped.push(DocSkip {
                        id: Some(file.id.clone()),
                        reason,
                    });
                }
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }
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
