// SPDX-License-Identifier: Apache-2.0

use chrono::{DateTime, Utc};
use md5::Md5;
use munarium_matrix_docsource::{DocError, PrincipalKind, ReadPrincipal, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub(crate) const FOLDER: &str = "application/vnd.google-apps.folder";
pub(crate) const FILE_FIELDS: &str =
    "id,name,mimeType,parents,driveId,trashed,version,headRevisionId,md5Checksum,sha256Checksum,size,modifiedTime,capabilities(canDownload)";
pub(crate) const PERMISSION_FIELDS: &str =
    "nextPageToken,permissions(id,type,role,allowFileDiscovery,domain,deleted,view,expirationTime,permissionDetails(inherited,inheritedFrom,permissionType,role))";
pub(crate) const EXPORT_LIMIT: u64 = 10_000_000;

#[derive(Deserialize)]
pub(crate) struct About {
    pub user: User,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct User {
    pub permission_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StartPage {
    pub start_page_token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FilePage {
    pub next_page_token: Option<String>,
    #[serde(default)]
    pub incomplete_search: bool,
    #[serde(default)]
    pub files: Vec<File>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FeedPage {
    pub next_page_token: Option<String>,
    pub new_start_page_token: Option<String>,
    #[serde(default)]
    pub changes: Vec<Change>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Change {
    pub change_type: String,
    pub file_id: Option<String>,
    pub drive_id: Option<String>,
    #[serde(default)]
    pub removed: bool,
    pub file: Option<File>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct File {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    #[serde(default)]
    pub parents: Vec<String>,
    pub drive_id: Option<String>,
    #[serde(default)]
    pub trashed: bool,
    pub version: Option<String>,
    pub head_revision_id: Option<String>,
    pub md5_checksum: Option<String>,
    pub sha256_checksum: Option<String>,
    pub size: Option<String>,
    pub modified_time: Option<DateTime<Utc>>,
    pub capabilities: Option<Capabilities>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Capabilities {
    pub can_download: bool,
}

impl File {
    pub fn version(&self) -> Result<String> {
        let version = self
            .version
            .as_ref()
            .filter(|s| s.parse::<u64>().is_ok())
            .ok_or(DocError::VersionChanged)?;
        if let Some(revision) = &self.head_revision_id {
            check_id(revision)?;
            return Ok(format!("{version}:{revision}"));
        }
        Ok(version.clone())
    }

    pub fn size(&self) -> Result<Option<u64>> {
        self.size
            .as_ref()
            .map(|s| s.parse().map_err(|_| DocError::Invalid))
            .transpose()
    }

    pub fn can_download(&self) -> bool {
        self.capabilities
            .as_ref()
            .is_some_and(|caps| caps.can_download)
    }

    pub fn check_digest(&self, bytes: &[u8]) -> Result<()> {
        let matches = if let Some(expected) = &self.sha256_checksum {
            expected.eq_ignore_ascii_case(&hex::encode(Sha256::digest(bytes)))
        } else if let Some(expected) = &self.md5_checksum {
            expected.eq_ignore_ascii_case(&hex::encode(Md5::digest(bytes)))
        } else {
            false
        };
        if matches {
            Ok(())
        } else {
            Err(DocError::VersionChanged)
        }
    }
}

pub(crate) fn export_type(media: &str) -> Result<Option<&'static str>> {
    let target = match media {
        "application/vnd.google-apps.document" => {
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        }
        "application/vnd.google-apps.spreadsheet" => {
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        }
        "application/vnd.google-apps.presentation" => {
            "application/vnd.openxmlformats-officedocument.presentationml.presentation"
        }
        native if native.starts_with("application/vnd.google-apps.") => {
            return Err(DocError::UnsupportedMedia)
        }
        binary if binary.contains('/') => return Ok(None),
        _ => return Err(DocError::Invalid),
    };
    Ok(Some(target))
}

pub(crate) fn check_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 1024
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(DocError::Invalid);
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PermissionPage {
    pub next_page_token: Option<String>,
    #[serde(default)]
    pub permissions: Vec<Permission>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Permission {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    role: String,
    #[serde(default)]
    deleted: bool,
    allow_file_discovery: Option<bool>,
    domain: Option<String>,
    view: Option<String>,
    expiration_time: Option<DateTime<Utc>>,
    #[serde(default)]
    permission_details: Vec<PermissionDetail>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PermissionDetail {
    role: String,
    inherited: bool,
    inherited_from: Option<String>,
}

fn read_role(role: &str) -> bool {
    matches!(
        role,
        "owner" | "organizer" | "fileOrganizer" | "writer" | "commenter" | "reader"
    )
}

impl Permission {
    pub fn principal(self, now: DateTime<Utc>) -> Result<Option<ReadPrincipal>> {
        if self.deleted
            || self.view.is_some()
            || self.expiration_time.is_some_and(|end| end <= now)
            || !read_role(&self.role)
        {
            return Ok(None);
        }
        if !self.permission_details.is_empty() {
            let mut effective_read = false;
            for detail in &self.permission_details {
                if detail.inherited {
                    if let Some(parent) = &detail.inherited_from {
                        check_id(parent)?;
                    }
                }
                effective_read |= read_role(&detail.role);
            }
            if !effective_read {
                return Ok(None);
            }
        }
        check_id(&self.id)?;
        let (kind, id) = match self.kind.as_str() {
            "user" => (PrincipalKind::User, self.id),
            "group" => (PrincipalKind::Group, self.id),
            "anyone" if self.allow_file_discovery == Some(true) => (PrincipalKind::Anyone, self.id),
            "anyone" => (PrincipalKind::Link, format!("anyone:{}", self.id)),
            "domain" if self.allow_file_discovery == Some(false) => {
                let domain = self
                    .domain
                    .filter(|domain| {
                        !domain.is_empty()
                            && domain.bytes().all(|byte| {
                                byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-')
                            })
                    })
                    .ok_or(DocError::Invalid)?;
                (
                    PrincipalKind::Link,
                    format!("domain:{}:{}", domain.to_ascii_lowercase(), self.id),
                )
            }
            // The foundation has no principal kind for a discoverable domain grant.
            _ => return Ok(None),
        };
        Ok(Some(ReadPrincipal { kind, id }))
    }
}
