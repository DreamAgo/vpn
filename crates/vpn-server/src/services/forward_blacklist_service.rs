//! 转发目标 IP 黑名单业务服务：CRUD + IPv4/CIDR 归一化 + 放行用户校验。

use std::{collections::BTreeSet, net::Ipv4Addr};

use ipnet::Ipv4Net;
use uuid::Uuid;
use vpn_api_types::blacklist::{BlacklistAllowedUserDto, ForwardBlacklistRuleDto};
use vpn_core::{AppError, Result};

use crate::repositories::forward_blacklist_repo_sqlite::{
    ForwardBlacklistRow, SqliteForwardBlacklistRepository,
};

const MAX_DESCRIPTION_CHARS: usize = 200;

#[derive(Clone)]
pub struct ForwardBlacklistService {
    repo: SqliteForwardBlacklistRepository,
}

impl ForwardBlacklistService {
    pub fn new(repo: SqliteForwardBlacklistRepository) -> Self {
        Self { repo }
    }

    pub async fn list(&self) -> Result<Vec<ForwardBlacklistRuleDto>> {
        Ok(self
            .repo
            .list_with_allowed_users()
            .await?
            .into_iter()
            .map(|(row, users)| to_dto(row, users))
            .collect())
    }

    pub async fn create(
        &self,
        cidr: &str,
        description: Option<&str>,
        enabled: Option<bool>,
        allowed_user_ids: Option<&[String]>,
    ) -> Result<ForwardBlacklistRuleDto> {
        let normalized_cidr = normalize_target(cidr)?;
        let desc = normalize_description(description.unwrap_or(""))?;
        let user_ids = normalize_user_ids(allowed_user_ids.unwrap_or(&[]));
        let id = Uuid::now_v7().to_string();
        let (row, users) = self
            .repo
            .insert(
                &id,
                &normalized_cidr,
                &desc,
                enabled.unwrap_or(true),
                &user_ids,
            )
            .await?;
        Ok(to_dto(row, users))
    }

    pub async fn update(
        &self,
        id: &str,
        cidr: Option<&str>,
        description: Option<&str>,
        enabled: Option<bool>,
        allowed_user_ids: Option<&[String]>,
    ) -> Result<ForwardBlacklistRuleDto> {
        let normalized_cidr = match cidr {
            Some(value) => Some(normalize_target(value)?),
            None => None,
        };
        let normalized_desc = match description {
            Some(value) => Some(normalize_description(value)?),
            None => None,
        };
        let normalized_users = allowed_user_ids.map(normalize_user_ids);
        let (row, users) = self
            .repo
            .update(
                id,
                normalized_cidr.as_deref(),
                normalized_desc.as_deref(),
                enabled,
                normalized_users.as_deref(),
            )
            .await?;
        Ok(to_dto(row, users))
    }

    pub async fn delete(&self, id: &str) -> Result<()> {
        if self.repo.delete(id).await? == 0 {
            return Err(AppError::ResourceNotFound(format!(
                "转发黑名单规则不存在: {id}"
            )));
        }
        Ok(())
    }
}

fn to_dto(
    row: ForwardBlacklistRow,
    allowed_users: Vec<BlacklistAllowedUserDto>,
) -> ForwardBlacklistRuleDto {
    ForwardBlacklistRuleDto {
        id: row.id,
        cidr: row.cidr,
        description: row.description,
        enabled: row.enabled,
        allowed_users,
        created_at: row.created_at,
        updated_at: row.updated_at,
    }
}

/// 接受单个 IPv4 地址（规范化为 `/32`）或 IPv4 CIDR（截断主机位），拒绝 `0.0.0.0/0`。
pub fn normalize_target(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::Validation("目标 IP 或 CIDR 不能为空".into()));
    }
    let net = if trimmed.contains('/') {
        trimmed
            .parse::<Ipv4Net>()
            .map_err(|_| {
                AppError::Validation(format!("目标必须是合法 IPv4 地址或 CIDR: {trimmed}"))
            })?
            .trunc()
    } else {
        let ip = trimmed.parse::<Ipv4Addr>().map_err(|_| {
            AppError::Validation(format!("目标必须是合法 IPv4 地址或 CIDR: {trimmed}"))
        })?;
        Ipv4Net::new(ip, 32).expect("prefix 32 is valid")
    };
    if net.prefix_len() == 0 {
        return Err(AppError::Validation("不允许将 0.0.0.0/0 加入黑名单".into()));
    }
    Ok(net.to_string())
}

fn normalize_description(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(AppError::Validation(format!(
            "说明长度不能超过 {MAX_DESCRIPTION_CHARS} 个字符"
        )));
    }
    Ok(trimmed.to_string())
}

fn normalize_user_ids(ids: &[String]) -> Vec<String> {
    ids.iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    async fn setup_pool() -> sqlx::SqlitePool {
        let options = SqliteConnectOptions::from_str(
            "sqlite:file:forward_blacklist_svc?mode=memory&cache=private",
        )
        .unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
        pool
    }

    #[test]
    fn normalizes_single_ip_and_cidr_and_rejects_default_route() {
        assert_eq!(normalize_target("10.1.2.3").unwrap(), "10.1.2.3/32");
        assert_eq!(normalize_target(" 10.1.2.99/24 ").unwrap(), "10.1.2.0/24");
        assert!(normalize_target("0.0.0.0/0").is_err());
        assert!(normalize_target("not-an-ip").is_err());
        assert!(normalize_target("").is_err());
    }

    #[tokio::test]
    async fn crud_and_exemptions_work_end_to_end() {
        let pool = setup_pool().await;
        for id in ["u1", "u2"] {
            sqlx::query(
                r#"INSERT INTO users
                   (id,username,email,password_hash,role,status,must_change_password,created_at,updated_at)
                   VALUES (?1,?1,?2,'h','user','active',0,0,0)"#,
            )
            .bind(id)
            .bind(format!("{id}@example.test"))
            .execute(&pool)
            .await
            .unwrap();
        }
        let svc = ForwardBlacklistService::new(SqliteForwardBlacklistRepository::new(pool));

        let created = svc
            .create(
                "10.20.30.40",
                Some("核心库"),
                Some(true),
                Some(&["u1".into(), "u1".into()]),
            )
            .await
            .unwrap();
        assert_eq!(created.cidr, "10.20.30.40/32");
        assert_eq!(created.description, "核心库");
        assert!(created.enabled);
        assert_eq!(created.allowed_users.len(), 1);
        assert_eq!(created.allowed_users[0].id, "u1");

        // 重复 CIDR 冲突
        let dup = svc.create("10.20.30.40/32", None, None, None).await;
        assert!(matches!(dup, Err(AppError::DuplicateResource(_))));

        // 不存在的放行用户被拒绝
        let bad_user = svc
            .update(&created.id, None, None, None, Some(&["missing".into()]))
            .await;
        assert!(matches!(bad_user, Err(AppError::Validation(_))));

        // 更新放行用户和启停状态
        let updated = svc
            .update(
                &created.id,
                Some("10.20.30.99/24"),
                Some("核心网段"),
                Some(false),
                Some(&["u2".into()]),
            )
            .await
            .unwrap();
        assert_eq!(updated.cidr, "10.20.30.0/24");
        assert!(!updated.enabled);
        assert_eq!(updated.allowed_users.len(), 1);
        assert_eq!(updated.allowed_users[0].id, "u2");

        assert_eq!(svc.list().await.unwrap().len(), 1);
        svc.delete(&created.id).await.unwrap();
        assert!(svc.list().await.unwrap().is_empty());
    }
}
