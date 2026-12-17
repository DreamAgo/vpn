//! 用户账号管理相关 DTO（Epic 3）。
//!
//! 这些类型是前后端共享契约：
//! - 后端 handler 反序列化请求 / 序列化响应
//! - 前端经 axios 拦截器以 camelCase 形式消费

use serde::{Deserialize, Serialize};

/// 对外暴露的用户视图（绝不包含 password_hash）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserDto {
    pub id: String,
    pub username: String,
    pub email: String,
    /// "admin" | "user"
    pub role: String,
    /// "active" | "disabled"
    pub status: String,
    pub must_change_password: bool,
    /// 最后登录时间（unix ms），从未登录为 None
    pub last_login_at: Option<i64>,
    /// 最后在线时间（unix ms）：名下所有终端（含已软删除）心跳时间 `last_seen_at` 的最大值，
    /// 从未在线为 None（仅列表接口填充；旧服务端响应缺省该字段时为 None）。
    #[serde(default)]
    pub last_online_at: Option<i64>,
    /// 所属用户组 id 列表（可属多个组；未分组为空，前端用组列表解析名称）。
    #[serde(default)]
    pub group_ids: Vec<String>,
    /// 允许同时注册的终端数量上限（≥1，默认 1）。
    #[serde(default = "default_max_devices")]
    pub max_devices: i64,
    /// 网络访问模式：legacy / approval_required。
    pub access_mode: String,
    /// 按用户组汇总的审批期限（同组取最晚期限，包含已到期授权）。
    pub approval_grants: Vec<UserApprovalGrantDto>,
    #[serde(default)]
    pub feishu_bindings: Vec<FeishuBindingDto>,
    /// 已注册且未删除/强制下线的终端数（仅列表接口填充）。
    #[serde(default)]
    pub device_count: i64,
    /// 当前在线终端数（仅列表接口填充）。
    #[serde(default)]
    pub online_device_count: i64,
    pub created_at: i64,
}

/// 管理端展示的用户组审批授权。expires_at 为 Unix 毫秒，独占截止时间。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserApprovalGrantDto {
    pub group_id: String,
    pub group_name: String,
    pub expires_at: i64,
}

/// max_devices 的默认值（兼容旧服务端响应缺省该字段）。
fn default_max_devices() -> i64 {
    1
}

/// 创建用户请求。password 不传则后端自动生成 12 位强密码。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateUserRequest {
    pub username: String,
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// 终端数量上限（不传默认 1）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_devices: Option<i64>,
}

/// 创建用户响应。initial_password 为明文，仅此一次返回。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateUserResponse {
    pub user: UserDto,
    pub initial_password: String,
}

/// admin 用户页顶部计数卡片（`GET /api/v1/admin/users/stats`）。
/// 各项与列表同名筛选条件的 `total` 完全一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UserStats {
    /// 全部用户（不加筛选）。
    pub total: u64,
    /// `presence=online`：至少一台终端在线。
    pub online: u64,
    /// `status=disabled`。
    pub disabled: u64,
    /// `grant=expired`：有过审批授权但已全部到期。
    pub grant_expired: u64,
}

/// 用户列表查询参数（GET /admin/users 的 query string）。
///
/// 所有筛选条件均为可选且按 AND 组合；时间参数为 unix ms（含边界）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListUsersQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// 模糊匹配 username / email
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    /// 按状态筛选："active" | "disabled"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// 排序字段，默认 created_at
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_by: Option<String>,
    /// 排序方向："asc" | "desc"（缺省按排序字段的默认方向）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_dir: Option<String>,
    /// 角色："admin" | "user"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// 所属人工分组 id；传 "none" 表示未分组用户
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    /// 访问模式："legacy" | "approval_required"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<String>,
    /// 审批授权："active"（存在未到期授权）| "expired"（仅有已到期授权）| "none"（无授权）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<String>,
    /// 飞书绑定："bound" | "unbound"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feishu: Option<String>,
    /// 终端在线情况："online"（至少一台在线）| "offline"（无在线终端）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<String>,
    /// 创建时间起（unix ms，含）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_from: Option<i64>,
    /// 创建时间止（unix ms，含）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_to: Option<i64>,
    /// 最后登录时间起（unix ms，含）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_login_from: Option<i64>,
    /// 最后登录时间止（unix ms，含）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_login_to: Option<i64>,
    /// 只看从未登录的用户
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub never_logged_in: Option<bool>,
    /// 最后在线时间起（unix ms，含）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_online_from: Option<i64>,
    /// 最后在线时间止（unix ms，含）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_online_to: Option<i64>,
    /// 只看从未在线（名下终端从未上报过心跳）的用户
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub never_online: Option<bool>,
}

/// 更新用户请求（PATCH）。支持改 status（禁用/启用）与 max_devices（终端上限），
/// 至少携带其一。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateUserRequest {
    /// "active" | "disabled"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// 终端数量上限（≥1）。调小不影响已注册终端，仅限制后续新终端注册。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_devices: Option<i64>,
}

/// 重置密码响应。new_password 为明文，仅此一次返回。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResetPasswordResponse {
    pub new_password: String,
}

/// 飞书身份状态独立于本地用户 status；未知/同步失败不会伪装成离职。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuBindingDto {
    pub union_id: String,
    pub name: String,
    pub email: String,
    pub status: String,
    pub blocked: bool,
    pub synced_at: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuLookupRequest {
    pub user_id: String,
    /// open_id / user_id / union_id
    pub id_type: String,
}

/// 按组修改已有授权；期望值用于拒绝过时页面覆盖新审批。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateGrantExpiryRequest {
    pub expires_at: i64,
    pub expected_expires_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 旧服务端响应不含 last_online_at 时按 None 反序列化（兼容旧版本）。
    #[test]
    fn user_dto_without_last_online_at_defaults_to_none() {
        let json = serde_json::json!({
            "id": "u1",
            "username": "alice",
            "email": "alice@example.com",
            "role": "user",
            "status": "active",
            "must_change_password": false,
            "last_login_at": 1000,
            "access_mode": "legacy",
            "approval_grants": [],
            "created_at": 1
        });
        let dto: UserDto = serde_json::from_value(json).unwrap();
        assert_eq!(dto.last_login_at, Some(1000));
        assert_eq!(dto.last_online_at, None);

        let mut dto = dto;
        dto.last_online_at = Some(2000);
        let value = serde_json::to_value(&dto).unwrap();
        assert_eq!(value["last_online_at"], 2000);
    }
}
