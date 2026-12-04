// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;

use munarium_matrix_docsource::{
    principal_digest, ChangePage, Cursor, DocChange, DocError, DocSkip, DocumentListing,
    DocumentRef, EnumerationPass, KnownDocumentLookup, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::time::Instant;

use crate::{
    api::{Route, VendorRecord},
    content::File,
    position::{Phase, Position, RequestPosition},
    qualified_id, DropboxSource,
};

#[derive(Deserialize)]
pub(crate) struct Listing {
    entries: Vec<VendorRecord<Entry>>,
    cursor: String,
    has_more: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = ".tag", rename_all = "snake_case")]
pub(crate) enum Entry {
    File(File),
    Folder { path_lower: Option<String> },
    Deleted { path_lower: Option<String> },
}

pub(crate) enum Observation {
    File(DocumentRef),
    Skip(DocSkip),
}

pub(crate) enum Scan {
    Page {
        observations: Vec<Observation>,
        next: Cursor,
        more: bool,
        enumeration: Option<EnumerationPass>,
    },
    Reset,
}

impl DropboxSource {
    pub(crate) async fn list_work(
        &self,
        cursor: Option<&Cursor>,
        max_items: usize,
        known: &mut dyn KnownDocumentLookup,
        deadline: Instant,
    ) -> Result<DocumentListing> {
        let mut scan = self.scan(cursor, max_items, deadline).await?;
        if matches!(scan, Scan::Reset)
            || matches!(&scan, Scan::Page { enumeration: None, more: false, observations, .. } if observations.is_empty())
        {
            // Dropbox supplies paths for tombstones and its file feed omits
            // sharing-only changes. Reconcile against a fresh inventory in
            // both cases, with no synthetic IDs or connector-owned history.
            scan = self.scan(None, max_items, deadline).await?;
        }
        let Scan::Page {
            observations,
            next,
            more,
            mut enumeration,
        } = scan
        else {
            return Err(DocError::Unavailable);
        };
        let mut page = ChangePage {
            changes: Vec::new(),
            skipped: Vec::new(),
            next_cursor: Some(next),
            more,
        };
        let mut seen = BTreeSet::new();
        for observation in observations {
            match observation {
                Observation::Skip(skip) => {
                    if enumeration.is_none() || skip.id.is_some() {
                        page.skipped.push(skip);
                    }
                }
                Observation::File(item) => {
                    let previous = known.lookup(&item.id).await?;
                    let digest = principal_digest(&item.read_principals);
                    match previous {
                        Some(old) if old.path != item.path => {
                            page.changes.push(DocChange::Moved {
                                item,
                                old_path: old.path,
                            });
                        }
                        Some(old)
                            if old
                                .principal_digest
                                .as_ref()
                                .is_some_and(|prior| prior != &digest) =>
                        {
                            page.changes.push(DocChange::AccessChanged { item });
                        }
                        Some(old)
                            if old.version == item.version
                                && old.principal_digest.as_ref() == Some(&digest) =>
                        {
                            if enumeration.is_some() {
                                seen.insert(item.id);
                            }
                        }
                        _ => page.changes.push(DocChange::Upsert { item }),
                    }
                }
            }
        }
        if let Some(pass) = &mut enumeration {
            // A repeated ID may be unchanged in one entry and changed or
            // skipped in another. The worker counts it through that event.
            for change in &page.changes {
                match change {
                    DocChange::Upsert { item }
                    | DocChange::Moved { item, .. }
                    | DocChange::AccessChanged { item } => {
                        seen.remove(&item.id);
                    }
                    DocChange::Delete { .. } => return Err(DocError::Invalid),
                }
            }
            for id in page.skipped.iter().filter_map(|skip| skip.id.as_ref()) {
                seen.remove(id);
            }
            pass.seen = seen.into_iter().collect();
        }
        let listing = DocumentListing { page, enumeration };
        listing.validate(cursor, max_items)?;
        Ok(listing)
    }

    pub(crate) async fn scan(
        &self,
        cursor: Option<&Cursor>,
        max_items: usize,
        deadline: Instant,
    ) -> Result<Scan> {
        if max_items == 0 {
            return Err(DocError::Invalid);
        }
        let position = match cursor {
            Some(cursor) => Position::restore(cursor, &self.scope)?,
            None => Position::start(&self.scope, max_items),
        };
        let mut position = if matches!(position.phase, Phase::Refresh) {
            Position::start(&self.scope, max_items)
        } else {
            position
        };
        let listing: Listing = match &position.request {
            RequestPosition::Start { limit } => self
                .api
                .rpc(
                    Route::List,
                    json!({
                    "path": self.folder_path, "recursive": true, "include_deleted": false,
                            "include_non_downloadable_files": true, "include_mounted_folders": true,
                            "limit": limit,
                        }),
                    deadline,
                )
                .await?,
            RequestPosition::Continue { cursor } => {
                match self
                    .api
                    .rpc(Route::Continue, json!({"cursor": cursor}), deadline)
                    .await
                {
                    Ok(listing) => listing,
                    Err(error) if error.is_conflict("reset", None) => return Ok(Scan::Reset),
                    Err(error) => return Err(error.into()),
                }
            }
        };
        let offset = match position.consumed(&listing.entries) {
            Ok(offset) => offset,
            Err(DocError::VersionChanged) => return Ok(Scan::Reset),
            Err(error) => return Err(error),
        };
        let end = offset.saturating_add(max_items).min(listing.entries.len());
        for entry in &listing.entries[offset..end] {
            if let VendorRecord::Item(Entry::Deleted {
                path_lower: Some(path),
            }) = entry
            {
                match self.logical_path(path) {
                    Ok(_) => return Ok(Scan::Reset),
                    Err(DocError::Invalid) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        let mut observations = Vec::new();
        for entry in &listing.entries[offset..end] {
            if let Some(observation) = self.observe(entry, deadline).await? {
                if matches!(&observation, Observation::Skip(DocSkip { id: None, .. })) {
                    // An unidentified record may be a previously known file.
                    // Keep publishing the other observations, but withhold
                    // deletion evidence for this entire traversal.
                    position.mark_incomplete();
                }
                observations.push(observation);
            }
        }
        let pass = position
            .enumeration()
            .map(|(id, first, authoritative)| (id.to_owned(), first, authoritative));
        let (next, more) =
            position.advance(listing.cursor, listing.has_more, &listing.entries, end)?;
        let enumeration = pass.map(|(id, first, authoritative)| EnumerationPass {
            id,
            scope: self.scope.clone(),
            first,
            complete: authoritative && !more,
            seen: Vec::new(),
        });
        Ok(Scan::Page {
            observations,
            next,
            more,
            enumeration,
        })
    }

    async fn observe(
        &self,
        entry: &VendorRecord<Entry>,
        deadline: Instant,
    ) -> Result<Option<Observation>> {
        let entry = match entry {
            VendorRecord::Item(entry) => entry,
            VendorRecord::Unrecognized(value) => {
                if let Some(path) = value.get("path_lower").and_then(serde_json::Value::as_str) {
                    if self.logical_path(path) == Err(DocError::OutOfScope) {
                        return Err(DocError::OutOfScope);
                    }
                }
                let id = value
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .filter(|id| qualified_id(id, "id:"))
                    .map(str::to_owned);
                return Ok(Some(Observation::Skip(DocSkip {
                    id,
                    reason: DocError::Invalid,
                })));
            }
        };
        let observation = match entry {
            Entry::File(file) => {
                let mut item = match self.describe(file, deadline).await {
                    Ok(item) => item,
                    Err(
                        reason @ (DocError::Invalid
                        | DocError::UnsupportedMedia
                        | DocError::VersionChanged),
                    ) => {
                        let id = qualified_id(&file.id, "id:").then(|| file.id.clone());
                        let reason = if reason == DocError::VersionChanged {
                            DocError::Invalid
                        } else {
                            reason
                        };
                        return Ok(Some(Observation::Skip(DocSkip { id, reason })));
                    }
                    Err(error) => return Err(error),
                };
                item.read_principals = self
                    .read_acl(
                        file.path()?,
                        file.sharing_info
                            .as_ref()
                            .map(|info| info.parent_shared_folder_id.as_str()),
                        deadline,
                    )
                    .await?;
                Observation::File(item)
            }
            Entry::Folder { path_lower } => {
                if let Some(path) = path_lower
                    .as_deref()
                    .filter(|path| *path != self.folder_path)
                {
                    match self.logical_path(path) {
                        Ok(_) => {}
                        Err(DocError::Invalid) => {
                            return Ok(Some(Observation::Skip(DocSkip {
                                id: None,
                                reason: DocError::Invalid,
                            })))
                        }
                        Err(error) => return Err(error),
                    }
                }
                return Ok(None);
            }
            Entry::Deleted { .. } => Observation::Skip(DocSkip {
                id: None,
                reason: DocError::Invalid,
            }),
        };
        Ok(Some(observation))
    }
}
