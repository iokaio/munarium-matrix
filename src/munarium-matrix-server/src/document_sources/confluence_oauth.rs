// SPDX-License-Identifier: Apache-2.0
//! Durable, serialized exchange for a Confluence Cloud grant.

use std::time::Duration;

use munarium_matrix_docsource::{DocError, Result};
use munarium_matrix_docsource_confluence::{
    check_refresh_token, OAuthAccess, OAuthRefreshStore, OAuthRotation, OAuthSession,
    RefreshExchange,
};
use ring::{
    aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN},
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};

use crate::config::resolve_secret;

#[cfg(test)]
mod tests;

const DB_TIMEOUT: Duration = Duration::from_secs(5);
const LOCK_DEADLINE: Duration = Duration::from_secs(22);
const MAX_PLAINTEXT_BYTES: usize = 192 * 1024;

#[derive(Clone)]
pub(super) struct PostgresRefreshStore {
    pub pool: PgPool,
    pub tenant: String,
    pub asset_name: String,
    pub asset_version: i32,
    pub grant_id: String,
    pub key_id: String,
    pub initial_ref: String,
}

#[derive(sqlx::FromRow)]
struct TokenRow {
    key_id: String,
    grant_id: String,
    asset_version: i32,
    generation: i64,
    sealed_tokens: Option<Vec<u8>>,
}

#[derive(Serialize, Deserialize)]
struct Tokens {
    refresh: String,
    access: Option<OAuthAccess>,
}

#[async_trait::async_trait]
impl OAuthRefreshStore for PostgresRefreshStore {
    async fn refresh(
        &self,
        rejected_generation: Option<i64>,
        exchange: RefreshExchange,
    ) -> Result<OAuthSession> {
        let (tx, row) = tokio::time::timeout(LOCK_DEADLINE, self.lock_row())
            .await
            .map_err(|_| DocError::Unavailable)??;
        let key = self.key()?;
        let refresh = if let Some(sealed) = row.sealed_tokens {
            let tokens = self.open(&key, row.generation, sealed)?;
            if let Some(access) = tokens.access {
                if Some(row.generation) != rejected_generation && access.reusable() {
                    tokio::time::timeout(DB_TIMEOUT, tx.commit())
                        .await
                        .map_err(|_| DocError::Unavailable)?
                        .map_err(|_| DocError::Unavailable)?;
                    return Ok(OAuthSession {
                        generation: row.generation,
                        access,
                    });
                }
            }
            tokens.refresh
        } else {
            resolve_secret(&self.initial_ref).map_err(|_| DocError::Denied)?
        };
        check_refresh_token(&refresh)?;
        let next_generation = row.generation.checked_add(1).ok_or(DocError::Denied)?;

        // The caller's read deadline can expire while the provider rotates the
        // token. Once the exchange starts, keep the transaction alive through
        // persistence even if the caller drops its future.
        let store = self.clone();
        tokio::spawn(async move {
            let outcome = match exchange(refresh).await {
                Ok(rotation) => store.persist(tx, key, next_generation, rotation).await,
                Err(error) => Err(error),
            };
            if matches!(outcome, Err(DocError::OAuthRebootstrapRequired)) {
                tracing::warn!(
                    tenant = %store.tenant, asset = %store.asset_name,
                    "Confluence OAuth grant needs re-bootstrapping"
                );
            }
            outcome
        })
        .await
        .map_err(|_| DocError::OAuthRebootstrapRequired)?
    }
}

impl PostgresRefreshStore {
    async fn lock_row(&self) -> Result<(Transaction<'static, Postgres>, TokenRow)> {
        let mut tx = tokio::time::timeout(DB_TIMEOUT, self.pool.begin())
            .await
            .map_err(|_| DocError::Unavailable)?
            .map_err(|_| DocError::Unavailable)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx)
            .await
            .map_err(|_| DocError::Unavailable)?;
        sqlx::query(
            "SELECT set_config('lock_timeout', '21s', true),
                    set_config('statement_timeout', '22s', true),
                    set_config('idle_in_transaction_session_timeout', '25s', true),
                    set_config('synchronous_commit', 'on', true)",
        )
        .execute(&mut *tx)
        .await
        .map_err(|_| DocError::Unavailable)?;

        // Lock the asset before the token row, in the same order as apply and
        // physical deletion. Shared locks let replicas contend on the token row.
        let active: Option<i32> = sqlx::query_scalar(
            "SELECT version FROM matrix.assets AS asset
             WHERE tenant_id = $1 AND kind = 'DocumentSource' AND name = $2
               AND version = $3 AND status = 'active'
               AND NOT EXISTS (
                   SELECT 1 FROM matrix.assets AS newer
                   WHERE (newer.tenant_id, newer.kind, newer.name) =
                         (asset.tenant_id, asset.kind, asset.name)
                     AND newer.version > asset.version
               )
             FOR SHARE",
        )
        .bind(&self.tenant)
        .bind(&self.asset_name)
        .bind(self.asset_version)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| DocError::Unavailable)?;
        if active.is_none() {
            return Err(DocError::Denied);
        }

        let (row, bootstrapping) = match self.select_row(&mut tx).await? {
            Some(row) => (row, false),
            None => {
                // A concurrent bootstrap competes for the primary key. The
                // next statement sees the row committed by the winner.
                let inserted = sqlx::query(
                    "INSERT INTO matrix.confluence_oauth_tokens
                         (tenant_id, asset_name, asset_version, grant_id, key_id)
                     VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
                )
                .bind(&self.tenant)
                .bind(&self.asset_name)
                .bind(self.asset_version)
                .bind(&self.grant_id)
                .bind(&self.key_id)
                .execute(&mut *tx)
                .await
                .map_err(|_| DocError::Unavailable)?
                .rows_affected();
                let row = self
                    .select_row(&mut tx)
                    .await?
                    .ok_or(DocError::Unavailable)?;
                (row, inserted == 1)
            }
        };
        if row.key_id != self.key_id
            || row.grant_id != self.grant_id
            || row.asset_version != self.asset_version
            || (row.sealed_tokens.is_none() && !bootstrapping)
        {
            return Err(DocError::Denied);
        }
        Ok((tx, row))
    }

    async fn select_row(&self, tx: &mut Transaction<'_, Postgres>) -> Result<Option<TokenRow>> {
        sqlx::query_as(
            "SELECT key_id, grant_id, asset_version, generation, sealed_tokens
             FROM matrix.confluence_oauth_tokens
             WHERE tenant_id = $1 AND asset_name = $2 FOR UPDATE",
        )
        .bind(&self.tenant)
        .bind(&self.asset_name)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|_| DocError::Unavailable)
    }

    fn key(&self) -> Result<LessSafeKey> {
        let encoded = resolve_secret(&self.key_id).map_err(|_| DocError::Denied)?;
        let mut bytes = [0; 32];
        hex::decode_to_slice(encoded.trim(), &mut bytes).map_err(|_| DocError::Denied)?;
        UnboundKey::new(&AES_256_GCM, &bytes)
            .map(LessSafeKey::new)
            .map_err(|_| DocError::Denied)
    }

    fn associated_data(&self, generation: i64) -> String {
        format!(
            "confluence-oauth@1\0{}\0{}\0{}\0{}\0{generation}",
            self.tenant, self.asset_name, self.grant_id, self.key_id
        )
    }

    fn open(&self, key: &LessSafeKey, generation: i64, mut sealed: Vec<u8>) -> Result<Tokens> {
        let (nonce, ciphertext) = sealed
            .split_at_mut_checked(NONCE_LEN)
            .ok_or(DocError::Denied)?;
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| DocError::Denied)?;
        let plaintext = key
            .open_in_place(
                nonce,
                Aad::from(self.associated_data(generation)),
                ciphertext,
            )
            .map_err(|_| DocError::Denied)?;
        serde_json::from_slice(plaintext).map_err(|_| DocError::Denied)
    }

    fn seal(&self, key: &LessSafeKey, generation: i64, tokens: &Tokens) -> Result<Vec<u8>> {
        check_refresh_token(&tokens.refresh)?;
        let mut data = serde_json::to_vec(tokens).map_err(|_| DocError::Denied)?;
        if data.len() > MAX_PLAINTEXT_BYTES {
            return Err(DocError::Denied);
        }
        let mut nonce = [0; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| DocError::Unavailable)?;
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(self.associated_data(generation)),
            &mut data,
        )
        .map_err(|_| DocError::Unavailable)?;
        let mut sealed = Vec::with_capacity(nonce.len() + data.len());
        sealed.extend_from_slice(&nonce);
        sealed.append(&mut data);
        Ok(sealed)
    }

    async fn persist(
        &self,
        mut tx: Transaction<'static, Postgres>,
        key: LessSafeKey,
        generation: i64,
        rotation: OAuthRotation,
    ) -> Result<OAuthSession> {
        let recovery = DocError::OAuthRebootstrapRequired;
        let tokens = Tokens {
            refresh: rotation.refresh_token,
            access: rotation.access,
        };
        let sealed = self.seal(&key, generation, &tokens).map_err(|_| recovery)?;
        tokio::time::timeout(DB_TIMEOUT, async {
            let updated = sqlx::query(
                "UPDATE matrix.confluence_oauth_tokens
                 SET sealed_tokens = $3, generation = $4, updated_at = now()
                 WHERE tenant_id = $1 AND asset_name = $2 AND generation = $4 - 1",
            )
            .bind(&self.tenant)
            .bind(&self.asset_name)
            .bind(sealed)
            .bind(generation)
            .execute(&mut *tx)
            .await
            .map_err(|_| recovery)?;
            if updated.rows_affected() != 1 {
                return Err(recovery);
            }
            tx.commit().await.map_err(|_| recovery)
        })
        .await
        .map_err(|_| recovery)??;
        let access = tokens.access.ok_or(DocError::Denied)?;
        Ok(OAuthSession { generation, access })
    }
}
