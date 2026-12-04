// SPDX-License-Identifier: Apache-2.0
use chrono::{DateTime, TimeDelta, Utc};
use munarium_matrix_docsource::{
    ChangePage, Cursor, DocChange, DocError, DocSkip, DocumentRef, LogicalPath, ReadPrincipal,
    Result,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;

use crate::{
    api::{
        numeric_id, valid_media, valid_title, Attachment, Content, Kind, ParentId, Slice, Space,
        Status, Version, ADF, MARKDOWN,
    },
    Confluence,
};

const CURSOR_LIMIT: usize = 64 * 1024;
const CURSOR_FORMAT: u8 = 2;
const OVERLAP: TimeDelta = TimeDelta::minutes(15);

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    format: u8,
    binding: String,
    space_id: String,
    full_at: Option<DateTime<Utc>>,
    watermark: Option<DateTime<Utc>>,
    pass: Option<Pass>,
}

#[derive(Serialize, Deserialize)]
struct Pass {
    started: DateTime<Utc>,
    phase: Phase,
    position: PagePosition,
    children: Option<ChildrenPosition>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Phase {
    Pages,
    Blogs,
    Incremental,
}

#[derive(Default, Serialize, Deserialize)]
struct PagePosition {
    next: Option<String>,
    index: usize,
}

#[derive(Serialize, Deserialize)]
struct ChildrenPosition {
    parent_id: String,
    page: PagePosition,
    exhausted: bool,
}

#[derive(Deserialize)]
struct SearchHit {
    content: SearchContent,
}

#[derive(Deserialize)]
struct SearchContent {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    status: Status,
}

impl Confluence {
    /// Reports whether the emitted position belongs to a full scan. A worker
    /// may reconcile missing items only after every page of that scan was applied.
    pub fn is_full_enumeration(&self, cursor: &Cursor) -> Result<bool> {
        let checkpoint = self.read_checkpoint(cursor)?;
        Ok(checkpoint
            .pass
            .map_or(checkpoint.full_at == checkpoint.watermark, |pass| {
                pass.phase != Phase::Incremental
            }))
    }

    fn read_checkpoint(&self, cursor: &Cursor) -> Result<Checkpoint> {
        if cursor.as_str().len() > CURSOR_LIMIT {
            return Err(DocError::TooLarge);
        }
        let checkpoint: Checkpoint =
            serde_json::from_str(cursor.as_str()).map_err(|_| DocError::Invalid)?;
        if checkpoint.format != CURSOR_FORMAT || checkpoint.binding != self.binding {
            return Err(DocError::OutOfScope);
        }
        Ok(checkpoint)
    }

    pub(crate) async fn scan(
        &self,
        cursor: Option<&Cursor>,
        max_items: usize,
    ) -> Result<ChangePage> {
        if max_items == 0 {
            return Err(DocError::Invalid);
        }
        let stored = cursor
            .map(|cursor| self.read_checkpoint(cursor))
            .transpose()?;
        let space = self.resolve_space().await?;
        let mut state = stored.unwrap_or_else(|| Checkpoint {
            format: CURSOR_FORMAT,
            binding: self.binding.clone(),
            space_id: space.id.clone(),
            full_at: None,
            watermark: None,
            pass: None,
        });
        if state.space_id != space.id {
            return Err(DocError::OutOfScope);
        }
        let mut output = Output::new(self, self.scope(&space.id), max_items);
        if space.status.is_deleted()? {
            state.pass = None;
            state.full_at = None;
            state.watermark = None;
            return output.finish(state, cursor);
        }
        let grants = self.space_grants(&space).await?;
        let mut pass = state.pass.take().unwrap_or_else(|| {
            let now = Utc::now();
            let full = state.full_at.is_none_or(|at| {
                (now - at)
                    .to_std()
                    .is_ok_and(|age| age >= self.full_scan_interval)
            });
            Pass {
                started: now,
                phase: if full {
                    Phase::Pages
                } else {
                    Phase::Incremental
                },
                position: PagePosition::default(),
                children: None,
            }
        });
        loop {
            let page = self.parent_page(&space, &pass, state.watermark).await?;
            if pass.position.index > page.rows.len()
                || (pass.children.is_some() && pass.position.index == page.rows.len())
            {
                return Err(DocError::VersionChanged);
            }
            let count = page.rows.len();
            for row in page.rows.into_iter().skip(pass.position.index) {
                if output.full() {
                    break;
                }
                let item = self.observation(&space, pass.phase, row).await?;
                if pass.children.is_some() && !matches!(&item, Listing::Parent(..)) {
                    return Err(DocError::VersionChanged);
                }
                match item {
                    Listing::Parent(kind, content) => {
                        self.list_parent(&mut output, &grants, &mut pass.children, kind, &content)
                            .await?;
                        if pass.children.is_some() {
                            break;
                        }
                    }
                    Listing::Attachment(attachment) => {
                        let (kind, id) = attachment.parent()?;
                        let parent = self.content(kind, id, &[]).await?;
                        parent.check(&space, Some(id))?;
                        let principals = self.item_grants(kind, &parent, &grants).await?;
                        output
                            .emit(attachment_item(
                                &output.scope,
                                &parent,
                                attachment,
                                principals,
                            )?)
                            .await?;
                    }
                    Listing::Skip(skip) => output.skipped.push(skip),
                }
                pass.position.index += 1;
            }
            if pass.position.index < count {
                state.pass = Some(pass);
                break;
            }
            if let Some(next) = page.next {
                pass.position = PagePosition {
                    next: Some(next),
                    index: 0,
                };
                state.pass = Some(pass);
                break;
            }
            if pass.phase == Phase::Pages {
                pass.phase = Phase::Blogs;
                pass.position = PagePosition::default();
                if output.full() {
                    state.pass = Some(pass);
                    break;
                }
                continue;
            }
            if pass.phase == Phase::Blogs {
                state.full_at = Some(pass.started);
            }
            state.watermark = Some(pass.started);
            break;
        }
        output.finish(state, cursor)
    }

    async fn parent_page(
        &self,
        space: &Space,
        pass: &Pass,
        watermark: Option<DateTime<Utc>>,
    ) -> Result<Slice<Value>> {
        let next = pass.position.next.as_deref();
        if pass.phase == Phase::Incremental {
            let from = watermark
                .and_then(|at| at.checked_sub_signed(OVERLAP))
                .ok_or(DocError::Invalid)?;
            let cql = format!("space = \"{}\" AND type IN (page, blogpost, attachment) AND lastmodified >= \"{}\" ORDER BY lastmodified ASC", space.key, from.format("%Y-%m-%d %H:%M"));
            return self
                .slice("rest/api/search", &[("cql", &cql), ("limit", "10")], next)
                .await;
        }
        let statuses = if pass.phase == Phase::Pages {
            &["current", "archived", "trashed", "deleted"][..]
        } else {
            &["current", "trashed", "deleted"][..]
        };
        let mut query = vec![
            ("space-id", space.id.as_str()),
            ("sort", "modified-date"),
            ("limit", "10"),
        ];
        query.extend(statuses.iter().map(|status| ("status", *status)));
        let resource = if pass.phase == Phase::Pages {
            "api/v2/pages"
        } else {
            "api/v2/blogposts"
        };
        self.slice(resource, &query, next).await
    }

    async fn observation(&self, space: &Space, phase: Phase, row: Value) -> Result<Listing> {
        if phase != Phase::Incremental {
            let kind = if phase == Phase::Pages {
                Kind::Page
            } else {
                Kind::Blog
            };
            return match record(kind, row) {
                Ok(item) => Ok(Listing::Parent(kind, item)),
                Err(skip) => Ok(Listing::Skip(skip)),
            };
        }
        let Ok(hit) = serde_json::from_value::<SearchHit>(row) else {
            return Ok(Listing::Skip(invalid(None)));
        };
        let Ok(kind) = Kind::from_cql(&hit.content.kind) else {
            return Ok(Listing::Skip(invalid(None)));
        };
        if !valid_id(kind, &hit.content.id) {
            return Ok(Listing::Skip(invalid(None)));
        }
        if kind == Kind::Attachment {
            return match self.attachment(&hit.content.id, &[]).await {
                Ok(attachment) => match attachment.parent() {
                    Ok(_) => Ok(Listing::Attachment(attachment)),
                    Err(DocError::Invalid) => Ok(Listing::Skip(invalid(Some(
                        kind.document_id(&hit.content.id),
                    )))),
                    Err(error) => Err(error),
                },
                Err(DocError::Invalid) => Ok(Listing::Skip(invalid(Some(
                    kind.document_id(&hit.content.id),
                )))),
                Err(error) => Err(error),
            };
        }
        let status = match hit.content.status {
            Status::Current => &[("status", "current")][..],
            Status::Archived => &[("status", "current"), ("status", "archived")][..],
            Status::Trashed | Status::Deleted | Status::Purged => &[
                ("status", "current"),
                ("status", "trashed"),
                ("status", "deleted"),
            ][..],
            Status::Historical => {
                return Ok(Listing::Skip(invalid(Some(
                    kind.document_id(&hit.content.id),
                ))))
            }
        };
        let item = match self.content(kind, &hit.content.id, status).await {
            Ok(item) => item,
            Err(DocError::Invalid) => {
                return Ok(Listing::Skip(invalid(Some(
                    kind.document_id(&hit.content.id),
                ))))
            }
            Err(error) => return Err(error),
        };
        item.check(space, Some(&hit.content.id))?;
        Ok(Listing::Parent(kind, item))
    }

    async fn list_parent(
        &self,
        output: &mut Output<'_>,
        space_grants: &[ReadPrincipal],
        children: &mut Option<ChildrenPosition>,
        kind: Kind,
        item: &Content,
    ) -> Result<()> {
        // The caller has resolved the space for this page. Verify every result
        // before requesting its restrictions or any of its child resources.
        if self.scope(&item.space_id) != output.scope || !numeric_id(&item.id) {
            return Err(DocError::OutOfScope);
        }
        if children
            .as_ref()
            .is_some_and(|position| position.parent_id != item.id)
        {
            return Err(DocError::VersionChanged);
        }
        if matches!(&item.parent_id, ParentId::Item(id) if !numeric_id(id)) {
            children.take();
            output
                .skipped
                .push(invalid(Some(kind.document_id(&item.id))));
            return Ok(());
        }
        if item.status.is_deleted()? {
            children.take();
            return output
                .emit(Observed::Delete(kind.document_id(&item.id)))
                .await;
        }
        let position = children.get_or_insert_with(|| ChildrenPosition {
            parent_id: item.id.clone(),
            page: PagePosition::default(),
            exhausted: false,
        });
        let grants = self.item_grants(kind, item, space_grants).await?;
        if !position.exhausted {
            self.list_child_page(output, kind, item, &grants, position)
                .await?;
        }
        if output.full() || !position.exhausted {
            return Ok(());
        }
        children.take();
        output
            .emit(parent_item(&output.scope, kind, item, grants))
            .await
    }

    async fn list_child_page(
        &self,
        output: &mut Output<'_>,
        kind: Kind,
        parent: &Content,
        grants: &[ReadPrincipal],
        position: &mut ChildrenPosition,
    ) -> Result<()> {
        let path = format!("api/v2/{}/{}/attachments", kind.collection(), parent.id);
        let page: Slice<Value> = self
            .slice(
                &path,
                &[
                    ("status", "current"),
                    ("status", "archived"),
                    ("status", "trashed"),
                    ("sort", "modified-date"),
                    ("limit", "100"),
                ],
                position.page.next.as_deref(),
            )
            .await?;
        let count = page.rows.len();
        if position.page.index > count {
            return Err(DocError::VersionChanged);
        }
        for row in page.rows.into_iter().skip(position.page.index) {
            if output.full() {
                break;
            }
            position.page.index += 1;
            let attachment: Attachment = match record(Kind::Attachment, row) {
                Ok(row) => row,
                Err(skip) => {
                    output.skipped.push(skip);
                    continue;
                }
            };
            let (parent_kind, parent_id) = match attachment.parent() {
                Ok(parent) => parent,
                Err(DocError::Invalid) => {
                    output
                        .skipped
                        .push(invalid(Some(Kind::Attachment.document_id(&attachment.id))));
                    continue;
                }
                Err(error) => return Err(error),
            };
            if parent_kind != kind || parent_id != parent.id {
                return Err(DocError::OutOfScope);
            }
            output
                .emit(attachment_item(
                    &output.scope,
                    parent,
                    attachment,
                    grants.to_vec(),
                )?)
                .await?;
        }
        if position.page.index == count {
            position.exhausted = page.next.is_none();
            position.page = PagePosition {
                next: page.next,
                index: 0,
            };
        }
        Ok(())
    }
}

enum Listing {
    Parent(Kind, Content),
    Attachment(Attachment),
    Skip(DocSkip),
}

enum Observed {
    Present(DocumentRef),
    Delete(String),
    Skip(DocSkip),
}

fn record<T: DeserializeOwned>(kind: Kind, row: Value) -> std::result::Result<T, DocSkip> {
    let id = row
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| valid_id(kind, id))
        .map(|id| kind.document_id(id));
    if id.is_none() {
        return Err(invalid(None));
    }
    serde_json::from_value(row).map_err(|_| invalid(id))
}

fn valid_id(kind: Kind, id: &str) -> bool {
    numeric_id(if kind == Kind::Attachment {
        id.strip_prefix("att").unwrap_or(id)
    } else {
        id
    })
}

fn invalid(id: Option<String>) -> DocSkip {
    DocSkip {
        id,
        reason: DocError::Invalid,
    }
}

fn segment(title: &str) -> String {
    title
        .replace('%', "%25")
        .replace('/', "%2F")
        .replace('\\', "%5C")
        .replace(':', "%3A")
}

fn parent_item(scope: &str, kind: Kind, parent: &Content, grants: Vec<ReadPrincipal>) -> Observed {
    let id = kind.document_id(&parent.id);
    let path = valid_title(&parent.title).and_then(|()| {
        LogicalPath::new(format!(
            "{}/{}/{}.md",
            kind.collection(),
            parent.id,
            segment(&parent.title)
        ))
    });
    let (Ok(path), Some((version, modified_at))) =
        (path, parent.version.as_ref().and_then(Version::listing))
    else {
        return Observed::Skip(invalid(Some(id)));
    };
    Observed::Present(DocumentRef {
        id,
        scope: scope.to_owned(),
        path,
        version,
        size: None,
        media_type: ADF.into(),
        modified_at,
        read_principals: grants,
        export_media_type: Some(MARKDOWN.into()),
    })
}

fn attachment_item(
    scope: &str,
    parent: &Content,
    item: Attachment,
    grants: Vec<ReadPrincipal>,
) -> Result<Observed> {
    let id = Kind::Attachment.document_id(item.numeric_id()?);
    if parent.status.is_deleted()? || item.status.is_deleted()? {
        return Ok(Observed::Delete(id));
    }
    let Some(media_type) = item.media_type.filter(|media| valid_media(media)) else {
        return Ok(Observed::Skip(DocSkip {
            id: Some(id),
            reason: DocError::UnsupportedMedia,
        }));
    };
    let path = valid_title(&parent.title)
        .and_then(|()| valid_title(&item.title))
        .and_then(|()| {
            if item.title.contains(['/', '\\', ':']) {
                return Err(DocError::Invalid);
            }
            LogicalPath::new(format!(
                "{}/{}",
                segment(&parent.title),
                segment(&item.title)
            ))
        });
    let (Ok(path), Some((version, modified_at))) =
        (path, item.version.as_ref().and_then(Version::listing))
    else {
        return Ok(Observed::Skip(invalid(Some(id))));
    };
    Ok(Observed::Present(DocumentRef {
        id,
        scope: scope.to_owned(),
        path,
        version,
        size: item.file_size,
        media_type,
        modified_at,
        read_principals: grants,
        export_media_type: None,
    }))
}

struct Output<'a> {
    source: &'a Confluence,
    scope: String,
    max_items: usize,
    changes: Vec<DocChange>,
    skipped: Vec<DocSkip>,
}

impl<'a> Output<'a> {
    fn new(source: &'a Confluence, scope: String, max_items: usize) -> Self {
        Self {
            source,
            scope,
            max_items,
            changes: Vec::new(),
            skipped: Vec::new(),
        }
    }

    fn full(&self) -> bool {
        self.changes.len() + self.skipped.len() >= self.max_items
    }

    async fn emit(&mut self, observed: Observed) -> Result<()> {
        let event = match observed {
            Observed::Present(item) => {
                let previous = self.source.history.get(&self.scope, &item.id).await?;
                match previous {
                    Some(previous) if previous.read_principals != item.read_principals => {
                        DocChange::AccessChanged { item }
                    }
                    Some(previous) if previous.path != item.path => DocChange::Moved {
                        item,
                        old_path: previous.path,
                    },
                    _ => DocChange::Upsert { item },
                }
            }
            Observed::Delete(id) => DocChange::Delete {
                id,
                scope: self.scope.clone(),
            },
            Observed::Skip(skip) => {
                self.skipped.push(skip);
                return Ok(());
            }
        };
        self.changes.push(event);
        Ok(())
    }

    fn finish(self, state: Checkpoint, previous: Option<&Cursor>) -> Result<ChangePage> {
        let checkpoint = serde_json::to_string(&state).map_err(|_| DocError::Invalid)?;
        if checkpoint.len() > CURSOR_LIMIT {
            return Err(DocError::TooLarge);
        }
        let page = ChangePage {
            changes: self.changes,
            skipped: self.skipped,
            next_cursor: Some(Cursor::new(checkpoint)),
            more: state.pass.is_some(),
        };
        page.validate(previous, self.max_items)?;
        Ok(page)
    }
}
