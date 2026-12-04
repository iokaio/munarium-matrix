// SPDX-License-Identifier: Apache-2.0
use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use munarium_matrix_docsource::{DocError, PrincipalKind, ReadPrincipal, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use crate::{advance_marker, scan::MarkerPage, valid_id, BoxSource};

#[derive(Deserialize)]
pub(crate) struct SharedLink {
    url: String,
    effective_access: String,
    effective_permission: String,
    is_password_enabled: bool,
    unshared_at: Option<DateTime<Utc>>,
}

impl SharedLink {
    pub(crate) fn principal(&self) -> Option<ReadPrincipal> {
        let access = match self.effective_access.as_str() {
            "open" => "open",
            "company" => "company",
            "collaborators" => "collaborators",
            _ => return None,
        };
        if self.url.is_empty()
            || self.is_password_enabled
            || self.unshared_at.is_some_and(|time| time <= Utc::now())
            || !matches!(
                self.effective_permission.as_str(),
                "can_download" | "can_edit"
            )
        {
            return None;
        }
        // Box exposes no separate link ID. The URL conveys access and
        // must not enter a principal, cursor, diagnostic or redirect.
        let link_id = hex::encode(Sha256::digest(self.url.as_bytes()));
        Some(ReadPrincipal {
            kind: PrincipalKind::Link,
            id: format!("box:{access}:{link_id}"),
        })
    }
}

#[derive(Deserialize)]
pub(crate) struct Grantee {
    id: String,
    #[serde(rename = "type")]
    kind: String,
}

impl Grantee {
    pub(crate) fn principal(self) -> Result<ReadPrincipal> {
        let kind = match self.kind.as_str() {
            "user" => PrincipalKind::User,
            "group" => PrincipalKind::Group,
            _ => return Err(DocError::Invalid),
        };
        if !valid_id(&self.id) {
            return Err(DocError::Invalid);
        }
        Ok(ReadPrincipal { kind, id: self.id })
    }
}

#[derive(Deserialize)]
struct Collaboration {
    accessible_by: Option<Grantee>,
    item: Option<CollaborationItem>,
    role: String,
    status: String,
    expires_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
struct CollaborationItem {
    id: String,
    #[serde(rename = "type")]
    kind: String,
}

impl Collaboration {
    fn principal(self, kind: &str, id: &str) -> Result<Option<ReadPrincipal>> {
        if self.status != "accepted"
            || self.expires_at.is_some_and(|time| time <= Utc::now())
            || !matches!(
                self.role.as_str(),
                "owner" | "co-owner" | "editor" | "viewer" | "viewer uploader"
            )
        {
            return Ok(None);
        }
        // Attribute a grant to its origin. Inherited grants are collected
        // by separately reading the in-scope parent folders.
        if !self
            .item
            .is_some_and(|item| item.kind == kind && item.id == id)
        {
            return Ok(None);
        }
        self.accessible_by
            .ok_or(DocError::Invalid)?
            .principal()
            .map(Some)
    }
}

impl BoxSource {
    pub(crate) async fn collaborators(
        &self,
        kind: &str,
        id: &str,
        deadline: Instant,
    ) -> Result<Vec<ReadPrincipal>> {
        // Box's folder zero is the authenticated user's virtual root.
        if kind == "folder" && id == "0" {
            return Ok(Vec::new());
        }
        let fields = "item,accessible_by,role,status,expires_at";
        let path = format!("{kind}s/{id}/collaborations");
        let mut marker: Option<String> = None;
        let mut seen = BTreeSet::new();
        let mut grants = Vec::new();
        loop {
            // These endpoints expose marker pagination without a usemarker
            // query parameter in the reference and generated SDKs.
            let mut query = vec![("fields", fields), ("limit", "1000")];
            if let Some(marker) = &marker {
                query.push(("marker", marker));
            }
            let page: MarkerPage<Collaboration> = self.json(&path, &query, deadline).await?;
            page.verify_pagination()?;
            for entry in page.entries {
                grants.extend(entry.principal(kind, id)?);
            }
            marker = advance_marker(&mut seen, page.next_marker)?;
            if marker.is_none() {
                return Ok(grants);
            }
        }
    }
}

pub(crate) fn normalize(grants: &mut Vec<ReadPrincipal>) {
    grants.sort_unstable_by(|a, b| principal_key(a).cmp(&principal_key(b)));
    grants.dedup();
}

fn principal_key(principal: &ReadPrincipal) -> (u8, &str) {
    let kind = match principal.kind {
        PrincipalKind::User => 0,
        PrincipalKind::Group => 1,
        PrincipalKind::Link => 2,
        PrincipalKind::Anyone => 3,
    };
    (kind, &principal.id)
}
