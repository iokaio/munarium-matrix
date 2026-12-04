// SPDX-License-Identifier: Apache-2.0
//! Read-only connectors for versioned bytes, paths, and source access grants.

#![forbid(unsafe_code)]

use std::{fmt, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use munarium_matrix_core::Refusal;
use serde::{Deserialize, Serialize};

pub mod http;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;

pub type Result<T> = std::result::Result<T, DocError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeDetection {
    FeedWithDeletions,
    /// Only compare sets after an authoritative, uninterrupted enumeration.
    FullEnumeration,
    /// No deletion detection, even if incremental upserts are available.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AclSupport {
    None,
    PerItem,
    Inherited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocCapabilities {
    pub change_detection: ChangeDetection,
    pub acl_support: AclSupport,
    pub native_export: bool,
    pub version_pinning: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocPosture {
    pub identity: String,
    pub granted_scopes: Vec<String>,
    pub read_only_proven: bool,
    /// Safe diagnostic, required when `read_only_proven` is false.
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocLimits {
    pub max_items: usize,
    pub max_bytes: u64,
    pub timeout: Duration,
}

/// A Server-compatible relative source path. Every construction path validates it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LogicalPath(String);

impl LogicalPath {
    pub fn new(path: impl Into<String>) -> Result<Self> {
        Self::try_from(path.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for LogicalPath {
    type Error = DocError;

    fn try_from(path: String) -> Result<Self> {
        let drive = path
            .as_bytes()
            .get(..2)
            .is_some_and(|prefix| prefix[0].is_ascii_alphabetic() && prefix[1] == b':');
        if path.len() > 1024
            || path.contains(['\\', '\0'])
            || drive
            || path.starts_with("evidence/")
            || path.split('/').any(|part| matches!(part, "" | "." | ".."))
        {
            return Err(DocError::Invalid);
        }
        Ok(Self(path))
    }
}

impl From<LogicalPath> for String {
    fn from(path: LogicalPath) -> Self {
        path.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    User,
    Group,
    Link,
    Anyone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadPrincipal {
    pub kind: PrincipalKind,
    /// Vendor-stable ID. Never a sharing URL or access secret.
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentRef {
    /// Stable within the configured source, including after moves.
    pub id: String,
    /// Canonical vendor scope ID that the connector independently verified.
    /// Bind identifiers and cursors to the tenant/site/account as applicable.
    pub scope: String,
    pub path: LogicalPath,
    pub version: String,
    /// Native exports may have unknown length before fetch.
    pub size: Option<u64>,
    pub media_type: String,
    pub modified_at: DateTime<Utc>,
    /// Empty means no proved readable principals. Never assume public access.
    pub read_principals: Vec<ReadPrincipal>,
    pub export_media_type: Option<String>,
}

impl DocumentRef {
    pub fn fetch_media_type(&self) -> &str {
        self.export_media_type
            .as_deref()
            .unwrap_or(&self.media_type)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DocChange {
    Upsert {
        item: DocumentRef,
    },
    Delete {
        id: String,
        scope: String,
    },
    /// The item carries the complete post-change set of known read grants.
    AccessChanged {
        item: DocumentRef,
    },
    Moved {
        item: DocumentRef,
        old_path: LogicalPath,
    },
}

/// Connector-owned position. Persist it intact and bind it to the source
/// configuration. It may contain opaque vendor pagination state, never a
/// bearer token, signed download URL or other credential.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Cursor(String);

impl Cursor {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Cursor([redacted])")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocSkip {
    /// Supply the stable ID when known so coverage can account for the item.
    pub id: Option<String>,
    pub reason: DocError,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangePage {
    pub changes: Vec<DocChange>,
    pub skipped: Vec<DocSkip>,
    /// Durable resume point after applying the entire page, even when `more`
    /// is false. It can be absent only after a terminal, restartable snapshot.
    pub next_cursor: Option<Cursor>,
    pub more: bool,
}

impl ChangePage {
    pub fn validate(&self, previous: Option<&Cursor>, max_items: usize) -> Result<()> {
        if self.changes.len().saturating_add(self.skipped.len()) > max_items
            || (self.more && (self.next_cursor.is_none() || self.next_cursor.as_ref() == previous))
        {
            return Err(DocError::Invalid);
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct FetchedDocument {
    pub bytes: Vec<u8>,
    pub media_type: String,
    /// The version actually served, proved with a conditional request or the
    /// response's version marker. A preflight read alone cannot prove this.
    pub version: String,
}

impl fmt::Debug for FetchedDocument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FetchedDocument")
            .field("byte_count", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

impl FetchedDocument {
    pub fn validate(&self, item: &DocumentRef, max_bytes: u64) -> Result<()> {
        if self.bytes.len() as u64 > max_bytes {
            return Err(DocError::TooLarge);
        }
        verify_version(&item.version, &self.version)?;
        if self.media_type != item.fetch_media_type() {
            return Err(DocError::UnsupportedMedia);
        }
        Ok(())
    }
}

pub fn verify_version(expected: &str, observed: &str) -> Result<()> {
    if expected.is_empty() || expected != observed {
        return Err(DocError::VersionChanged);
    }
    Ok(())
}

/// Closed reasons with fixed redacted diagnostics. Never embed a vendor
/// response, request URL, authorization header or dynamic error string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DocError {
    #[error("document source denied the request")]
    Denied,
    #[error("document source is throttling requests")]
    Throttled { retry_after: Duration },
    #[error("document source is temporarily unavailable")]
    Unavailable,
    #[error("invalid document source request or response")]
    Invalid,
    #[error("document exceeds its byte limit")]
    TooLarge,
    #[error("document source request is outside the configured scope")]
    OutOfScope,
    #[error("document media type is unsupported")]
    UnsupportedMedia,
    #[error("the listed document version could not be pinned")]
    VersionChanged,
}

impl DocError {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::Throttled { .. } => "throttled",
            Self::Unavailable => "unavailable",
            Self::Invalid => "invalid",
            Self::TooLarge => "too_large",
            Self::OutOfScope => "out_of_scope",
            Self::UnsupportedMedia => "unsupported_media",
            Self::VersionChanged => "version_changed",
        }
    }

    pub fn to_refusal(self) -> Refusal {
        let message = self.to_string();
        match self {
            Self::Denied | Self::OutOfScope => Refusal::policy_denied(message),
            Self::Throttled { retry_after } => Refusal::source_unavailable(message)
                .with_retry_after(
                    retry_after
                        .as_secs()
                        .saturating_add(u64::from(retry_after.subsec_nanos() > 0)),
                ),
            Self::Unavailable => Refusal::source_unavailable(message),
            Self::Invalid => Refusal::invalid("invalid_asset", message),
            Self::TooLarge => Refusal::result_too_large(message),
            Self::UnsupportedMedia => Refusal::not_covered(message),
            Self::VersionChanged => Refusal::source_stale(message),
        }
    }
}

#[async_trait]
pub trait DocumentSource: Send + Sync {
    fn kind(&self) -> &'static str;
    fn connector_version(&self) -> &'static str;
    fn capabilities(&self) -> DocCapabilities;

    async fn probe(&self) -> Result<DocPosture>;

    /// Fail a partial page as a unit. Emit a deletion by set difference only
    /// after completing a full, authoritative scan of the same scope.
    async fn list_changes(&self, cursor: Option<&Cursor>, limits: DocLimits) -> Result<ChangePage>;

    /// Enforce scope, version, media and byte ceilings before returning bytes.
    /// Check the complete stream, including when Content-Length is absent.
    async fn fetch(&self, item: &DocumentRef, limits: DocLimits) -> Result<FetchedDocument>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetched_bytes_must_match_the_pinned_version_and_export_type() {
        let item = DocumentRef {
            id: "fictional-report".into(),
            scope: "test-site".into(),
            path: LogicalPath::new("report.doc").unwrap(),
            version: "v1".into(),
            size: None,
            media_type: "application/x-native".into(),
            modified_at: Utc::now(),
            read_principals: Vec::new(),
            export_media_type: Some("application/pdf".into()),
        };
        let mut fetched = FetchedDocument {
            bytes: vec![1, 2],
            media_type: "application/pdf".into(),
            version: "v2".into(),
        };
        assert_eq!(fetched.validate(&item, 2), Err(DocError::VersionChanged));
        fetched.version = item.version.clone();
        assert_eq!(fetched.validate(&item, 1), Err(DocError::TooLarge));
        fetched.media_type.clone_from(&item.media_type);
        assert_eq!(fetched.validate(&item, 2), Err(DocError::UnsupportedMedia));
        fetched.media_type = "application/pdf".into();
        assert!(fetched.validate(&item, 2).is_ok());
    }

    #[test]
    fn path_validation_also_runs_on_deserialization() {
        for path in [
            "",
            "/absolute",
            "a\\b",
            "a\0b",
            "C:relative",
            "c:/root",
            "a//b",
            "a/./b",
            "a/../b",
            "a/",
            "evidence/a",
        ] {
            assert_eq!(LogicalPath::new(path), Err(DocError::Invalid));
            assert!(serde_json::from_value::<LogicalPath>(serde_json::json!(path)).is_err());
        }
        assert!(LogicalPath::new("café/attachment.pdf").is_ok());
        assert!(LogicalPath::new("é".repeat(512)).is_ok());
        assert_eq!(LogicalPath::new("é".repeat(513)), Err(DocError::Invalid));
    }
}
