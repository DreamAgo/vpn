//! 转发目标 IP 黑名单 DTO。

use serde::{Deserialize, Serialize};

/// 被黑名单规则放行的用户摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlacklistAllowedUserDto {
    pub id: String,
    pub username: String,
    pub email: String,
    pub status: String,
}

/// 单条转发 IP 黑名单规则。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardBlacklistRuleDto {
    pub id: String,
    /// 归一化后的 IPv4 CIDR（单个 IP 为 `<ip>/32`）。
    pub cidr: String,
    pub description: String,
    pub enabled: bool,
    #[serde(default)]
    pub allowed_users: Vec<BlacklistAllowedUserDto>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 创建转发 IP 黑名单规则。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateForwardBlacklistRequest {
    /// 支持单个 IPv4 地址（如 `10.1.2.3`）或 IPv4 CIDR（如 `10.1.2.0/24`）。
    pub cidr: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub allowed_user_ids: Option<Vec<String>>,
}

/// 更新转发 IP 黑名单规则（字段缺省表示不修改）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateForwardBlacklistRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cidr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_user_ids: Option<Vec<String>>,
}
