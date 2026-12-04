// SPDX-License-Identifier: Apache-2.0
//! Cursor, item state and operator denial events for document-source sync.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use munarium_matrix_types::dto::PendingDocumentDenial;
use sqlx::{Postgres, Transaction};

use crate::{new_id, MatrixStore, Result, StoreError};

#[derive(Clone, PartialEq, Eq)]
pub struct DocumentSourceKey {
    pub tenant: String,
    pub asset_ref: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DocumentItemState {
    pub path: String,
    pub version: String,
    pub content_hash: Option<String>,
    pub mapped_class: Option<String>,
    pub server_path: Option<String>,
    pub generation: i64,
}

#[derive(Debug)]
pub struct DocumentDenial {
    pub item_id: String,
    pub reason: &'static str,
    pub mapped_class: Option<String>,
    pub server_path: Option<String>,
}

#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentMeter {
    pub items: u64,
    pub bytes: u64,
    pub skips: BTreeMap<&'static str, u64>,
    pub latest_modified_at: Option<DateTime<Utc>>,
}

/// Serialize workers for one tenant and asset version through row locking.
/// Dropping an unfinished page rolls back the cursor and all local changes.
pub struct DocumentPage {
    tx: Transaction<'static, Postgres>,
    key: DocumentSourceKey,
    cursor: Option<String>,
}

impl MatrixStore {
    pub async fn begin_document_page(&self, key: &DocumentSourceKey) -> Result<DocumentPage> {
        let mut tx = self.pool().begin().await?;
        sqlx::query(
            "INSERT INTO matrix.document_source_cursors (tenant_id, asset_ref)
             VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(&key.tenant)
        .bind(&key.asset_ref)
        .execute(&mut *tx)
        .await?;
        let cursor: Option<String> = sqlx::query_scalar(
            "SELECT cursor FROM matrix.document_source_cursors
             WHERE tenant_id = $1 AND asset_ref = $2 FOR UPDATE",
        )
        .bind(&key.tenant)
        .bind(&key.asset_ref)
        .fetch_one(&mut *tx)
        .await?;
        Ok(DocumentPage {
            tx,
            key: key.clone(),
            cursor,
        })
    }

    pub async fn list_document_denials(
        &self,
        tenant: &str,
        after: &str,
        limit: i64,
    ) -> Result<Vec<PendingDocumentDenial>> {
        type Row = (
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            DateTime<Utc>,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id, asset_ref, item_id, reason, mapped_class, server_path, observed_at
             FROM matrix.document_source_denials
             WHERE tenant_id = $1 AND id > $2 AND acknowledged_at IS NULL
             ORDER BY id LIMIT $3",
        )
        .bind(tenant)
        .bind(after)
        .bind(limit)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(id, asset_ref, item_id, reason, mapped_class, server_path, observed_at)| {
                    PendingDocumentDenial {
                        id,
                        asset_ref,
                        item_id,
                        reason,
                        mapped_class,
                        server_path,
                        observed_at,
                    }
                },
            )
            .collect())
    }

    /// Tenant-scoped and retryable. The original acknowledgment time survives replay.
    pub async fn acknowledge_document_denial(&self, tenant: &str, id: &str) -> Result<()> {
        let affected = sqlx::query(
            "UPDATE matrix.document_source_denials
             SET acknowledged_at = COALESCE(acknowledged_at, now())
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant)
        .bind(id)
        .execute(self.pool())
        .await?
        .rows_affected();
        if affected == 0 {
            return Err(StoreError::NotFound {
                kind: "document denial",
                id: id.into(),
            });
        }
        Ok(())
    }
}

impl DocumentPage {
    pub fn cursor(&self) -> Option<&str> {
        self.cursor.as_deref()
    }

    pub async fn item(&mut self, id: &str) -> Result<Option<DocumentItemState>> {
        Ok(sqlx::query_as(
            "SELECT path, version, content_hash, mapped_class, server_path, generation
             FROM matrix.document_source_items WHERE tenant_id = $1 AND asset_ref = $2 AND item_id = $3",
        )
        .bind(&self.key.tenant)
        .bind(&self.key.asset_ref)
        .bind(id)
        .fetch_optional(&mut *self.tx)
        .await?)
    }

    pub async fn commit(
        mut self,
        cursor: Option<&str>,
        items: &BTreeMap<String, DocumentItemState>,
        denials: &[DocumentDenial],
        meter: &DocumentMeter,
    ) -> Result<()> {
        for (id, item) in items {
            sqlx::query(
                "INSERT INTO matrix.document_source_items
                    (tenant_id, asset_ref, item_id, path, version, content_hash, mapped_class,
                     server_path, generation)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
                 ON CONFLICT (tenant_id, asset_ref, item_id) DO UPDATE SET
                     path = EXCLUDED.path, version = EXCLUDED.version, content_hash = EXCLUDED.content_hash,
                     mapped_class = EXCLUDED.mapped_class, server_path = EXCLUDED.server_path,
                     generation = EXCLUDED.generation",
            )
            .bind(&self.key.tenant)
            .bind(&self.key.asset_ref)
            .bind(id)
            .bind(&item.path)
            .bind(&item.version)
            .bind(&item.content_hash)
            .bind(&item.mapped_class)
            .bind(&item.server_path)
            .bind(item.generation)
            .execute(&mut *self.tx)
            .await?;
        }

        for denial in denials {
            sqlx::query(
                "INSERT INTO matrix.document_source_denials
                    (id, tenant_id, asset_ref, item_id, reason, mapped_class, server_path)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(new_id("ddn"))
            .bind(&self.key.tenant)
            .bind(&self.key.asset_ref)
            .bind(&denial.item_id)
            .bind(denial.reason)
            .bind(&denial.mapped_class)
            .bind(&denial.server_path)
            .execute(&mut *self.tx)
            .await?;
        }

        sqlx::query(
            "UPDATE matrix.document_source_cursors
             SET cursor = $3, items = items + $4, bytes = bytes + $5,
                 skips = (SELECT COALESCE(jsonb_object_agg(key, n), '{}') FROM (
                    SELECT key, sum(value::bigint) AS n
                    FROM (SELECT * FROM jsonb_each_text(skips)
                          UNION ALL SELECT * FROM jsonb_each_text($6)) AS counts
                    GROUP BY key) AS totals),
                 latest_modified_at = greatest(latest_modified_at, $7), updated_at = now()
             WHERE tenant_id = $1 AND asset_ref = $2",
        )
        .bind(&self.key.tenant)
        .bind(&self.key.asset_ref)
        .bind(cursor)
        .bind(meter.items as i64)
        .bind(meter.bytes as i64)
        .bind(sqlx::types::Json(&meter.skips))
        .bind(meter.latest_modified_at)
        .execute(&mut *self.tx)
        .await?;
        self.tx.commit().await?;
        Ok(())
    }
}
