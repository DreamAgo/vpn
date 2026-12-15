//! SQLite 实现的转发目标 IP 黑名单仓储。

use std::collections::HashMap;

use chrono::Utc;
use sqlx::SqlitePool;
use vpn_api_types::blacklist::BlacklistAllowedUserDto;
use vpn_core::{AppError, Result};

use crate::middleware::audit_context;

#[derive(Debug, Clone)]
pub struct ForwardBlacklistRow {
    pub id: String,
    pub cidr: String,
    pub description: String,
    pub enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

type RuleTuple = (String, String, String, i64, i64, i64);

impl From<RuleTuple> for ForwardBlacklistRow {
    fn from(r: RuleTuple) -> Self {
        Self {
            id: r.0,
            cidr: r.1,
            description: r.2,
            enabled: r.3 != 0,
            created_at: r.4,
            updated_at: r.5,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SqliteForwardBlacklistRepository {
    pool: SqlitePool,
}

impl SqliteForwardBlacklistRepository {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn list_with_allowed_users(
        &self,
    ) -> Result<Vec<(ForwardBlacklistRow, Vec<BlacklistAllowedUserDto>)>> {
        let rows: Vec<RuleTuple> = sqlx::query_as(
            "SELECT id, cidr, description, enabled, created_at, updated_at
               FROM forward_ip_blacklist
              ORDER BY created_at DESC, cidr ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;

        let exemptions: Vec<(String, String, String, String, String)> = sqlx::query_as(
            r#"SELECT ex.rule_id, u.id, u.username, u.email, u.status
                 FROM forward_ip_blacklist_exemptions ex
                 JOIN users u ON u.id = ex.user_id
                ORDER BY u.username ASC"#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;

        let mut users_by_rule: HashMap<String, Vec<BlacklistAllowedUserDto>> = HashMap::new();
        for (rule_id, id, username, email, status) in exemptions {
            users_by_rule
                .entry(rule_id)
                .or_default()
                .push(BlacklistAllowedUserDto {
                    id,
                    username,
                    email,
                    status,
                });
        }

        Ok(rows
            .into_iter()
            .map(ForwardBlacklistRow::from)
            .map(|row| {
                let allowed = users_by_rule.remove(&row.id).unwrap_or_default();
                (row, allowed)
            })
            .collect())
    }

    pub async fn get_with_allowed_users(
        &self,
        id: &str,
    ) -> Result<Option<(ForwardBlacklistRow, Vec<BlacklistAllowedUserDto>)>> {
        let row: Option<RuleTuple> = sqlx::query_as(
            "SELECT id, cidr, description, enabled, created_at, updated_at
               FROM forward_ip_blacklist
              WHERE id = ?1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        let Some(row) = row.map(ForwardBlacklistRow::from) else {
            return Ok(None);
        };
        let allowed = self.allowed_users_for_rule(id).await?;
        Ok(Some((row, allowed)))
    }

    pub async fn insert(
        &self,
        id: &str,
        cidr: &str,
        description: &str,
        enabled: bool,
        allowed_user_ids: &[String],
    ) -> Result<(ForwardBlacklistRow, Vec<BlacklistAllowedUserDto>)> {
        let (mut tx, audit_before) =
            audit_context::begin(&self.pool, "forward_ip_blacklist", id).await?;
        validate_users_exist(&mut tx, allowed_user_ids).await?;

        let now = Utc::now().timestamp_millis();
        let res = sqlx::query(
            r#"INSERT INTO forward_ip_blacklist (id, cidr, description, enabled, created_at, updated_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?5)"#,
        )
        .bind(id)
        .bind(cidr)
        .bind(description)
        .bind(if enabled { 1_i64 } else { 0_i64 })
        .bind(now)
        .execute(&mut *tx)
        .await;
        if let Err(e) = res {
            return Err(map_write_err(e, cidr));
        }

        for user_id in allowed_user_ids {
            sqlx::query(
                "INSERT INTO forward_ip_blacklist_exemptions (rule_id, user_id) VALUES (?1, ?2)",
            )
            .bind(id)
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        }

        audit_context::finish(tx, "forward_ip_blacklist", id, audit_before).await?;
        self.get_with_allowed_users(id)
            .await?
            .ok_or_else(|| AppError::ResourceNotFound(format!("转发黑名单规则不存在: {id}")))
    }

    pub async fn update(
        &self,
        id: &str,
        cidr: Option<&str>,
        description: Option<&str>,
        enabled: Option<bool>,
        allowed_user_ids: Option<&[String]>,
    ) -> Result<(ForwardBlacklistRow, Vec<BlacklistAllowedUserDto>)> {
        let (mut tx, audit_before) =
            audit_context::begin(&self.pool, "forward_ip_blacklist", id).await?;

        let exists: Option<(i64,)> =
            sqlx::query_as("SELECT 1 FROM forward_ip_blacklist WHERE id = ?1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
        if exists.is_none() {
            return Err(AppError::ResourceNotFound(format!(
                "转发黑名单规则不存在: {id}"
            )));
        }

        if let Some(user_ids) = allowed_user_ids {
            validate_users_exist(&mut tx, user_ids).await?;
        }

        let now = Utc::now().timestamp_millis();
        let res = sqlx::query(
            r#"UPDATE forward_ip_blacklist
                  SET cidr = COALESCE(?1, cidr),
                      description = COALESCE(?2, description),
                      enabled = COALESCE(?3, enabled),
                      updated_at = ?4
                WHERE id = ?5"#,
        )
        .bind(cidr)
        .bind(description)
        .bind(enabled.map(|v| if v { 1_i64 } else { 0_i64 }))
        .bind(now)
        .bind(id)
        .execute(&mut *tx)
        .await;
        if let Err(e) = res {
            return Err(map_write_err(e, cidr.unwrap_or("")));
        }

        if let Some(user_ids) = allowed_user_ids {
            sqlx::query("DELETE FROM forward_ip_blacklist_exemptions WHERE rule_id = ?1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            for user_id in user_ids {
                sqlx::query(
                    "INSERT INTO forward_ip_blacklist_exemptions (rule_id, user_id) VALUES (?1, ?2)",
                )
                .bind(id)
                .bind(user_id)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            }
        }

        audit_context::finish(tx, "forward_ip_blacklist", id, audit_before).await?;
        self.get_with_allowed_users(id)
            .await?
            .ok_or_else(|| AppError::ResourceNotFound(format!("转发黑名单规则不存在: {id}")))
    }

    pub async fn delete(&self, id: &str) -> Result<u64> {
        let (mut tx, audit_before) =
            audit_context::begin(&self.pool, "forward_ip_blacklist", id).await?;
        sqlx::query("DELETE FROM forward_ip_blacklist_exemptions WHERE rule_id = ?1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let res = sqlx::query("DELETE FROM forward_ip_blacklist WHERE id = ?1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        audit_context::finish(tx, "forward_ip_blacklist", id, audit_before).await?;
        Ok(res.rows_affected())
    }

    async fn allowed_users_for_rule(&self, rule_id: &str) -> Result<Vec<BlacklistAllowedUserDto>> {
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            r#"SELECT u.id, u.username, u.email, u.status
                 FROM forward_ip_blacklist_exemptions ex
                 JOIN users u ON u.id = ex.user_id
                WHERE ex.rule_id = ?1
                ORDER BY u.username ASC"#,
        )
        .bind(rule_id)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        Ok(rows
            .into_iter()
            .map(|(id, username, email, status)| BlacklistAllowedUserDto {
                id,
                username,
                email,
                status,
            })
            .collect())
    }
}

async fn validate_users_exist(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    user_ids: &[String],
) -> Result<()> {
    for user_id in user_ids {
        let exists: Option<(i64,)> = sqlx::query_as("SELECT 1 FROM users WHERE id = ?1")
            .bind(user_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db)?;
        if exists.is_none() {
            return Err(AppError::Validation(format!("放行用户不存在: {user_id}")));
        }
    }
    Ok(())
}

fn db(e: sqlx::Error) -> AppError {
    AppError::Database(Box::new(e))
}

fn map_write_err(e: sqlx::Error, cidr: &str) -> AppError {
    if let sqlx::Error::Database(ref db_err) = e {
        if db_err.message().contains("UNIQUE") {
            return AppError::DuplicateResource(format!("黑名单目标已存在: {cidr}"));
        }
    }
    AppError::Database(Box::new(e))
}
