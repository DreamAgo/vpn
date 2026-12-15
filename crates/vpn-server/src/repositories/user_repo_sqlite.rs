//! SQLite 实现的 UserRepository。

use crate::middleware::audit_context;
use chrono::Utc;
use sqlx::{QueryBuilder, Sqlite, SqlitePool};
use std::sync::Arc;
use tokio::sync::Mutex;
use vpn_core::{AppError, Result};

pub use super::SortDir;

/// 用户“最后在线时间”的 SQL 表达式：名下所有终端（任意状态，含已软删除）心跳时间的最大值。
///
/// 终端在线由心跳驱动（`peers.last_seen_at` 在每次心跳时刷新，离线扫描只改 status），
/// 因此取 `MAX(last_seen_at)` 即“最近一次在线”。从未上报心跳则为 NULL。
const LAST_ONLINE_AT_SQL: &str =
    "(SELECT MAX(p.last_seen_at) FROM peers p WHERE p.user_id = users.id)";

/// 用户列表查询过滤条件（已归一化：page/page_size 已套用默认值，order_by 已白名单校验）。
#[derive(Debug, Clone)]
pub struct UserListFilter {
    /// 模糊匹配 username / email，或精确匹配 id（None 表示不过滤）
    pub search: Option<String>,
    /// 状态筛选 "active" | "disabled"（None 表示不过滤）
    pub status: Option<String>,
    /// 角色 "admin" | "user"
    pub role: Option<String>,
    /// 所属分组 id；`Some("none")` 表示未分组
    pub group_id: Option<String>,
    /// 访问模式 legacy / approval_required
    pub access_mode: Option<String>,
    /// 审批授权：active / expired / none
    pub grant: Option<String>,
    /// 飞书绑定：bound / unbound
    pub feishu: Option<String>,
    /// 终端在线：online / offline
    pub presence: Option<String>,
    pub created_from: Option<i64>,
    pub created_to: Option<i64>,
    pub last_login_from: Option<i64>,
    pub last_login_to: Option<i64>,
    /// 只看从未登录
    pub never_logged_in: bool,
    /// 最后在线时间范围（名下终端 last_seen_at 的最大值，unix ms，含边界）
    pub last_online_from: Option<i64>,
    pub last_online_to: Option<i64>,
    /// 只看从未在线
    pub never_online: bool,
    /// 判断授权是否到期的当前时刻（unix ms）
    pub now_ms: i64,
    /// 排序列（已白名单校验，可安全拼接进 SQL）
    pub order_by: OrderByColumn,
    /// 排序方向（None 表示用排序列的默认方向）
    pub order_dir: Option<SortDir>,
    /// 1-based 页码
    pub page: u32,
    /// 每页条数
    pub page_size: u32,
}

impl Default for UserListFilter {
    fn default() -> Self {
        Self {
            search: None,
            status: None,
            role: None,
            group_id: None,
            access_mode: None,
            grant: None,
            feishu: None,
            presence: None,
            created_from: None,
            created_to: None,
            last_login_from: None,
            last_login_to: None,
            never_logged_in: false,
            last_online_from: None,
            last_online_to: None,
            never_online: false,
            now_ms: 0,
            order_by: OrderByColumn::CreatedAt,
            order_dir: None,
            page: 1,
            page_size: 20,
        }
    }
}

/// 允许的排序列（白名单，防 SQL 注入）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderByColumn {
    CreatedAt,
    Username,
    LastLoginAt,
    LastOnlineAt,
}

impl OrderByColumn {
    /// 从用户输入解析，非法值回退 CreatedAt。
    pub fn parse(input: Option<&str>) -> Self {
        match input {
            Some("username") => OrderByColumn::Username,
            Some("last_login_at") => OrderByColumn::LastLoginAt,
            Some("last_online_at") => OrderByColumn::LastOnlineAt,
            _ => OrderByColumn::CreatedAt,
        }
    }

    /// 对应的 SQL ORDER BY 子句（含方向；仅由白名单常量构成）。
    fn sql_clause(self, dir: Option<SortDir>) -> String {
        let (column, default_dir) = match self {
            OrderByColumn::CreatedAt => ("created_at", SortDir::Desc),
            OrderByColumn::Username => ("username", SortDir::Asc),
            OrderByColumn::LastLoginAt => ("last_login_at", SortDir::Desc),
            OrderByColumn::LastOnlineAt => (LAST_ONLINE_AT_SQL, SortDir::Desc),
        };
        let dir = dir.unwrap_or(default_dir);
        // NULL（从未登录/从未在线）始终排最后；id 作为稳定的次级排序键，保证翻页不重复/不漏。
        format!(
            "({column} IS NULL) ASC, {column} {dir}, id {dir}",
            dir = dir.sql()
        )
    }
}

/// 数据库行元组（与 SELECT 列顺序一致），仅用于内部反序列化。
type UserRowTuple = (
    String,
    String,
    String,
    String,
    String,
    String,
    i64,
    Option<i64>,
    i64,
    i64,
    i64,
    String,
    Option<String>,
);

impl From<UserRowTuple> for UserRow {
    fn from(r: UserRowTuple) -> Self {
        UserRow {
            id: r.0,
            username: r.1,
            email: r.2,
            password_hash: r.3,
            role: r.4,
            status: r.5,
            must_change_password: r.6 != 0,
            last_login_at: r.7,
            created_at: r.8,
            updated_at: r.9,
            max_devices: r.10,
            access_mode: r.11,
            // group_concat 结果：CSV 或 NULL（无任何组）→ 解析为 Vec。
            group_ids: r
                .12
                .map(|csv| {
                    csv.split(',')
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .collect()
                })
                .unwrap_or_default(),
        }
    }
}

/// 用户列表页的终端统计：(user_id, 有效终端数, 在线终端数, 最后在线时间 unix ms)。
pub type UserDeviceStats = (String, i64, i64, Option<i64>);

#[derive(Debug, Clone)]
pub struct UserRow {
    pub id: String,
    pub username: String,
    pub email: String,
    pub password_hash: String,
    pub role: String,
    pub status: String,
    pub must_change_password: bool,
    pub last_login_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    /// 允许同时注册的终端数量上限（≥1，默认 1）。
    pub max_devices: i64,
    /// `legacy` 保持历史未分组回退；`approval_required` 无有效组时仅有 VPN 基础网段。
    pub access_mode: String,
    /// 所属用户组 id 列表（可属多个组；未分组为空）。
    pub group_ids: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct SqliteUserRepository {
    pool: SqlitePool,
    external_identity_lock: Arc<Mutex<()>>,
}

impl SqliteUserRepository {
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn ensure_available(&self, user_id: &str) -> Result<()> {
        let row: Option<(String, bool)> = sqlx::query_as(
            "SELECT status, EXISTS(SELECT 1 FROM external_identities e JOIN feishu_user_states f ON f.subject=e.subject WHERE e.provider='feishu' AND e.user_id=users.id AND f.blocked=1) FROM users WHERE id=?1")
            .bind(user_id).fetch_optional(&self.pool).await.map_err(|e| AppError::Database(Box::new(e)))?;
        match row {
            Some((status, false)) if status == "active" => Ok(()),
            Some(_) => Err(AppError::AccountDisabled),
            None => Err(AppError::UserNotFound),
        }
    }

    pub fn new(pool: SqlitePool) -> Self {
        Self {
            pool,
            external_identity_lock: Arc::new(Mutex::new(())),
        }
    }

    /// 一次读取当前页用户的审批期限，保留过期记录以供管理端展示。
    pub async fn approval_expiries(
        &self,
        user_ids: &[&str],
    ) -> Result<Vec<(String, String, String, i64)>> {
        if user_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT a.user_id, a.group_id, g.name, MAX(a.expires_at) \
             FROM access_grants a JOIN user_groups g ON g.id = a.group_id \
             WHERE a.user_id IN (",
        );
        let mut ids = query.separated(", ");
        for id in user_ids {
            ids.push_bind(*id);
        }
        query.push(") GROUP BY a.user_id, a.group_id, g.name ORDER BY g.name, a.group_id");
        query
            .build_query_as()
            .fetch_all(&self.pool)
            .await
            .map_err(|e| AppError::Database(Box::new(e)))
    }

    pub async fn count_admins(&self) -> Result<i64> {
        let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users WHERE role = 'admin'")
            .fetch_one(&self.pool)
            .await
            .map_err(|e| AppError::Database(Box::new(e)))?;
        Ok(count.0)
    }

    pub async fn find_by_username(&self, username: &str) -> Result<Option<UserRow>> {
        let row: Option<UserRowTuple> = sqlx::query_as(
            r#"SELECT id, username, email, password_hash, role, status, must_change_password,
                          last_login_at, created_at, updated_at, max_devices, access_mode,
                      (SELECT group_concat(m.group_id) FROM user_group_members m WHERE m.user_id = users.id) AS group_ids
                   FROM users WHERE username = ?1"#,
        )
        .bind(username)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| AppError::Database(Box::new(e)))?;
        Ok(row.map(UserRow::from))
    }

    pub async fn find_by_external_identity(
        &self,
        provider: &str,
        subject: &str,
    ) -> Result<Option<UserRow>> {
        let id: Option<(String,)> = sqlx::query_as(
            "SELECT user_id FROM external_identities WHERE provider = ?1 AND subject = ?2",
        )
        .bind(provider)
        .bind(subject)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| AppError::Database(Box::new(e)))?;
        match id {
            Some((id,)) => self.find_by_id(&id).await,
            None => Ok(None),
        }
    }

    pub async fn find_by_id(&self, id: &str) -> Result<Option<UserRow>> {
        let row: Option<UserRowTuple> = sqlx::query_as(
            r#"SELECT id, username, email, password_hash, role, status, must_change_password,
                          last_login_at, created_at, updated_at, max_devices, access_mode,
                      (SELECT group_concat(m.group_id) FROM user_group_members m WHERE m.user_id = users.id) AS group_ids
                   FROM users WHERE id = ?1"#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| AppError::Database(Box::new(e)))?;
        Ok(row.map(UserRow::from))
    }

    pub async fn find_by_email(&self, email: &str) -> Result<Option<UserRow>> {
        let rows: Vec<UserRowTuple> = sqlx::query_as(
            r#"SELECT id, username, email, password_hash, role, status, must_change_password,
                      last_login_at, created_at, updated_at, max_devices, access_mode,
                      (SELECT group_concat(m.group_id) FROM user_group_members m WHERE m.user_id = users.id)
               FROM users WHERE email = ?1 COLLATE NOCASE"#,
        )
        .bind(email)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| AppError::Database(Box::new(e)))?;
        match rows.len() {
            0 => Ok(None),
            1 => Ok(rows.into_iter().next().map(UserRow::from)),
            _ => Err(AppError::DuplicateResource(
                "存在多个大小写不同但等价的邮箱账号".to_string(),
            )),
        }
    }

    /// 解析外部身份；首次登录时按邮箱绑定，找不到则在同一事务创建受限普通账号。
    #[allow(clippy::too_many_arguments)]
    pub async fn resolve_external_identity(
        &self,
        provider: &str,
        subject: &str,
        email: &str,
        preferred_username: &str,
        username_suffix: &str,
        user_id: &str,
        password_hash: &str,
    ) -> Result<UserRow> {
        self.resolve_external_identity_with_mode(
            provider,
            subject,
            email,
            preferred_username,
            username_suffix,
            user_id,
            password_hash,
            "legacy",
        )
        .await
    }

    /// 审批功能启用时，新建的外部身份账号进入审批管控；已有身份或邮箱账号不改模式。
    #[allow(clippy::too_many_arguments)]
    pub async fn resolve_external_identity_with_mode(
        &self,
        provider: &str,
        subject: &str,
        email: &str,
        preferred_username: &str,
        username_suffix: &str,
        user_id: &str,
        password_hash: &str,
        new_access_mode: &str,
    ) -> Result<UserRow> {
        if !matches!(new_access_mode, "legacy" | "approval_required") {
            return Err(AppError::Validation("账号访问模式非法".into()));
        }
        // SQLite 单写者模型下主动串行化本进程的首次绑定，避免并发首次登录退化为
        // SQLITE_BUSY；数据库唯一约束仍负责跨进程冲突的最终保护。
        let _guard = self.external_identity_lock.lock().await;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| AppError::Database(Box::new(e)))?;
        let existing_id: Option<(String,)> = sqlx::query_as(
            "SELECT user_id FROM external_identities WHERE provider = ?1 AND subject = ?2",
        )
        .bind(provider)
        .bind(subject)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| AppError::Database(Box::new(e)))?;

        let resolved_id = if let Some((id,)) = existing_id {
            id
        } else {
            let email_users: Vec<(String, String)> =
                sqlx::query_as("SELECT id, status FROM users WHERE email = ?1 COLLATE NOCASE")
                    .bind(email)
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(|e| AppError::Database(Box::new(e)))?;
            if email_users.len() > 1 {
                return Err(AppError::DuplicateResource(
                    "存在多个大小写不同但等价的邮箱账号".to_string(),
                ));
            }
            let id = if let Some((id, status)) = email_users.into_iter().next() {
                if status == "disabled" {
                    return Err(AppError::AccountDisabled);
                }
                id
            } else {
                let candidates = std::iter::once(preferred_username.to_string())
                    .chain(std::iter::once(format!(
                        "{preferred_username}-{username_suffix}"
                    )))
                    .chain(
                        (2_u32..10_000)
                            .map(|n| format!("{preferred_username}-{username_suffix}-{n}")),
                    );
                let mut username = None;
                for candidate in candidates {
                    let taken: (i64,) =
                        sqlx::query_as("SELECT COUNT(*) FROM users WHERE username = ?1")
                            .bind(&candidate)
                            .fetch_one(&mut *tx)
                            .await
                            .map_err(|e| AppError::Database(Box::new(e)))?;
                    if taken.0 == 0 {
                        username = Some(candidate);
                        break;
                    }
                }
                let username =
                    username.ok_or_else(|| AppError::DuplicateResource("用户名".to_string()))?;
                let now = Utc::now().timestamp_millis();
                sqlx::query(
                    r#"INSERT INTO users (id, username, email, password_hash, role, status,
                       must_change_password, max_devices, access_mode, created_at, updated_at)
                       VALUES (?1, ?2, ?3, ?4, 'user', 'active', 0, 1, ?5, ?6, ?6)"#,
                )
                .bind(user_id)
                .bind(username)
                .bind(email)
                .bind(password_hash)
                .bind(new_access_mode)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(|e| match e {
                    sqlx::Error::Database(ref d) if d.is_unique_violation() => {
                        AppError::DuplicateResource("用户名、邮箱或飞书身份".to_string())
                    }
                    other => AppError::Database(Box::new(other)),
                })?;
                user_id.to_string()
            };
            if provider == "feishu" {
                let other: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM external_identities WHERE provider='feishu' AND user_id=?1 AND subject!=?2)")
                    .bind(&id).bind(subject).fetch_one(&mut *tx).await.map_err(|e|AppError::Database(Box::new(e)))?;
                if other {
                    return Err(AppError::DuplicateResource(
                        "该账号已绑定其他飞书身份".into(),
                    ));
                }
            }
            sqlx::query(
                "INSERT INTO external_identities (provider, subject, user_id, created_at) VALUES (?1, ?2, ?3, ?4)",
            )
            .bind(provider)
            .bind(subject)
            .bind(&id)
            .bind(Utc::now().timestamp_millis())
            .execute(&mut *tx)
            .await
            .map_err(|e| match e {
                sqlx::Error::Database(ref d) if d.is_unique_violation() =>
                    AppError::DuplicateResource("飞书身份".to_string()),
                other => AppError::Database(Box::new(other)),
            })?;
            id
        };
        tx.commit()
            .await
            .map_err(|e| AppError::Database(Box::new(e)))?;
        self.find_by_id(&resolved_id)
            .await?
            .ok_or(AppError::UserNotFound)
    }

    /// 插入新用户。username/email 冲突返回 DuplicateResource。
    #[allow(clippy::too_many_arguments)]
    pub async fn insert(
        &self,
        id: &str,
        username: &str,
        email: &str,
        password_hash: &str,
        role: &str,
        must_change_password: bool,
        max_devices: i64,
    ) -> Result<UserRow> {
        let (mut tx, audit_before) = audit_context::begin(&self.pool, "users", id).await?;
        let now = Utc::now().timestamp_millis();
        let must_change = if must_change_password { 1 } else { 0 };
        let result = sqlx::query(
            r#"INSERT INTO users (id, username, email, password_hash, role, status, must_change_password, max_devices, created_at, updated_at)
               VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6, ?7, ?8, ?8)"#,
        )
        .bind(id)
        .bind(username)
        .bind(email)
        .bind(password_hash)
        .bind(role)
        .bind(must_change)
        .bind(max_devices)
        .bind(now)
        .execute(&mut *tx)
        .await;

        match result {
            Ok(_) => {
                audit_context::finish(tx, "users", id, audit_before).await?;
                Ok(UserRow {
                    id: id.to_string(),
                    username: username.to_string(),
                    email: email.to_string(),
                    password_hash: password_hash.to_string(),
                    role: role.to_string(),
                    status: "active".to_string(),
                    must_change_password,
                    last_login_at: None,
                    created_at: now,
                    updated_at: now,
                    max_devices,
                    access_mode: "legacy".to_string(),
                    group_ids: Vec::new(),
                })
            }
            Err(sqlx::Error::Database(db_err)) if db_err.is_unique_violation() => {
                Err(AppError::DuplicateResource("用户名或邮箱".to_string()))
            }
            Err(e) => Err(AppError::Database(Box::new(e))),
        }
    }

    pub async fn update_password(
        &self,
        id: &str,
        new_hash: &str,
        clear_must_change: bool,
    ) -> Result<()> {
        let (mut tx, audit_before) = audit_context::begin(&self.pool, "users", id).await?;
        let now = Utc::now().timestamp_millis();
        let must_change = if clear_must_change { 0 } else { 1 };
        sqlx::query(
            r#"UPDATE users SET password_hash = ?1, must_change_password = ?2, updated_at = ?3 WHERE id = ?4"#,
        )
        .bind(new_hash)
        .bind(must_change)
        .bind(now)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError::Database(Box::new(e)))?;
        audit_context::finish(tx, "users", id, audit_before).await?;
        Ok(())
    }

    pub async fn update_last_login(&self, id: &str) -> Result<()> {
        let now = Utc::now().timestamp_millis();
        sqlx::query("UPDATE users SET last_login_at = ?1, updated_at = ?1 WHERE id = ?2")
            .bind(now)
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|e| AppError::Database(Box::new(e)))?;
        Ok(())
    }

    /// 用户是否存在（分配组前校验）。
    pub async fn exists(&self, id: &str) -> Result<bool> {
        let c: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users WHERE id = ?1")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| AppError::Database(Box::new(e)))?;
        Ok(c.0 > 0)
    }

    /// 更新终端数量上限。返回受影响行数（0 表示用户不存在）。
    pub async fn update_max_devices(&self, id: &str, max_devices: i64) -> Result<u64> {
        let (mut tx, audit_before) = audit_context::begin(&self.pool, "users", id).await?;
        let now = Utc::now().timestamp_millis();
        let result =
            sqlx::query("UPDATE users SET max_devices = ?1, updated_at = ?2 WHERE id = ?3")
                .bind(max_devices)
                .bind(now)
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|e| AppError::Database(Box::new(e)))?;
        audit_context::finish(tx, "users", id, audit_before).await?;
        Ok(result.rows_affected())
    }

    /// 更新用户状态（"active" | "disabled"）。返回受影响行数（0 表示用户不存在）。
    pub async fn update_status(&self, id: &str, status: &str) -> Result<u64> {
        let (mut tx, audit_before) = audit_context::begin(&self.pool, "users", id).await?;
        let now = Utc::now().timestamp_millis();
        let result = sqlx::query("UPDATE users SET status = ?1, updated_at = ?2 WHERE id = ?3")
            .bind(status)
            .bind(now)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::Database(Box::new(e)))?;
        audit_context::finish(tx, "users", id, audit_before).await?;
        Ok(result.rows_affected())
    }

    /// 在单事务内删除用户及其所有 session（级联）。返回删除的 user 行数。
    ///
    /// 任一步失败则回滚。
    // TODO(Epic 4): 级联删除该用户 peers + WireGuard runtime 清理
    pub async fn delete_with_sessions(&self, id: &str) -> Result<u64> {
        let (mut tx, audit_before) = audit_context::begin(&self.pool, "users", id).await?;

        sqlx::query("DELETE FROM sessions WHERE user_id = ?1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::Database(Box::new(e)))?;

        sqlx::query("DELETE FROM forward_ip_blacklist_exemptions WHERE user_id = ?1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::Database(Box::new(e)))?;

        let result = sqlx::query("DELETE FROM users WHERE id = ?1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::Database(Box::new(e)))?;

        audit_context::finish(tx, "users", id, audit_before).await?;

        Ok(result.rows_affected())
    }

    pub async fn update_admin_fields(
        &self,
        id: &str,
        status: Option<&str>,
        max_devices: Option<i64>,
    ) -> Result<()> {
        let (mut tx, before) = audit_context::begin(&self.pool, "users", id).await?;
        let result = sqlx::query("UPDATE users SET status=COALESCE(?,status),max_devices=COALESCE(?,max_devices),updated_at=? WHERE id=?")
            .bind(status).bind(max_devices).bind(Utc::now().timestamp_millis()).bind(id)
            .execute(&mut *tx).await.map_err(|e|AppError::Database(Box::new(e)))?;
        if result.rows_affected() == 0 {
            return Err(AppError::UserNotFound);
        }
        if status == Some("disabled") {
            sqlx::query("UPDATE sessions SET revoked_at=? WHERE user_id=? AND revoked_at IS NULL")
                .bind(Utc::now().timestamp_millis())
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|e| AppError::Database(Box::new(e)))?;
        }
        audit_context::finish(tx, "users", id, before).await
    }

    /// 统计符合过滤条件的用户总数（用于分页 total）。
    pub async fn count(&self, filter: &UserListFilter) -> Result<i64> {
        let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new("SELECT COUNT(*) FROM users");
        Self::push_where(&mut qb, filter);
        let count: (i64,) = qb
            .build_query_as()
            .fetch_one(&self.pool)
            .await
            .map_err(|e| AppError::Database(Box::new(e)))?;
        Ok(count.0)
    }

    /// 列表查询（带搜索 / 状态筛选 / 排序 / 分页）。
    pub async fn list(&self, filter: &UserListFilter) -> Result<Vec<UserRow>> {
        let page = filter.page.max(1);
        let page_size = filter.page_size.max(1);
        let offset = (page - 1) as i64 * page_size as i64;

        let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(
            r#"SELECT id, username, email, password_hash, role, status, must_change_password,
                      last_login_at, created_at, updated_at, max_devices, access_mode,
                      (SELECT group_concat(m.group_id) FROM user_group_members m WHERE m.user_id = users.id) AS group_ids
               FROM users"#,
        );
        Self::push_where(&mut qb, filter);
        // order_by 由白名单枚举生成，无注入风险。
        qb.push(" ORDER BY ");
        qb.push(filter.order_by.sql_clause(filter.order_dir));
        qb.push(" LIMIT ");
        qb.push_bind(page_size as i64);
        qb.push(" OFFSET ");
        qb.push_bind(offset);

        let rows: Vec<UserRowTuple> = qb
            .build_query_as()
            .fetch_all(&self.pool)
            .await
            .map_err(|e| AppError::Database(Box::new(e)))?;
        Ok(rows.into_iter().map(UserRow::from).collect())
    }

    /// 当前页用户的终端统计：(user_id, 有效终端数, 在线终端数, 最后在线时间)。
    ///
    /// 有效/在线终端数不计已删除/强制下线的终端；最后在线时间与 [`LAST_ONLINE_AT_SQL`]
    /// 口径一致，取该用户全部终端（含已软删除）`last_seen_at` 的最大值。
    pub async fn device_counts(&self, user_ids: &[&str]) -> Result<Vec<UserDeviceStats>> {
        if user_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut query = QueryBuilder::<Sqlite>::new(
            "SELECT user_id, \
                    COALESCE(SUM(status NOT IN ('deleted', 'force_removed')), 0), \
                    COALESCE(SUM(status = 'online'), 0), \
                    MAX(last_seen_at) \
             FROM peers WHERE user_id IN (",
        );
        let mut ids = query.separated(", ");
        for id in user_ids {
            ids.push_bind(*id);
        }
        query.push(") GROUP BY user_id");
        query
            .build_query_as()
            .fetch_all(&self.pool)
            .await
            .map_err(|e| AppError::Database(Box::new(e)))
    }

    /// 拼接 WHERE 子句；所有用户输入都走绑定参数，固定取值的枚举只拼接白名单常量。
    fn push_where(qb: &mut QueryBuilder<Sqlite>, filter: &UserListFilter) {
        let mut first = true;
        let mut clause = |qb: &mut QueryBuilder<Sqlite>| {
            if first {
                qb.push(" WHERE ");
                first = false;
            } else {
                qb.push(" AND ");
            }
        };

        if let Some(search) = super::non_empty(&filter.search) {
            clause(qb);
            let pattern = super::like_contains(search);
            qb.push("(username LIKE ");
            qb.push_bind(pattern.clone());
            qb.push(" ESCAPE '\\' OR email LIKE ");
            qb.push_bind(pattern);
            qb.push(" ESCAPE '\\' OR id = ");
            qb.push_bind(search.to_string());
            qb.push(")");
        }

        if let Some(status) = super::non_empty(&filter.status) {
            clause(qb);
            qb.push("status = ");
            qb.push_bind(status.to_string());
        }

        if let Some(role) = super::non_empty(&filter.role) {
            clause(qb);
            qb.push("role = ");
            qb.push_bind(role.to_string());
        }

        match super::non_empty(&filter.group_id) {
            Some("none") => {
                clause(qb);
                qb.push(
                    "NOT EXISTS (SELECT 1 FROM user_group_members m WHERE m.user_id = users.id)",
                );
            }
            Some(group_id) => {
                clause(qb);
                qb.push("EXISTS (SELECT 1 FROM user_group_members m WHERE m.user_id = users.id AND m.group_id = ");
                qb.push_bind(group_id.to_string());
                qb.push(")");
            }
            None => {}
        }

        if let Some(mode) = super::non_empty(&filter.access_mode) {
            clause(qb);
            qb.push("access_mode = ");
            qb.push_bind(mode.to_string());
        }

        match super::non_empty(&filter.grant) {
            Some("active") => {
                clause(qb);
                qb.push("EXISTS (SELECT 1 FROM access_grants a WHERE a.user_id = users.id AND a.expires_at > ");
                qb.push_bind(filter.now_ms);
                qb.push(")");
            }
            Some("expired") => {
                clause(qb);
                qb.push("EXISTS (SELECT 1 FROM access_grants a WHERE a.user_id = users.id) AND NOT EXISTS (SELECT 1 FROM access_grants a WHERE a.user_id = users.id AND a.expires_at > ");
                qb.push_bind(filter.now_ms);
                qb.push(")");
            }
            Some("none") => {
                clause(qb);
                qb.push("NOT EXISTS (SELECT 1 FROM access_grants a WHERE a.user_id = users.id)");
            }
            _ => {}
        }

        match super::non_empty(&filter.feishu) {
            Some("bound") => {
                clause(qb);
                qb.push("EXISTS (SELECT 1 FROM external_identities e WHERE e.user_id = users.id AND e.provider = 'feishu')");
            }
            Some("unbound") => {
                clause(qb);
                qb.push("NOT EXISTS (SELECT 1 FROM external_identities e WHERE e.user_id = users.id AND e.provider = 'feishu')");
            }
            _ => {}
        }

        match super::non_empty(&filter.presence) {
            Some("online") => {
                clause(qb);
                qb.push("EXISTS (SELECT 1 FROM peers p WHERE p.user_id = users.id AND p.status = 'online')");
            }
            Some("offline") => {
                clause(qb);
                qb.push("NOT EXISTS (SELECT 1 FROM peers p WHERE p.user_id = users.id AND p.status = 'online')");
            }
            _ => {}
        }

        if let Some(from) = filter.created_from {
            clause(qb);
            qb.push("created_at >= ");
            qb.push_bind(from);
        }
        if let Some(to) = filter.created_to {
            clause(qb);
            qb.push("created_at <= ");
            qb.push_bind(to);
        }
        if filter.never_logged_in {
            clause(qb);
            qb.push("last_login_at IS NULL");
        }
        if let Some(from) = filter.last_login_from {
            clause(qb);
            qb.push("last_login_at >= ");
            qb.push_bind(from);
        }
        if let Some(to) = filter.last_login_to {
            clause(qb);
            qb.push("last_login_at <= ");
            qb.push_bind(to);
        }
        if filter.never_online {
            clause(qb);
            qb.push(LAST_ONLINE_AT_SQL);
            qb.push(" IS NULL");
        }
        if let Some(from) = filter.last_online_from {
            clause(qb);
            qb.push(LAST_ONLINE_AT_SQL);
            qb.push(" >= ");
            qb.push_bind(from);
        }
        if let Some(to) = filter.last_online_to {
            clause(qb);
            qb.push(LAST_ONLINE_AT_SQL);
            qb.push(" <= ");
            qb.push_bind(to);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    async fn setup_pool() -> SqlitePool {
        // 用唯一内存数据库（per-test 共享名 + cache=private 保证隔离）
        let url = format!(
            "sqlite:file:user_repo_test_{}?mode=memory&cache=private",
            uuid::Uuid::new_v4()
        );
        let opts = SqliteConnectOptions::from_str(&url).unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1) // in-memory DB 必须单连接
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn count_admins_starts_at_zero() {
        let pool = setup_pool().await;
        let repo = SqliteUserRepository::new(pool);
        assert_eq!(repo.count_admins().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn insert_and_find_by_username() {
        let pool = setup_pool().await;
        let repo = SqliteUserRepository::new(pool);
        let user = repo
            .insert(
                "u1",
                "alice",
                "alice@example.com",
                "$argon2id$dummy",
                "admin",
                false,
                1,
            )
            .await
            .unwrap();
        assert_eq!(user.username, "alice");
        assert_eq!(repo.count_admins().await.unwrap(), 1);

        let found = repo.find_by_username("alice").await.unwrap().unwrap();
        assert_eq!(found.id, "u1");
        assert_eq!(found.role, "admin");
        assert!(!found.must_change_password);
    }

    #[tokio::test]
    async fn duplicate_username_returns_error() {
        let pool = setup_pool().await;
        let repo = SqliteUserRepository::new(pool);
        repo.insert("u1", "alice", "a@e.com", "h", "admin", false, 1)
            .await
            .unwrap();
        let err = repo
            .insert("u2", "alice", "b@e.com", "h", "user", false, 1)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::DuplicateResource(_)));
    }

    #[tokio::test]
    async fn external_identity_defaults_legacy_and_explicit_mode_is_restricted() {
        let pool = setup_pool().await;
        let repo = SqliteUserRepository::new(pool);
        let created = repo
            .resolve_external_identity(
                "feishu",
                "subject-1",
                "new@example.com",
                "new",
                "abcd1234",
                "u-new",
                "random-hash",
            )
            .await
            .unwrap();
        assert_eq!(created.role, "user");
        assert_eq!(created.max_devices, 1);
        assert_eq!(created.access_mode, "legacy");
        assert!(created.group_ids.is_empty());
        assert!(!created.must_change_password);

        let again = repo
            .resolve_external_identity(
                "feishu",
                "subject-1",
                "changed@example.com",
                "changed",
                "abcd1234",
                "ignored",
                "ignored",
            )
            .await
            .unwrap();
        assert_eq!(again.id, created.id);
        assert_eq!(again.email, "new@example.com");

        let restricted = repo
            .resolve_external_identity_with_mode(
                "feishu",
                "subject-2",
                "restricted@example.com",
                "restricted",
                "abcd5678",
                "u-restricted",
                "random-hash",
                "approval_required",
            )
            .await
            .unwrap();
        assert_eq!(restricted.access_mode, "approval_required");
    }

    #[tokio::test]
    async fn external_identity_binds_existing_email_and_rejects_identity_conflict() {
        let pool = setup_pool().await;
        let repo = SqliteUserRepository::new(pool);
        repo.insert("u1", "alice", "Alice@Example.com", "hash", "user", false, 1)
            .await
            .unwrap();
        let bound = repo
            .resolve_external_identity(
                "feishu",
                "subject-1",
                "alice@example.com",
                "alice",
                "11111111",
                "unused",
                "hash",
            )
            .await
            .unwrap();
        assert_eq!(bound.id, "u1");

        let error = repo
            .resolve_external_identity(
                "feishu",
                "subject-2",
                "alice@example.com",
                "alice",
                "22222222",
                "unused2",
                "hash",
            )
            .await
            .unwrap_err();
        assert!(matches!(error, AppError::DuplicateResource(_)));
    }

    #[tokio::test]
    async fn external_identity_uses_subject_suffix_for_username_conflict() {
        let pool = setup_pool().await;
        let repo = SqliteUserRepository::new(pool);
        repo.insert("u1", "alice", "other@example.com", "hash", "user", false, 1)
            .await
            .unwrap();
        repo.insert(
            "u-existing-suffix",
            "alice-1234abcd",
            "suffix@example.com",
            "hash",
            "user",
            false,
            1,
        )
        .await
        .unwrap();
        let created = repo
            .resolve_external_identity(
                "feishu",
                "subject-1",
                "alice@example.com",
                "alice",
                "1234abcd",
                "u2",
                "hash",
            )
            .await
            .unwrap();
        assert_eq!(created.username, "alice-1234abcd-2");
    }

    #[tokio::test]
    async fn case_insensitive_duplicate_emails_are_rejected() {
        let pool = setup_pool().await;
        let repo = SqliteUserRepository::new(pool);
        repo.insert("u1", "alice1", "Alice@example.com", "h", "user", false, 1)
            .await
            .unwrap();
        repo.insert("u2", "alice2", "alice@EXAMPLE.com", "h", "user", false, 1)
            .await
            .unwrap();
        assert!(matches!(
            repo.find_by_email("alice@example.com").await,
            Err(AppError::DuplicateResource(_))
        ));
        assert!(matches!(
            repo.resolve_external_identity(
                "feishu",
                "subject",
                "alice@example.com",
                "alice",
                "abcd1234",
                "u3",
                "h"
            )
            .await,
            Err(AppError::DuplicateResource(_))
        ));
    }

    #[tokio::test]
    async fn concurrent_external_identity_resolution_does_not_duplicate_user() {
        let pool = setup_pool().await;
        let first = SqliteUserRepository::new(pool.clone());
        let second = first.clone();
        let a = first.resolve_external_identity(
            "feishu",
            "same-subject",
            "same@example.com",
            "same",
            "11111111",
            "u1",
            "h1",
        );
        let b = second.resolve_external_identity(
            "feishu",
            "same-subject",
            "same@example.com",
            "same",
            "11111111",
            "u2",
            "h2",
        );
        let (a, b) = tokio::join!(a, b);
        assert_eq!(a.unwrap().id, b.unwrap().id);
        let count: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM users WHERE email = 'same@example.com'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count.0, 1);
    }

    #[tokio::test]
    async fn update_password_clears_must_change_flag() {
        let pool = setup_pool().await;
        let repo = SqliteUserRepository::new(pool);
        repo.insert("u1", "alice", "a@e.com", "old", "user", true, 1)
            .await
            .unwrap();
        let user = repo.find_by_id("u1").await.unwrap().unwrap();
        assert!(user.must_change_password);

        repo.update_password("u1", "new", true).await.unwrap();
        let user = repo.find_by_id("u1").await.unwrap().unwrap();
        assert_eq!(user.password_hash, "new");
        assert!(!user.must_change_password);
    }

    fn filter_default() -> UserListFilter {
        UserListFilter::default()
    }

    #[test]
    fn order_by_parse_whitelist() {
        assert_eq!(OrderByColumn::parse(None), OrderByColumn::CreatedAt);
        assert_eq!(
            OrderByColumn::parse(Some("created_at")),
            OrderByColumn::CreatedAt
        );
        assert_eq!(
            OrderByColumn::parse(Some("username")),
            OrderByColumn::Username
        );
        assert_eq!(
            OrderByColumn::parse(Some("last_login_at")),
            OrderByColumn::LastLoginAt
        );
        // 非法输入（含注入尝试）回退 created_at
        assert_eq!(
            OrderByColumn::parse(Some("id; DROP TABLE users")),
            OrderByColumn::CreatedAt
        );
    }

    #[tokio::test]
    async fn update_status_disables_user() {
        let pool = setup_pool().await;
        let repo = SqliteUserRepository::new(pool);
        repo.insert("u1", "alice", "a@e.com", "h", "user", false, 1)
            .await
            .unwrap();
        let affected = repo.update_status("u1", "disabled").await.unwrap();
        assert_eq!(affected, 1);
        let user = repo.find_by_id("u1").await.unwrap().unwrap();
        assert_eq!(user.status, "disabled");
    }

    #[tokio::test]
    async fn update_status_unknown_user_affects_zero_rows() {
        let pool = setup_pool().await;
        let repo = SqliteUserRepository::new(pool);
        let affected = repo.update_status("missing", "disabled").await.unwrap();
        assert_eq!(affected, 0);
    }

    #[tokio::test]
    async fn delete_with_sessions_removes_user_and_sessions() {
        let pool = setup_pool().await;
        let repo = SqliteUserRepository::new(pool.clone());
        repo.insert("u1", "alice", "a@e.com", "h", "user", false, 1)
            .await
            .unwrap();
        sqlx::query(
            r#"INSERT INTO sessions (id, user_id, refresh_token_hash, expires_at, created_at)
               VALUES ('s1', 'u1', 'h1', 9999999999999, 0)"#,
        )
        .execute(&pool)
        .await
        .unwrap();

        let affected = repo.delete_with_sessions("u1").await.unwrap();
        assert_eq!(affected, 1);
        assert!(repo.find_by_id("u1").await.unwrap().is_none());
        let remaining: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM sessions WHERE user_id = 'u1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(remaining.0, 0);
    }

    #[tokio::test]
    async fn delete_unknown_user_affects_zero_rows() {
        let pool = setup_pool().await;
        let repo = SqliteUserRepository::new(pool);
        let affected = repo.delete_with_sessions("missing").await.unwrap();
        assert_eq!(affected, 0);
    }

    #[tokio::test]
    async fn list_and_count_with_search_and_status() {
        let pool = setup_pool().await;
        let repo = SqliteUserRepository::new(pool);
        repo.insert("u1", "alice", "alice@example.com", "h", "user", false, 1)
            .await
            .unwrap();
        repo.insert("u2", "bob", "bob@example.com", "h", "user", false, 1)
            .await
            .unwrap();
        repo.insert("u3", "carol", "carol@other.com", "h", "user", false, 1)
            .await
            .unwrap();
        repo.update_status("u3", "disabled").await.unwrap();

        // 无过滤：全部 3 个
        assert_eq!(repo.count(&filter_default()).await.unwrap(), 3);
        assert_eq!(repo.list(&filter_default()).await.unwrap().len(), 3);

        // 搜索 username
        let mut f = filter_default();
        f.search = Some("ali".to_string());
        assert_eq!(repo.count(&f).await.unwrap(), 1);
        assert_eq!(repo.list(&f).await.unwrap()[0].username, "alice");

        // 搜索 email
        let mut f = filter_default();
        f.search = Some("example.com".to_string());
        assert_eq!(repo.count(&f).await.unwrap(), 2);

        // 状态筛选
        let mut f = filter_default();
        f.status = Some("disabled".to_string());
        let disabled = repo.list(&f).await.unwrap();
        assert_eq!(disabled.len(), 1);
        assert_eq!(disabled[0].username, "carol");
    }

    #[tokio::test]
    async fn list_pagination_and_order_by_username() {
        let pool = setup_pool().await;
        let repo = SqliteUserRepository::new(pool);
        for (i, name) in ["delta", "bravo", "alpha", "charlie"].iter().enumerate() {
            repo.insert(
                &format!("u{i}"),
                name,
                &format!("{name}@e.com"),
                "h",
                "user",
                false,
                1,
            )
            .await
            .unwrap();
        }

        let mut f = filter_default();
        f.order_by = OrderByColumn::Username;
        f.page = 1;
        f.page_size = 2;
        let page1 = repo.list(&f).await.unwrap();
        assert_eq!(page1.len(), 2);
        assert_eq!(page1[0].username, "alpha");
        assert_eq!(page1[1].username, "bravo");

        f.page = 2;
        let page2 = repo.list(&f).await.unwrap();
        assert_eq!(page2.len(), 2);
        assert_eq!(page2[0].username, "charlie");
        assert_eq!(page2[1].username, "delta");
    }
}
