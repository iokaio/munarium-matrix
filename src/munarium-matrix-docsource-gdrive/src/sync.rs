// SPDX-License-Identifier: Apache-2.0

use munarium_matrix_docsource::{
    principal_digest, ChangePage, Cursor, DocChange, DocError, DocSkip, DocumentListing,
    DocumentRef, EnumerationPass, KnownDocument, KnownDocumentLookup, Result,
};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::{
    http::{json, Failure, META_LIMIT},
    model::{
        check_id, decode_row, Change, FeedPage, File, FilePage, StartPage, FILE_FIELDS, FOLDER,
    },
    segment, GoogleDrive, ScopePath,
};

const CURSOR_FORMAT: u8 = 4;
const MAX_SCAN_DEPTH: u8 = 32;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Position {
    format: u8,
    scope: String,
    feed: String,
    phase: Phase,
}

#[derive(Deserialize, Serialize)]
enum Phase {
    Scan {
        pass_id: String,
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

impl Position {
    fn begin_scan(&mut self, root: &str, page_size: usize) -> Result<()> {
        let mut pass_id = [0u8; 16];
        SystemRandom::new()
            .fill(&mut pass_id)
            .map_err(|_| DocError::Unavailable)?;
        self.phase = Phase::Scan {
            pass_id: hex::encode(pass_id),
            stack: vec![Folder::new(root.to_owned(), 1)],
            page_size,
        };
        Ok(())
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
        mut known: Option<&mut dyn KnownDocumentLookup>,
    ) -> Result<DocumentListing> {
        if max_items == 0 {
            return Err(DocError::Invalid);
        }
        let count = max_items.min(100);
        let mut position = match previous {
            Some(cursor) => {
                cursor.validate()?;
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
                    phase: Phase::Feed,
                };
                position.begin_scan(self.config.root.id(), count)?;
                position
            }
        };
        let mut result = DocumentListing::from(ChangePage {
            changes: Vec::new(),
            skipped: Vec::new(),
            next_cursor: None,
            more: false,
        });
        let phase = std::mem::replace(&mut position.phase, Phase::Feed);
        match phase {
            Phase::Scan {
                pass_id,
                mut stack,
                page_size,
            } => {
                if stack.is_empty()
                    || stack.len() > usize::from(MAX_SCAN_DEPTH)
                    || !(1..=100).contains(&page_size)
                {
                    return Err(DocError::Invalid);
                }
                if !(1..=256).contains(&pass_id.len()) {
                    return Err(DocError::Invalid);
                }
                if known.is_some() {
                    let first = matches!(stack.as_slice(), [root]
                        if root.id == self.config.root.id()
                            && root.depth == 1 && root.page.is_none() && root.offset == 0);
                    result.enumeration = Some(EnumerationPass {
                        id: pass_id.clone(),
                        scope: self.scope.clone(),
                        first,
                        complete: false,
                        seen: Vec::new(),
                    });
                }
                // A folder-only page can lead straight to a document page.
                // Bound the work even when the tree contains no documents.
                for _ in 0..16 {
                    self.scan(
                        &mut stack,
                        &mut result,
                        page_size,
                        count,
                        deadline,
                        &mut known,
                    )
                    .await?;
                    if observations(&result) > 0 || stack.is_empty() {
                        break;
                    }
                }
                result.page.more = !stack.is_empty();
                if result.page.more {
                    position.phase = Phase::Scan {
                        pass_id,
                        stack,
                        page_size,
                    };
                } else if let Some(pass) = &mut result.enumeration {
                    // The worker refuses denied coverage. Never offer a
                    // terminal pass that could infer absence from denial.
                    pass.complete = !result
                        .page
                        .skipped
                        .iter()
                        .any(|skip| skip.reason == DocError::Denied);
                }
            }
            Phase::Feed => {
                self.feed(&mut position, &mut result, count, deadline, &mut known)
                    .await?
            }
        }
        finish(position, result, previous, max_items)
    }

    fn add_drive<'a>(&'a self, query: &mut Vec<(&'a str, &'a str)>) {
        if let Some(drive) = self.config.root.drive_id() {
            query.push(("driveId", drive));
        }
    }

    async fn scan(
        &self,
        stack: &mut Vec<Folder>,
        result: &mut DocumentListing,
        page_size: usize,
        count: usize,
        deadline: Instant,
        known: &mut Option<&mut dyn KnownDocumentLookup>,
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
                result.page.skipped.push(DocSkip {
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
                        result.page.skipped.push(DocSkip {
                            id: Some(folder.id.clone()),
                            reason: DocError::Denied,
                        });
                        Ok(false)
                    }
                    ScopePath::Absent => Ok(false),
                    ScopePath::Unrepresentable if result.enumeration.is_some() => {
                        Err(DocError::Invalid)
                    }
                    ScopePath::Unrepresentable => {
                        result.page.skipped.push(DocSkip {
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
                if observations(result) >= count {
                    break;
                }
                folder.offset = index + 1;
                folder.after_id = row
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .filter(|id| check_id(id).is_ok())
                    .map(str::to_owned);
                let mime = row.get("mimeType").and_then(serde_json::Value::as_str);
                let could_be_folder = mime.is_none_or(|mime| mime == FOLDER);
                let file = match decode_row::<File>(row, "id") {
                    Ok(file) => file,
                    Err(skip) => {
                        if result.enumeration.is_some() && (skip.id.is_none() || could_be_folder) {
                            return Err(DocError::Invalid);
                        }
                        result.page.skipped.push(skip);
                        continue;
                    }
                };
                if check_id(&file.id).is_err() {
                    if result.enumeration.is_some() {
                        return Err(DocError::Invalid);
                    }
                    result.page.skipped.push(DocSkip {
                        id: None,
                        reason: DocError::Invalid,
                    });
                    continue;
                }
                if file.parents.as_deref() != Some(std::slice::from_ref(&folder.id))
                    || !self.config.root.contains(&file)
                    || file.trashed
                {
                    if result.enumeration.is_some() {
                        return Err(DocError::OutOfScope);
                    }
                    result.page.skipped.push(DocSkip {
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
                        if result.enumeration.is_some() {
                            return Err(DocError::Invalid);
                        }
                        result.page.skipped.push(DocSkip {
                            id: Some(file.id),
                            reason: DocError::Invalid,
                        });
                    } else if file.listing_denied() {
                        result.page.skipped.push(DocSkip {
                            id: Some(file.id),
                            reason: DocError::Denied,
                        });
                    } else if folder.depth == MAX_SCAN_DEPTH {
                        if result.enumeration.is_some() {
                            return Err(DocError::TooLarge);
                        }
                        result.page.skipped.push(DocSkip {
                            id: Some(file.id),
                            reason: DocError::TooLarge,
                        });
                    } else {
                        child = Some(Folder::new(file.id, folder.depth + 1));
                        break;
                    }
                } else {
                    if file.mime_type.is_empty() && result.enumeration.is_some() {
                        return Err(DocError::Invalid);
                    }
                    self.observe(&file, result, deadline, known).await?;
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
        result: &mut DocumentListing,
        count: usize,
        deadline: Instant,
        known: &mut Option<&mut dyn KnownDocumentLookup>,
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
                position.begin_scan(self.config.root.id(), count)?;
                result.page.more = true;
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
                    result.page.skipped.push(skip);
                    continue;
                }
            };
            match change.change_type.as_str() {
                "drive"
                    if change.drive_id.as_deref() == self.config.root.drive_id()
                        && change.drive_id.is_some() =>
                {
                    if change.removed {
                        result.page.skipped.push(DocSkip {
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
                        result.page.skipped.push(DocSkip {
                            id: None,
                            reason: DocError::Invalid,
                        });
                        continue;
                    };
                    let file = change.file.filter(|file| file.id == id);
                    if change.removed {
                        if lookup(known, &id).await?.is_some() {
                            result.page.changes.push(self.delete(&id));
                        }
                        if id == self.config.root.id() {
                            rescan = true;
                        } else if let Some(folder) = file.filter(|file| file.mime_type == FOLDER) {
                            rescan |= self.folder_in_scope(folder, deadline).await?;
                        }
                        continue;
                    }
                    let Some(file) = file else {
                        result.page.skipped.push(DocSkip {
                            id: Some(id),
                            reason: DocError::Invalid,
                        });
                        continue;
                    };
                    if file.mime_type == FOLDER {
                        // Moves and permission changes can affect descendants even
                        // when Drive emits an entry only for the folder.
                        let was_document = lookup(known, &id).await?.is_some();
                        if was_document {
                            result.page.changes.push(self.delete(&id));
                        }
                        rescan |= was_document || self.folder_in_scope(file, deadline).await?;
                    } else {
                        self.observe(&file, result, deadline, known).await?;
                    }
                }
                _ => result.page.skipped.push(DocSkip {
                    id: change.file_id.filter(|id| check_id(id).is_ok()),
                    reason: DocError::Invalid,
                }),
            }
        }
        position.feed = next;
        if rescan {
            position.begin_scan(self.config.root.id(), count)?;
        }
        result.page.more = more || rescan;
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
        result: &mut DocumentListing,
        deadline: Instant,
        known: &mut Option<&mut dyn KnownDocumentLookup>,
    ) -> Result<()> {
        let item = match self.path(file, deadline).await? {
            ScopePath::Present(path) => self.make_ref(file, path),
            ScopePath::Absent => {
                if result.enumeration.is_none() && lookup(known, &file.id).await?.is_some() {
                    result.page.changes.push(self.delete(&file.id));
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
                        result.page.skipped.push(DocSkip {
                            id: Some(file.id.clone()),
                            reason: DocError::Denied,
                        });
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                }
                let previous = lookup(known, &file.id).await?;
                compare_item(previous, item, result);
            }
            Err(
                reason @ (DocError::Invalid
                | DocError::UnsupportedMedia
                | DocError::VersionChanged
                | DocError::TooLarge),
            ) => {
                result.page.skipped.push(DocSkip {
                    id: Some(file.id.clone()),
                    reason,
                });
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }
}

async fn lookup(
    known: &mut Option<&mut dyn KnownDocumentLookup>,
    id: &str,
) -> Result<Option<KnownDocument>> {
    match known {
        Some(known) => known.lookup(id).await,
        None => Ok(None),
    }
}

fn compare_item(old: Option<KnownDocument>, item: DocumentRef, result: &mut DocumentListing) {
    let change = match old {
        Some(old) if old.path != item.path => DocChange::Moved {
            item,
            old_path: old.path,
        },
        Some(old) if old.principal_digest.is_some() => {
            let digest = principal_digest(&item.read_principals);
            let same_grants = old.principal_digest.as_deref() == Some(digest.as_str());
            if same_grants && old.version == item.version {
                if let Some(pass) = &mut result.enumeration {
                    pass.seen.push(item.id);
                }
                return;
            }
            if !same_grants && result.enumeration.is_none() {
                // A digest change can include revocations. Carry the full
                // current grants so the worker can reconcile authorization.
                DocChange::AccessChanged { item }
            } else {
                DocChange::Upsert { item }
            }
        }
        _ => DocChange::Upsert { item },
    };
    result.page.changes.push(change);
}

fn observations(result: &DocumentListing) -> usize {
    result.page.changes.len()
        + result.page.skipped.len()
        + result
            .enumeration
            .as_ref()
            .map_or(0, |pass| pass.seen.len())
}

fn finish(
    position: Position,
    mut result: DocumentListing,
    previous: Option<&Cursor>,
    max_items: usize,
) -> Result<DocumentListing> {
    let encoded = serde_json::to_string(&position).map_err(|_| DocError::Invalid)?;
    result.page.next_cursor = Some(Cursor::try_new(encoded)?);
    result.validate(previous, max_items)?;
    Ok(result)
}
