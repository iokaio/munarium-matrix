// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use munarium_matrix_docsource::{DocError, PrincipalKind, ReadPrincipal, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use crate::{
    api::{Route, VendorRecord},
    qualified_id, DropboxSource,
};

#[derive(Deserialize)]
struct Tag {
    #[serde(rename = ".tag")]
    tag: String,
}

#[derive(Deserialize)]
struct Membership<T> {
    #[serde(flatten)]
    member: T,
    access_type: Tag,
    #[serde(default)]
    is_inherited: bool,
}

#[derive(Deserialize)]
struct UserMember {
    user: User,
}

#[derive(Deserialize)]
struct User {
    account_id: String,
}

#[derive(Deserialize)]
struct GroupMember {
    group: Group,
}

#[derive(Deserialize)]
struct Group {
    group_id: String,
}

#[derive(Deserialize)]
struct Members {
    users: Vec<VendorRecord<Membership<UserMember>>>,
    groups: Vec<VendorRecord<Membership<GroupMember>>>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct Links {
    links: Vec<VendorRecord<Link>>,
    has_more: bool,
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct Link {
    url: String,
    expires: Option<DateTime<Utc>>,
    link_permissions: LinkPermissions,
}

#[derive(Deserialize)]
struct LinkPermissions {
    resolved_visibility: Option<Tag>,
    effective_audience: Option<Tag>,
    require_password: Option<bool>,
    allow_download: bool,
}

impl Link {
    fn principal(self) -> Option<ReadPrincipal> {
        let permissions = self.link_permissions;
        if self.url.is_empty()
            || !permissions.allow_download
            || permissions.require_password == Some(true)
            || self.expires.is_some_and(|expires| expires <= Utc::now())
        {
            return None;
        }
        let audience = match (
            permissions
                .effective_audience
                .as_ref()
                .map(|audience| audience.tag.as_str()),
            permissions
                .resolved_visibility
                .as_ref()
                .map(|visibility| visibility.tag.as_str()),
        ) {
            (Some("public"), _) | (None, Some("public")) => "public",
            (Some("team"), _) | (None, Some("team_only")) => "team",
            (Some("public_logged_in_only"), _) => "signed_in",
            _ => return None,
        };
        // The API returns a bearer URL, not a separate ID for the share. Hash
        // the URL and retain the audience in the ID without retaining the URL.
        let digest = hex::encode(Sha256::digest(self.url.as_bytes()));
        Some(ReadPrincipal {
            kind: PrincipalKind::Link,
            id: format!("dropbox:{audience}:{digest}"),
        })
    }
}

impl DropboxSource {
    pub(crate) async fn read_acl(
        &self,
        path: &str,
        shared_folder: Option<&str>,
        deadline: Instant,
    ) -> Result<Vec<ReadPrincipal>> {
        let folder = if let Some(shared_folder) = shared_folder {
            let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
            let mut args = json!({"shared_folder_id": shared_folder});
            if !parent.is_empty() {
                args["path"] = json!(parent);
            }
            self.members(
                Route::FolderMembers,
                Route::FolderMembersContinue,
                args,
                deadline,
            )
            .await?
        } else {
            BTreeMap::new()
        };
        let file = self
            .members(
                Route::FileMembers,
                Route::FileMembersContinue,
                json!({"file": path, "include_inherited": true}),
                deadline,
            )
            .await?;
        // Folder membership can include users without effective file access,
        // so it may corroborate inheritance but cannot widen the file ACL.
        let mut principals: BTreeMap<_, _> = file
            .into_iter()
            .filter(|(key, (_, inherited))| !*inherited || folder.contains_key(key))
            .map(|(key, (principal, _))| (key, principal))
            .collect();
        let mut args = json!({"path": path, "direct_only": false});
        let mut seen = BTreeSet::new();
        loop {
            let page: Links = self.api.rpc(Route::Links, args, deadline).await?;
            for principal in page
                .links
                .into_iter()
                .filter_map(VendorRecord::item)
                .filter_map(Link::principal)
            {
                principals.insert((2, principal.id.clone()), principal);
            }
            if !page.has_more {
                break;
            }
            args = continuation(page.cursor, &mut seen)?;
        }
        Ok(principals.into_values().collect())
    }

    async fn members(
        &self,
        mut route: Route,
        next: Route,
        mut args: Value,
        deadline: Instant,
    ) -> Result<Memberships> {
        let mut seen = BTreeSet::new();
        let mut members = BTreeMap::new();
        loop {
            let page: Members = match self.api.rpc(route, args, deadline).await {
                Ok(page) => page,
                Err(error)
                    if error.is_conflict("access_error", Some("no_permission"))
                        || error.is_conflict("access_error", Some("inside_public_folder"))
                        || error.is_conflict("not_a_member", None) =>
                {
                    return Ok(BTreeMap::new());
                }
                Err(error) => return Err(error.into()),
            };
            for membership in page.users.into_iter().filter_map(VendorRecord::item) {
                let id = membership.member.user.account_id;
                if qualified_id(&id, "dbid:") && can_read(&membership.access_type) {
                    insert_member(
                        &mut members,
                        0,
                        PrincipalKind::User,
                        id,
                        membership.is_inherited,
                    );
                }
            }
            for membership in page.groups.into_iter().filter_map(VendorRecord::item) {
                let id = membership.member.group.group_id;
                if qualified_id(&id, "g:") && can_read(&membership.access_type) {
                    insert_member(
                        &mut members,
                        1,
                        PrincipalKind::Group,
                        id,
                        membership.is_inherited,
                    );
                }
            }
            if page.cursor.is_none() {
                return Ok(members);
            }
            args = continuation(page.cursor, &mut seen)?;
            route = next;
        }
    }
}

type Memberships = BTreeMap<(u8, String), (ReadPrincipal, bool)>;

fn insert_member(
    members: &mut Memberships,
    order: u8,
    kind: PrincipalKind,
    id: String,
    inherited: bool,
) {
    members
        .entry((order, id.clone()))
        .and_modify(|(_, old)| *old &= inherited)
        .or_insert((ReadPrincipal { kind, id }, inherited));
}

fn can_read(level: &Tag) -> bool {
    matches!(
        level.tag.as_str(),
        "owner" | "editor" | "viewer" | "viewer_no_comment"
    )
}

fn continuation(cursor: Option<String>, seen: &mut BTreeSet<String>) -> Result<Value> {
    let cursor = cursor
        .filter(|cursor| !cursor.is_empty() && seen.insert(cursor.clone()))
        .ok_or(DocError::Invalid)?;
    Ok(json!({"cursor": cursor}))
}
