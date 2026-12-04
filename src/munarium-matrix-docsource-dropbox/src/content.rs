// SPDX-License-Identifier: Apache-2.0

use chrono::{DateTime, Utc};
use munarium_matrix_docsource::{verify_version, DocError, DocumentRef, FetchedDocument, Result};
use reqwest::{header::CONTENT_TYPE, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::time::Instant;

use crate::{
    api::{read_bytes, result_header, Route},
    qualified_id, DropboxSource,
};

const OCTET_STREAM: &str = "application/octet-stream";

#[derive(Deserialize, Serialize)]
pub(crate) struct File {
    pub id: String,
    pub path_lower: Option<String>,
    pub rev: String,
    pub size: u64,
    pub server_modified: DateTime<Utc>,
    #[serde(default = "downloadable")]
    is_downloadable: bool,
    export_info: Option<ExportInfo>,
    pub sharing_info: Option<SharingInfo>,
    #[serde(default, deserialize_with = "is_present")]
    symlink_info: bool,
}

fn downloadable() -> bool {
    true
}

fn is_present<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<bool, D::Error> {
    // The target can point outside the configured folder. Retain only the
    // fact that Dropbox identified this item as a symlink.
    Option::<serde::de::IgnoredAny>::deserialize(d).map(|value| value.is_some())
}

#[derive(Deserialize, Serialize)]
struct ExportInfo {
    export_as: Option<String>,
    export_options: Option<Vec<String>>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct SharingInfo {
    pub parent_shared_folder_id: String,
}

#[derive(Deserialize)]
struct ExportResult {
    file_metadata: File,
    export_metadata: ExportMetadata,
}

#[derive(Deserialize)]
struct ExportMetadata {
    name: String,
    size: u64,
    paper_revision: Option<i64>,
}

#[derive(Clone, Copy)]
struct Format {
    extension: &'static str,
    media_type: &'static str,
}

const FORMATS: [Format; 4] = [
    Format {
        extension: "docx",
        media_type: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    },
    Format {
        extension: "xlsx",
        media_type: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    },
    Format {
        extension: "pptx",
        media_type: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    },
    Format {
        extension: "pdf",
        media_type: "application/pdf",
    },
];

impl File {
    pub fn path(&self) -> Result<&str> {
        self.path_lower.as_deref().ok_or(DocError::Invalid)
    }

    fn export(&self) -> Result<Option<(Format, bool)>> {
        if self.symlink_info {
            return Err(DocError::UnsupportedMedia);
        }
        if self.is_downloadable {
            return Ok(None);
        }
        let info = self
            .export_info
            .as_ref()
            .ok_or(DocError::UnsupportedMedia)?;
        let default = info
            .export_as
            .as_deref()
            .filter(|default| !default.is_empty())
            .ok_or(DocError::UnsupportedMedia)?;
        if let Some(format) = FORMATS.iter().find(|format| format.extension == default) {
            return Ok(Some((*format, false)));
        }
        FORMATS
            .iter()
            .find(|format| {
                info.export_options
                    .as_ref()
                    .is_some_and(|options| options.iter().any(|option| option == format.extension))
            })
            .map(|format| Some((*format, true)))
            .ok_or(DocError::UnsupportedMedia)
    }

    fn valid_revision(&self) -> bool {
        self.rev.len() >= 9
            && self
                .rev
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }
}

impl DropboxSource {
    pub(crate) async fn describe(&self, file: &File, deadline: Instant) -> Result<DocumentRef> {
        let path = self.logical_path(file.path()?)?;
        if !qualified_id(&file.id, "id:") || !file.valid_revision() {
            return Err(DocError::Invalid);
        }
        let export = file.export()?;
        let mut version = file.rev.clone();
        if let Some((format, explicit)) = export {
            if extension(path.as_str()) == "paper" {
                // Paper's live revision can advance before the filesystem rev.
                let (_, metadata) = self
                    .export_response(file, format, explicit, deadline)
                    .await?;
                version = export_version(&metadata, true)?;
            }
        }
        Ok(DocumentRef {
            id: file.id.clone(),
            scope: self.scope.clone(),
            version,
            size: export.is_none().then_some(file.size),
            media_type: media_type(path.as_str()).into(),
            path,
            modified_at: file.server_modified,
            read_principals: Vec::new(),
            export_media_type: export.map(|(format, _)| format.media_type.into()),
        })
    }

    pub(crate) async fn metadata(&self, path: &str, deadline: Instant) -> Result<Option<File>> {
        let entry: crate::changes::Entry = match self
            .api
            .rpc(Route::Metadata, json!({"path": path}), deadline)
            .await
        {
            Ok(entry) => entry,
            Err(error) if error.is_conflict("path", Some("not_found")) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        match entry {
            crate::changes::Entry::File(file) if file.path()? == path => Ok(Some(file)),
            crate::changes::Entry::File(_) => Err(DocError::OutOfScope),
            _ => Ok(None),
        }
    }

    pub(crate) async fn content(
        &self,
        item: &DocumentRef,
        max_bytes: u64,
        deadline: Instant,
    ) -> Result<FetchedDocument> {
        if item.scope != self.scope || !qualified_id(&item.id, "id:") {
            return Err(DocError::OutOfScope);
        }
        if item.size.is_some_and(|size| size > max_bytes) {
            return Err(DocError::TooLarge);
        }
        let path = self.full_path(&item.path)?;
        let file = self
            .metadata(&path, deadline)
            .await?
            .ok_or(DocError::OutOfScope)?;
        if file.id != item.id {
            return Err(DocError::OutOfScope);
        }
        let media = media_type(item.path.as_str());
        if media != item.media_type {
            return Err(DocError::UnsupportedMedia);
        }
        let (response, version, size, observed_media) =
            if let Some((format, explicit)) = file.export()? {
                if item.export_media_type.as_deref() != Some(format.media_type) {
                    return Err(DocError::UnsupportedMedia);
                }
                let (response, metadata) = self
                    .export_response(&file, format, explicit, deadline)
                    .await?;
                let version = export_version(&metadata, extension(&path) == "paper")?;
                (
                    response,
                    version,
                    metadata.export_metadata.size,
                    format.media_type,
                )
            } else {
                if item.export_media_type.is_some() {
                    return Err(DocError::UnsupportedMedia);
                }
                let rev = &item.version;
                if rev.len() < 9
                    || !rev
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err(DocError::VersionChanged);
                }
                let response = self
                    .api
                    .call(
                        Route::Download,
                        json!({"path": format!("rev:{rev}")}),
                        deadline,
                    )
                    .await
                    .map_err(content_error)?;
                let observed: File = result_header(&response)?;
                verify_identity(&file, &observed)?;
                (response, observed.rev, observed.size, media)
            };
        verify_version(&item.version, &version)?;
        if size > max_bytes {
            return Err(DocError::TooLarge);
        }
        if item.size.is_some_and(|expected| expected != size) {
            return Err(DocError::VersionChanged);
        }
        verify_media(&response, observed_media)?;
        let bytes = read_bytes(response, max_bytes).await?;
        if bytes.len() as u64 != size {
            return Err(DocError::Invalid);
        }
        // A revision locator is independent of its path. Recheck the scoped
        // path after the download in case the file moved while it was read.
        if item.export_media_type.is_none()
            && self
                .metadata(&path, deadline)
                .await?
                .is_none_or(|current| current.id != item.id)
        {
            return Err(DocError::OutOfScope);
        }
        let fetched = FetchedDocument {
            bytes,
            media_type: observed_media.into(),
            version,
        };
        fetched.validate(item, max_bytes)?;
        Ok(fetched)
    }

    async fn export_response(
        &self,
        file: &File,
        format: Format,
        explicit: bool,
        deadline: Instant,
    ) -> Result<(Response, ExportResult)> {
        let mut args = json!({"path": file.path()?});
        if explicit {
            args["export_format"] = json!(format.extension);
        }
        let response = self
            .api
            .call(Route::Export, args, deadline)
            .await
            .map_err(content_error)?;
        let metadata: ExportResult = result_header(&response)?;
        verify_identity(file, &metadata.file_metadata)?;
        if !extension(&metadata.export_metadata.name).eq_ignore_ascii_case(format.extension) {
            return Err(DocError::UnsupportedMedia);
        }
        Ok((response, metadata))
    }
}

fn content_error(error: crate::api::ApiError) -> DocError {
    if error.is_conflict("path", Some("not_found")) {
        DocError::VersionChanged
    } else if error.is_conflict("retry_error", None) {
        DocError::Unavailable
    } else if error.is_conflict("unsupported_file", None)
        || error.is_conflict("non_exportable", None)
        || error.is_conflict("invalid_export_format", None)
    {
        DocError::UnsupportedMedia
    } else {
        error.into()
    }
}

fn verify_identity(expected: &File, observed: &File) -> Result<()> {
    if expected.id != observed.id || expected.path()? != observed.path()? {
        return Err(DocError::OutOfScope);
    }
    Ok(())
}

fn export_version(metadata: &ExportResult, paper: bool) -> Result<String> {
    if !metadata.file_metadata.valid_revision() {
        return Err(DocError::VersionChanged);
    }
    if paper {
        let revision = metadata
            .export_metadata
            .paper_revision
            .ok_or(DocError::VersionChanged)?;
        Ok(format!("{}:paper:{revision}", metadata.file_metadata.rev))
    } else {
        Ok(metadata.file_metadata.rev.clone())
    }
}

fn verify_media(response: &Response, expected: &str) -> Result<()> {
    if let Some(content_type) = response.headers().get(CONTENT_TYPE) {
        let content_type = content_type.to_str().map_err(|_| DocError::Invalid)?;
        let media = content_type.split(';').next().unwrap_or_default().trim();
        if expected != OCTET_STREAM
            && !media.eq_ignore_ascii_case(OCTET_STREAM)
            && !media.eq_ignore_ascii_case(expected)
        {
            return Err(DocError::UnsupportedMedia);
        }
    }
    Ok(())
}

fn extension(path: &str) -> &str {
    path.rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map_or("", |(_, extension)| extension)
}

fn media_type(path: &str) -> &'static str {
    let extension = extension(path);
    if let Some(format) = FORMATS.iter().find(|format| extension == format.extension) {
        return format.media_type;
    }
    match extension {
        "txt" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gdoc" => "application/vnd.google-apps.document",
        "gsheet" => "application/vnd.google-apps.spreadsheet",
        "gslides" => "application/vnd.google-apps.presentation",
        _ => OCTET_STREAM,
    }
}
