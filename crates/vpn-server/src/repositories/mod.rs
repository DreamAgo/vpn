//! sqlx 仓库实现。

pub mod access_grant_repo_sqlite;
pub mod api_key_repo_sqlite;
pub mod audit_log_repo_sqlite;
pub mod domain_event_repo_sqlite;
pub mod forward_blacklist_repo_sqlite;
pub mod notification_event_repo_sqlite;
pub mod peer_event_repo_sqlite;
pub mod peer_repo_sqlite;
pub mod session_repo_sqlite;
pub mod subnet_repo_sqlite;
pub mod system_config_repo_sqlite;
pub mod user_group_repo_sqlite;
pub mod user_repo_sqlite;

/// 把用户输入转为 `LIKE ... ESCAPE '\'` 的“包含”模式，转义通配符 `%` / `_` 与转义符本身，
/// 避免用户输入的 `%`、`_` 被当作通配符（绑定值仍走参数化）。
pub(crate) fn like_contains(input: &str) -> String {
    format!("%{}%", escape_like(input))
}

/// 前缀匹配模式（`LIKE 'xxx%' ESCAPE '\'`）。
pub(crate) fn like_prefix(input: &str) -> String {
    format!("{}%", escape_like(input))
}

fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// 去掉首尾空白，空串视为未传。
pub(crate) fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// 排序方向（白名单）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDir {
    Asc,
    Desc,
}

impl SortDir {
    /// 非法值返回 None（回退默认方向）。
    pub fn parse(input: Option<&str>) -> Option<Self> {
        match input {
            Some("asc") => Some(SortDir::Asc),
            Some("desc") => Some(SortDir::Desc),
            _ => None,
        }
    }

    pub(crate) fn sql(self) -> &'static str {
        match self {
            SortDir::Asc => "ASC",
            SortDir::Desc => "DESC",
        }
    }
}

pub use access_grant_repo_sqlite::{
    ApprovalIdentity, ApprovedGrant, EnqueueResult, InboxRow, SqliteAccessGrantRepository,
};
pub use api_key_repo_sqlite::{ApiKeyRow, SqliteApiKeyRepository};
pub use audit_log_repo_sqlite::{AuditLogEntry, AuditLogFilter, SqliteAuditLogRepository};
pub use domain_event_repo_sqlite::{DomainEventRow, SqliteDomainEventRepository};
pub use forward_blacklist_repo_sqlite::{ForwardBlacklistRow, SqliteForwardBlacklistRepository};
pub use notification_event_repo_sqlite::{NotificationEventRow, SqliteNotificationEventRepository};
pub use peer_event_repo_sqlite::SqlitePeerEventRepository;
pub use peer_repo_sqlite::SqlitePeerRepository;
pub use session_repo_sqlite::SqliteSessionRepository;
pub use subnet_repo_sqlite::SqliteSubnetRepository;
pub use system_config_repo_sqlite::SqliteSystemConfigRepository;
pub use user_group_repo_sqlite::{SqliteUserGroupRepository, UserGroupRow};
pub use user_repo_sqlite::SqliteUserRepository;

#[cfg(test)]
mod like_tests {
    use super::{like_contains, like_prefix};

    #[test]
    fn like_patterns_escape_wildcards() {
        assert_eq!(like_contains("a%b_c"), "%a\\%b\\_c%");
        assert_eq!(like_contains("x\\y"), "%x\\\\y%");
        assert_eq!(like_prefix("0.1."), "0.1.%");
    }
}
