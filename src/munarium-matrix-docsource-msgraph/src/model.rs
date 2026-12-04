// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use munarium_matrix_docsource::{DocError, PrincipalKind, ReadPrincipal, Result};
use serde::Deserialize;

#[derive(Deserialize)]
pub(crate) struct Collection<T> {
    pub(crate) value: Vec<T>,
    #[serde(rename = "@odata.nextLink")]
    pub(crate) next: Option<String>,
    #[serde(rename = "@odata.deltaLink")]
    pub(crate) delta: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Drive {
    pub(crate) id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DriveItem {
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) size: Option<u64>,
    pub(crate) last_modified_date_time: Option<DateTime<Utc>>,
    pub(crate) parent_reference: Option<Parent>,
    #[serde(rename = "eTag")]
    pub(crate) etag: Option<String>,
    #[serde(rename = "cTag")]
    pub(crate) ctag: Option<String>,
    pub(crate) file: Option<File>,
    pub(crate) folder: Option<serde::de::IgnoredAny>,
    pub(crate) root: Option<serde::de::IgnoredAny>,
    pub(crate) deleted: Option<serde::de::IgnoredAny>,
    pub(crate) remote_item: Option<serde::de::IgnoredAny>,
    pub(crate) package: Option<serde::de::IgnoredAny>,
}

impl DriveItem {
    pub(crate) fn check_drive(&self, drive: &str) -> Result<()> {
        match self
            .parent_reference
            .as_ref()
            .and_then(|parent| parent.drive_id.as_deref())
        {
            Some(id) if id == drive => Ok(()),
            // The drive's root has no parent and is addressed by a route
            // already scoped to the drive.
            None if self.root.is_some() && self.folder.is_some() => Ok(()),
            _ => Err(DocError::OutOfScope),
        }
    }

    pub(crate) fn version(&self) -> Result<&str> {
        self.etag
            .as_deref()
            .or(self.ctag.as_deref())
            .filter(|tag| !tag.is_empty())
            .ok_or(DocError::VersionChanged)
    }

    pub(crate) fn media(&self) -> Result<&str> {
        if self.remote_item.is_some() || self.package.is_some() || self.folder.is_some() {
            return Err(DocError::UnsupportedMedia);
        }
        self.file
            .as_ref()
            .and_then(|file| file.mime_type.as_deref())
            .filter(|media| valid_media_type(media))
            .ok_or(DocError::UnsupportedMedia)
    }
}

fn valid_media_type(media: &str) -> bool {
    let valid = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&ch))
    };
    media
        .split_once('/')
        .is_some_and(|(major, minor)| valid(major) && valid(minor))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Parent {
    pub(crate) id: Option<String>,
    pub(crate) drive_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct File {
    pub(crate) mime_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Permission {
    id: String,
    roles: Vec<String>,
    expiration_date_time: Option<DateTime<Utc>>,
    link: Option<SharingLink>,
    granted_to_v2: Option<IdentitySet>,
    granted_to_identities_v2: Option<Vec<IdentitySet>>,
    granted_to: Option<IdentitySet>,
    granted_to_identities: Option<Vec<IdentitySet>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SharingLink {
    scope: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    prevents_download: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdentitySet {
    user: Option<Identity>,
    group: Option<Identity>,
    share_point_group: Option<Identity>,
    site_user: Option<Identity>,
    site_group: Option<Identity>,
}

#[derive(Deserialize)]
struct Identity {
    id: Option<String>,
}

impl Permission {
    pub(crate) fn add_principals(
        self,
        drive: &str,
        item: &str,
        now: DateTime<Utc>,
        principals: &mut BTreeMap<(u8, String), ReadPrincipal>,
    ) {
        if !self
            .roles
            .iter()
            .any(|role| matches!(role.as_str(), "read" | "write" | "owner"))
            || self
                .expiration_date_time
                .is_some_and(|expiry| expiry.timestamp() != -62135596800 && expiry <= now)
        {
            return;
        }
        let mut add = |kind, rank, id: String| {
            principals.insert((rank, id.clone()), ReadPrincipal { kind, id });
        };
        if let Some(link) = self.link {
            if matches!(link.scope.as_str(), "anonymous" | "organization" | "users")
                && matches!(link.kind.as_str(), "view" | "edit")
                && !link.prevents_download
                && super::valid_id(&self.id)
            {
                add(
                    PrincipalKind::Link,
                    2,
                    format!("{}:{drive}:{item}:{}", link.scope, self.id),
                );
            }
            // Link holders must satisfy the link's conditions, including a
            // recipient requirement where applicable. Never widen to a user,
            // tenant-wide group or unrestricted Anyone grant.
            return;
        }
        for identity in self.granted_to_v2.or(self.granted_to).into_iter().chain(
            self.granted_to_identities_v2
                .or(self.granted_to_identities)
                .into_iter()
                .flatten(),
        ) {
            if let Some(id) = identity_id(identity.user) {
                add(PrincipalKind::User, 0, id);
            } else if let Some(id) = identity_id(identity.site_user) {
                add(PrincipalKind::User, 0, format!("site-user:{drive}:{id}"));
            }
            if let Some(id) =
                identity_id(identity.group).or_else(|| identity_id(identity.share_point_group))
            {
                add(PrincipalKind::Group, 1, id);
            } else if let Some(id) = identity_id(identity.site_group) {
                add(PrincipalKind::Group, 1, format!("site-group:{drive}:{id}"));
            }
        }
    }
}

fn identity_id(identity: Option<Identity>) -> Option<String> {
    identity
        .and_then(|identity| identity.id)
        .filter(|id| super::valid_id(id))
}
