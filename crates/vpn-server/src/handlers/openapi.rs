//! OpenAPI description for external integrations.

use axum::Json;
use serde_json::{json, Value};

/// GET /api/v1/openapi.json
///
/// Public, read-only OpenAPI 3.1 document. External systems can import this
/// into Swagger UI, Apifox, Postman, or code generators.
pub async fn openapi_json() -> Json<Value> {
    Json(json!({
        "openapi": "3.1.0",
        "info": {
            "title": "易链开放 API",
            "version": env!("CARGO_PKG_VERSION"),
            "description": "易链管理端与客户端对外 REST API。飞书审批外部选项使用请求体 token；其余公开接口见各 operation 的 security 配置。"
        },
        "servers": [
            { "url": "/", "description": "当前服务" }
        ],
        "tags": [
            { "name": "Health", "description": "健康检查" },
            { "name": "Auth", "description": "初始化、登录、刷新、登出、改密" },
            { "name": "Integrations", "description": "第三方系统回调与数据源" },
            { "name": "System", "description": "服务端状态与 LAN 路由" },
            { "name": "Users", "description": "用户生命周期管理" },
            { "name": "Groups", "description": "用户组与组路由" },
            { "name": "Subnets", "description": "网段目录" },
            { "name": "Peers", "description": "客户端节点注册、心跳、配置下载" },
            { "name": "AdminPeers", "description": "管理员节点治理" },
            { "name": "Audit", "description": "审计日志" },
            { "name": "Backup", "description": "备份与恢复" }
        ],
        "security": [{ "bearerAuth": [] }],
        "paths": {
            "/health": {
                "get": {
                    "tags": ["Health"],
                    "summary": "健康检查",
                    "security": [],
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/traffic": {
                "get": {
                    "tags": ["System"],
                    "summary": "管理员查看终端流量统计",
                    "description": "客户端视角的上传、下载计数与速率。日期按北京时间汇总，历史从启用采集后开始。",
                    "parameters": [{
                        "name": "days", "in": "query",
                        "schema": { "type": "integer", "enum": [1, 7, 30], "default": 1 }
                    }],
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/auth/setup-status": {
                "get": {
                    "tags": ["Auth"],
                    "summary": "查询是否需要首次初始化",
                    "security": [],
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/auth/first-time-setup": {
                "post": {
                    "tags": ["Auth"],
                    "summary": "创建首位管理员",
                    "security": [],
                    "requestBody": { "$ref": "#/components/requestBodies/FirstTimeSetup" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/auth/login": {
                "post": {
                    "tags": ["Auth"],
                    "summary": "登录并获取 access/refresh token",
                    "security": [],
                    "requestBody": { "$ref": "#/components/requestBodies/Login" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/auth/feishu/config": {
                "get": {
                    "tags": ["Auth"], "summary": "探测飞书登录是否可用", "security": [],
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/auth/feishu/start": {
                "post": {
                    "tags": ["Auth"], "summary": "发起飞书 OAuth 登录", "security": [],
                    "parameters": [
                        { "name": "client", "in": "query", "required": false, "description": "Android 客户端传 android，授权完成后回跳易链；省略时保留桌面端流程", "schema": { "type": "string", "enum": ["android"] } }
                    ],
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/auth/feishu/callback": {
                "get": {
                    "tags": ["Auth"], "summary": "飞书 OAuth 固定服务端回调", "security": [],
                    "parameters": [
                        { "name": "state", "in": "query", "required": true, "schema": { "type": "string" } },
                        { "name": "code", "in": "query", "schema": { "type": "string" } },
                        { "name": "error", "in": "query", "schema": { "type": "string" } }
                    ],
                    "responses": { "200": { "description": "不含 token 的授权结果 HTML" } }
                }
            },
            "/api/v1/auth/feishu/poll": {
                "post": {
                    "tags": ["Auth"], "summary": "一次性领取飞书登录结果", "security": [],
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/integrations/feishu/approval-options/{source}": {
                "post": {
                    "tags": ["Integrations"],
                    "summary": "获取飞书审批外部选项",
                    "description": "当前 source 支持 subnets、user_groups 和兼容别名 user-groups。使用请求体 token 校验来源；首版仅支持明文 result，飞书后台 Key 应留空。",
                    "security": [],
                    "parameters": [{
                        "name": "source", "in": "path", "required": true,
                        "schema": { "type": "string", "enum": ["subnets", "user_groups", "user-groups"] }
                    }],
                    "requestBody": { "$ref": "#/components/requestBodies/FeishuExternalOptions" },
                    "responses": {
                        "200": { "$ref": "#/components/responses/FeishuExternalOptions" },
                        "400": { "$ref": "#/components/responses/FeishuExternalOptions" },
                        "401": { "$ref": "#/components/responses/FeishuExternalOptions" },
                        "404": { "$ref": "#/components/responses/FeishuExternalOptions" },
                        "500": { "$ref": "#/components/responses/FeishuExternalOptions" },
                        "503": { "$ref": "#/components/responses/FeishuExternalOptions" },
                        "504": { "$ref": "#/components/responses/FeishuExternalOptions" }
                    }
                }
            },
            "/api/v1/integrations/feishu/approval-events": {
                "post": {
                    "tags": ["Integrations"],
                    "summary": "接收加密的飞书网络授权审批事件",
                    "description": "普通事件校验时间窗、X-Lark-Signature、AES-CBC 密文和 Verification Token 后持久化并快速 ACK；URL challenge 可不带签名头，但仍须通过解密和 token 校验。",
                    "security": [],
                    "parameters": [
                        { "name": "X-Lark-Request-Timestamp", "in": "header", "required": false, "schema": { "type": "string" } },
                        { "name": "X-Lark-Request-Nonce", "in": "header", "required": false, "schema": { "type": "string" } },
                        { "name": "X-Lark-Signature", "in": "header", "required": false, "schema": { "type": "string" } }
                    ],
                    "requestBody": { "required": true, "content": { "application/json": { "schema": { "type": "object", "required": ["encrypt"], "properties": { "encrypt": { "type": "string" } } } } } },
                    "responses": {
                        "200": { "description": "事件 ACK 或 URL challenge" },
                        "400": { "description": "验签、解密、token 或载荷校验失败" },
                        "503": { "description": "飞书审批未配置" }
                    }
                }
            },
            "/api/v1/auth/refresh": {
                "post": {
                    "tags": ["Auth"],
                    "summary": "刷新 access token",
                    "security": [],
                    "requestBody": { "$ref": "#/components/requestBodies/Refresh" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/auth/logout": {
                "post": {
                    "tags": ["Auth"],
                    "summary": "注销 refresh token",
                    "requestBody": { "$ref": "#/components/requestBodies/Logout" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/auth/change-password": {
                "post": {
                    "tags": ["Auth"],
                    "summary": "修改当前用户密码",
                    "requestBody": { "$ref": "#/components/requestBodies/ChangePassword" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/auth/me/groups": {
                "get": {
                    "tags": ["Auth"],
                    "summary": "查询当前用户的权限组及到期时间(expires_at 为空表示长期有效)",
                    "security": [{"bearerAuth": []}],
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/system/restart": {
                "post": {
                    "summary": "管理员重启服务端并应用已保存配置",
                    "security": [{"bearerAuth": []}],
                    "responses": {
                        "200": {"description": "重启请求已接受"},
                        "403": {"description": "需要管理员权限"},
                        "500": {"description": "在线重启不可用"}
                    }
                }
            },
            "/api/v1/admin/system/info": {
                "get": {
                    "tags": ["System"],
                    "summary": "查询服务端运行信息",
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/system/routes": {
                "put": {
                    "tags": ["System"],
                    "summary": "更新服务端 LAN 网段",
                    "requestBody": { "$ref": "#/components/requestBodies/Routes" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/integrations/settings": {
                "get": {
                    "tags": ["Integrations"],
                    "summary": "读取脱敏的飞书集成 applied/desired 配置",
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                },
                "put": {
                    "tags": ["Integrations"],
                    "summary": "原子保存飞书集成 desired 配置（重启后生效）",
                    "description": "秘密只支持保持、替换或显式清除，响应仅返回是否已设置。",
                    "responses": {
                        "200": { "$ref": "#/components/responses/Envelope" },
                        "400": { "$ref": "#/components/responses/Envelope" }
                    }
                }
            },
            "/api/v1/admin/integrations/feishu/approval-subscription": {
                "get": {
                    "tags": ["Integrations"],
                    "summary": "管理员查询当前已应用配置的审批订阅执行记录",
                    "description": "返回 app_id、approval_code、last_success_at（Unix 毫秒或 null）及 can_subscribe。本系统历史成功记录不代表飞书实时订阅状态；无记录也不代表未在其他地方订阅。",
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                },
                "post": {
                    "tags": ["Integrations"],
                    "summary": "管理员手动订阅飞书审批定义",
                    "description": "使用当前已应用的配置调用飞书，成功后持久化执行时间。配置未启用或待重启时拒绝执行。可重复执行，不根据历史记录跳过请求。",
                    "responses": {
                        "200": { "$ref": "#/components/responses/Envelope" },
                        "400": { "$ref": "#/components/responses/Envelope" },
                        "401": { "$ref": "#/components/responses/Envelope" },
                        "403": { "$ref": "#/components/responses/Envelope" }
                    }
                }
            },
            "/api/v1/admin/users/stats": {
                "get": {
                    "tags": ["Users"],
                    "summary": "用户计数（全部 / 终端在线 / 已禁用 / 审批已到期），与列表同名筛选的 total 一致",
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/users": {
                "get": {
                    "tags": ["Users"],
                    "summary": "分页查询用户",
                    "parameters": [
                        { "$ref": "#/components/parameters/Page" },
                        { "$ref": "#/components/parameters/PageSize" },
                        { "name": "search", "in": "query", "description": "模糊匹配用户名 / 邮箱，或精确匹配用户 id", "schema": { "type": "string" } },
                        { "name": "status", "in": "query", "schema": { "type": "string", "enum": ["active", "disabled"] } },
                        { "name": "role", "in": "query", "schema": { "type": "string", "enum": ["admin", "user"] } },
                        { "name": "group_id", "in": "query", "description": "人工分组 id；none 表示未分组", "schema": { "type": "string" } },
                        { "name": "access_mode", "in": "query", "schema": { "type": "string", "enum": ["legacy", "approval_required"] } },
                        { "name": "grant", "in": "query", "description": "审批授权状态", "schema": { "type": "string", "enum": ["active", "expired", "none"] } },
                        { "name": "feishu", "in": "query", "schema": { "type": "string", "enum": ["bound", "unbound"] } },
                        { "name": "presence", "in": "query", "description": "是否有在线终端", "schema": { "type": "string", "enum": ["online", "offline"] } },
                        { "name": "created_from", "in": "query", "schema": { "type": "integer", "format": "int64" } },
                        { "name": "created_to", "in": "query", "schema": { "type": "integer", "format": "int64" } },
                        { "name": "last_login_from", "in": "query", "schema": { "type": "integer", "format": "int64" } },
                        { "name": "last_login_to", "in": "query", "schema": { "type": "integer", "format": "int64" } },
                        { "name": "never_logged_in", "in": "query", "schema": { "type": "boolean" } },
                        { "name": "last_online_from", "in": "query", "description": "最后在线时间起（名下终端心跳时间最大值）", "schema": { "type": "integer", "format": "int64" } },
                        { "name": "last_online_to", "in": "query", "description": "最后在线时间止（名下终端心跳时间最大值）", "schema": { "type": "integer", "format": "int64" } },
                        { "name": "never_online", "in": "query", "description": "只看名下终端从未上报心跳的用户", "schema": { "type": "boolean" } },
                        { "name": "order_by", "in": "query", "schema": { "type": "string", "enum": ["created_at", "username", "last_login_at", "last_online_at"] } },
                        { "name": "order_dir", "in": "query", "schema": { "type": "string", "enum": ["asc", "desc"] } }
                    ],
                    "responses": { "200": { "$ref": "#/components/responses/EnvelopePage" } }
                },
                "post": {
                    "tags": ["Users"],
                    "summary": "创建用户",
                    "requestBody": { "$ref": "#/components/requestBodies/CreateUser" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/users/{id}": {
                "patch": {
                    "tags": ["Users"],
                    "summary": "更新用户状态或终端上限",
                    "parameters": [{ "$ref": "#/components/parameters/Id" }],
                    "requestBody": { "$ref": "#/components/requestBodies/UpdateUser" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                },
                "delete": {
                    "tags": ["Users"],
                    "summary": "删除用户",
                    "parameters": [{ "$ref": "#/components/parameters/Id" }],
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/users/{id}/reset-password": {
                "post": {
                    "tags": ["Users"],
                    "summary": "重置用户密码",
                    "parameters": [{ "$ref": "#/components/parameters/Id" }],
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/users/{id}/groups": {
                "put": {
                    "tags": ["Users"],
                    "summary": "全量设置用户所属组",
                    "parameters": [{ "$ref": "#/components/parameters/Id" }],
                    "requestBody": { "$ref": "#/components/requestBodies/UserGroups" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/groups": {
                "get": {
                    "tags": ["Groups"],
                    "summary": "查询用户组",
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                },
                "post": {
                    "tags": ["Groups"],
                    "summary": "创建用户组",
                    "requestBody": { "$ref": "#/components/requestBodies/Group" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/groups/{id}": {
                "patch": {
                    "tags": ["Groups"],
                    "summary": "更新用户组",
                    "parameters": [{ "$ref": "#/components/parameters/Id" }],
                    "requestBody": { "$ref": "#/components/requestBodies/Group" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                },
                "delete": {
                    "tags": ["Groups"],
                    "summary": "删除用户组",
                    "parameters": [{ "$ref": "#/components/parameters/Id" }],
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/subnets": {
                "get": {
                    "tags": ["Subnets"],
                    "summary": "查询网段目录",
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                },
                "post": {
                    "tags": ["Subnets"],
                    "summary": "创建网段",
                    "requestBody": { "$ref": "#/components/requestBodies/Subnet" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/subnets/{id}": {
                "patch": {
                    "tags": ["Subnets"],
                    "summary": "更新网段",
                    "parameters": [{ "$ref": "#/components/parameters/Id" }],
                    "requestBody": { "$ref": "#/components/requestBodies/Subnet" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                },
                "delete": {
                    "tags": ["Subnets"],
                    "summary": "删除网段",
                    "parameters": [{ "$ref": "#/components/parameters/Id" }],
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/peers/register": {
                "post": {
                    "tags": ["Peers"],
                    "summary": "客户端注册或续约节点",
                    "requestBody": { "$ref": "#/components/requestBodies/PeerRegister" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/peers/heartbeat": {
                "post": {
                    "tags": ["Peers"],
                    "summary": "客户端心跳上报",
                    "requestBody": { "$ref": "#/components/requestBodies/PeerHeartbeat" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/peers/me": {
                "delete": {
                    "tags": ["Peers"],
                    "summary": "注销当前客户端节点",
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/peers/me/config": {
                "get": {
                    "tags": ["Peers"],
                    "summary": "下载当前节点 WireGuard 配置",
                    "responses": {
                        "200": {
                            "description": "WireGuard config",
                            "content": { "text/plain": { "schema": { "type": "string" } } }
                        }
                    }
                }
            },
            "/api/v1/admin/peers/stats": {
                "get": {
                    "tags": ["AdminPeers"],
                    "summary": "节点计数（全部 / 在线 / 离线 / 站点网关），与列表同名筛选的 total 一致",
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/peers": {
                "get": {
                    "tags": ["AdminPeers"],
                    "summary": "分页查询节点",
                    "parameters": [
                        { "$ref": "#/components/parameters/Page" },
                        { "$ref": "#/components/parameters/PageSize" },
                        { "name": "search", "in": "query", "description": "模糊匹配用户名 / 邮箱 / 设备名 / 虚拟 IP / endpoint / 公钥", "schema": { "type": "string" } },
                        { "name": "status", "in": "query", "schema": { "type": "string", "enum": ["online", "offline", "deleted", "force_removed"] } },
                        { "name": "user_id", "in": "query", "schema": { "type": "string" } },
                        { "name": "group_id", "in": "query", "description": "所属用户的分组 id；none 表示未分组", "schema": { "type": "string" } },
                        { "name": "site_gateway", "in": "query", "schema": { "type": "string", "enum": ["yes", "no"] } },
                        { "name": "os", "in": "query", "description": "操作系统关键字", "schema": { "type": "string" } },
                        { "name": "client_version", "in": "query", "description": "客户端版本前缀", "schema": { "type": "string" } },
                        { "name": "gateway_id", "in": "query", "description": "集群当前网关 id；local 为内置网关", "schema": { "type": "string" } },
                        { "name": "last_seen_from", "in": "query", "schema": { "type": "integer", "format": "int64" } },
                        { "name": "last_seen_to", "in": "query", "schema": { "type": "integer", "format": "int64" } },
                        { "name": "created_from", "in": "query", "schema": { "type": "integer", "format": "int64" } },
                        { "name": "created_to", "in": "query", "schema": { "type": "integer", "format": "int64" } },
                        { "name": "order_by", "in": "query", "schema": { "type": "string", "enum": ["last_seen_at", "created_at", "device_name", "username", "vpn_ip"] } },
                        { "name": "order_dir", "in": "query", "schema": { "type": "string", "enum": ["asc", "desc"] } }
                    ],
                    "responses": { "200": { "$ref": "#/components/responses/EnvelopePage" } }
                }
            },
            "/api/v1/admin/peers/{id}": {
                "patch": {
                    "tags": ["AdminPeers"],
                    "summary": "更新节点站点网关网段",
                    "parameters": [{ "$ref": "#/components/parameters/Id" }],
                    "requestBody": { "$ref": "#/components/requestBodies/PeerRoutes" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                },
                "delete": {
                    "tags": ["AdminPeers"],
                    "summary": "强制下线节点",
                    "parameters": [{ "$ref": "#/components/parameters/Id" }],
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/peers/{id}/purge": {
                "delete": {
                    "tags": ["AdminPeers"],
                    "summary": "彻底删除节点并回收虚拟 IP",
                    "parameters": [{ "$ref": "#/components/parameters/Id" }],
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/peer-events": {
                "get": {
                    "tags": ["AdminPeers"],
                    "summary": "查询节点变更记录",
                    "parameters": [
                        { "name": "peer_id", "in": "query", "schema": { "type": "string" } },
                        { "name": "limit", "in": "query", "schema": { "type": "integer", "default": 20 } }
                    ],
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/audit-health": {
                "get": {"tags":["Audit"],"summary":"审计写入健康计数（进程启动后累计，管理员）","responses":{"200":{"$ref":"#/components/responses/Envelope"}}}
            },
            "/api/v1/admin/audit-logs": {
                "get": {
                    "tags": ["Audit"],
                    "summary": "分页查询审计日志",
                    "parameters": [
                        { "$ref": "#/components/parameters/Page" },
                        { "$ref": "#/components/parameters/PageSize" },
                        { "name": "user_id", "in": "query", "schema": { "type": "string" } },
                        { "name": "action", "in": "query", "schema": { "type": "string" } },
                        { "name": "resource", "in": "query", "schema": { "type": "string" } },
                        { "name": "username", "in": "query", "schema": { "type": "string" } },
                        { "name": "category", "in": "query", "schema": { "type": "string" } },
                        { "name": "outcome", "in": "query", "schema": { "type": "string", "enum": ["success", "failed"] } },
                        { "name": "from", "in": "query", "schema": { "type": "integer", "format": "int64" } },
                        { "name": "to", "in": "query", "schema": { "type": "integer", "format": "int64" } },
                        { "name": "ip", "in": "query", "description": "来源 IP 子串", "schema": { "type": "string" } },
                        { "name": "keyword", "in": "query", "description": "模糊匹配操作者 / 动作 / 目标 / IP / 操作者 id", "schema": { "type": "string" } }
                    ],
                    "responses": { "200": { "$ref": "#/components/responses/EnvelopePage" } }
                }
            },
            "/api/v1/admin/api-keys": {
                "get": {
                    "tags": ["Auth"],
                    "summary": "查询服务账号 API Key",
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                },
                "post": {
                    "tags": ["Auth"],
                    "summary": "创建服务账号 API Key",
                    "description": "明文 key 只在创建时返回一次，服务端仅保存哈希。",
                    "requestBody": { "$ref": "#/components/requestBodies/CreateApiKey" },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/api-keys/{id}": {
                "delete": {
                    "tags": ["Auth"],
                    "summary": "吊销服务账号 API Key",
                    "parameters": [{ "$ref": "#/components/parameters/Id" }],
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            },
            "/api/v1/admin/backup": {
                "get": {
                    "tags": ["Backup"],
                    "summary": "下载系统备份",
                    "responses": {
                        "200": {
                            "description": "Backup JSON",
                            "content": { "application/json": { "schema": { "type": "object" } } }
                        }
                    }
                }
            },
            "/api/v1/admin/backup/restore": {
                "post": {
                    "tags": ["Backup"],
                    "summary": "恢复系统备份",
                    "requestBody": {
                        "required": true,
                        "content": { "application/json": { "schema": { "type": "object" } } }
                    },
                    "responses": { "200": { "$ref": "#/components/responses/Envelope" } }
                }
            }
        },
        "components": {
            "securitySchemes": {
                "bearerAuth": {
                    "type": "http",
                    "scheme": "bearer",
                    "bearerFormat": "JWT"
                }
            },
            "parameters": {
                "Id": {
                    "name": "id",
                    "in": "path",
                    "required": true,
                    "schema": { "type": "string" }
                },
                "Page": {
                    "name": "page",
                    "in": "query",
                    "schema": { "type": "integer", "minimum": 1, "default": 1 }
                },
                "PageSize": {
                    "name": "page_size",
                    "in": "query",
                    "schema": { "type": "integer", "minimum": 1, "maximum": 100, "default": 20 }
                }
            },
            "requestBodies": {
                "Login": { "required": true, "content": { "application/json": { "schema": { "$ref": "#/components/schemas/LoginRequest" } } } },
                "Refresh": { "required": true, "content": { "application/json": { "schema": { "$ref": "#/components/schemas/RefreshRequest" } } } },
                "Logout": { "required": true, "content": { "application/json": { "schema": { "$ref": "#/components/schemas/LogoutRequest" } } } },
                "ChangePassword": { "required": true, "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ChangePasswordRequest" } } } },
                "FirstTimeSetup": { "required": true, "content": { "application/json": { "schema": { "$ref": "#/components/schemas/FirstTimeSetupRequest" } } } },
                "CreateApiKey": { "required": true, "content": { "application/json": { "schema": { "$ref": "#/components/schemas/CreateApiKeyRequest" } } } },
                "CreateUser": { "required": true, "content": { "application/json": { "schema": { "$ref": "#/components/schemas/CreateUserRequest" } } } },
                "UpdateUser": { "required": true, "content": { "application/json": { "schema": { "$ref": "#/components/schemas/UpdateUserRequest" } } } },
                "UserGroups": { "required": true, "content": { "application/json": { "schema": { "type": "object", "required": ["group_ids"], "properties": { "group_ids": { "type": "array", "items": { "type": "string" } } } } } } },
                "Group": { "required": true, "content": { "application/json": { "schema": { "$ref": "#/components/schemas/GroupRequest" } } } },
                "Subnet": { "required": true, "content": { "application/json": { "schema": { "$ref": "#/components/schemas/SubnetRequest" } } } },
                "Routes": { "required": true, "content": { "application/json": { "schema": { "type": "object", "required": ["routes"], "properties": { "routes": { "type": "array", "items": { "type": "string", "example": "192.168.10.0/24" } } } } } } },
                "PeerRoutes": { "required": true, "content": { "application/json": { "schema": { "type": "object", "required": ["routed_subnets"], "properties": { "routed_subnets": { "type": "array", "items": { "type": "string", "example": "192.168.10.0/24" } } } } } } },
                "PeerRegister": { "required": true, "content": { "application/json": { "schema": { "$ref": "#/components/schemas/PeerRegisterRequest" } } } },
                "PeerHeartbeat": { "required": true, "content": { "application/json": { "schema": { "$ref": "#/components/schemas/PeerHeartbeatRequest" } } } }
                ,"FeishuExternalOptions": { "required": true, "content": { "application/json": { "schema": { "$ref": "#/components/schemas/FeishuExternalOptionsRequest" } } } }
            },
            "responses": {
                "Envelope": {
                    "description": "统一响应信封",
                    "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ApiResponse" } } }
                },
                "EnvelopePage": {
                    "description": "统一分页响应信封",
                    "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ApiResponsePage" } } }
                },
                "FeishuExternalOptions": {
                    "description": "飞书审批外部选项协议响应",
                    "content": { "application/json": { "schema": { "$ref": "#/components/schemas/FeishuExternalOptionsResponse" } } }
                }
            },
            "schemas": {
                "ApiResponse": {
                    "type": "object",
                    "required": ["code", "message", "data", "timestamp", "request_id"],
                    "properties": {
                        "code": { "type": "integer", "description": "业务码，0 表示成功" },
                        "message": { "type": "string" },
                        "data": { "description": "业务数据，错误时为 null" },
                        "timestamp": { "type": "integer", "format": "int64" },
                        "request_id": { "type": "string" }
                    }
                },
                "ApiResponsePage": {
                    "allOf": [{ "$ref": "#/components/schemas/ApiResponse" }]
                },
                "FeishuExternalOptionsRequest": {
                    "type": "object",
                    "required": ["token"],
                    "properties": {
                        "token": { "type": "string", "format": "password", "minLength": 32, "maxLength": 512 },
                        "user_id": { "type": "string" },
                        "employee_id": { "type": "string" },
                        "linkage_params": { "type": "object", "additionalProperties": true },
                        "page_token": { "type": "string", "maxLength": 4096 },
                        "query": { "type": "string", "maxLength": 256 },
                        "locale": { "type": "string", "enum": ["zh_cn", "en_us", "ja_jp"], "description": "请求语言；当前响应始终包含 zh_cn 默认资源" }
                    }
                },
                "FeishuExternalOptionsResponse": {
                    "type": "object",
                    "required": ["code", "msg", "data"],
                    "properties": {
                        "code": { "type": "integer", "description": "0 表示成功" },
                        "msg": { "type": "string" },
                        "data": {
                            "type": ["object", "null"],
                            "properties": {
                                "result": {
                                    "type": "object",
                                    "required": ["options", "i18nResources", "hasMore"],
                                    "properties": {
                                        "options": { "type": "array", "items": { "$ref": "#/components/schemas/FeishuExternalOption" } },
                                        "i18nResources": { "type": "array", "items": { "$ref": "#/components/schemas/FeishuI18nResource" } },
                                        "hasMore": { "type": "boolean" },
                                        "nextPageToken": { "type": "string" }
                                    }
                                }
                            }
                        }
                    }
                },
                "FeishuExternalOption": {
                    "type": "object", "required": ["id", "value"],
                    "properties": {
                        "id": { "type": "string" },
                        "value": { "type": "string" },
                        "isDefault": { "type": "boolean" }
                    }
                },
                "FeishuI18nResource": {
                    "type": "object", "required": ["locale", "isDefault", "texts"],
                    "properties": {
                        "locale": { "type": "string" },
                        "isDefault": { "type": "boolean" },
                        "texts": { "type": "object", "additionalProperties": { "type": "string" } }
                    }
                },
                "LoginRequest": {
                    "type": "object",
                    "required": ["username", "password"],
                    "properties": {
                        "username": { "type": "string" },
                        "password": { "type": "string", "format": "password" }
                    }
                },
                "RefreshRequest": {
                    "type": "object",
                    "required": ["refresh_token"],
                    "properties": { "refresh_token": { "type": "string" } }
                },
                "LogoutRequest": {
                    "type": "object",
                    "required": ["refresh_token"],
                    "properties": { "refresh_token": { "type": "string" } }
                },
                "ChangePasswordRequest": {
                    "type": "object",
                    "required": ["old_password", "new_password"],
                    "properties": {
                        "old_password": { "type": "string", "format": "password" },
                        "new_password": { "type": "string", "format": "password" }
                    }
                },
                "FirstTimeSetupRequest": {
                    "type": "object",
                    "required": ["username", "email", "password"],
                    "properties": {
                        "username": { "type": "string" },
                        "email": { "type": "string", "format": "email" },
                        "password": { "type": "string", "format": "password" }
                    }
                },
                "CreateApiKeyRequest": {
                    "type": "object",
                    "required": ["name"],
                    "properties": {
                        "name": { "type": "string", "example": "billing-system" },
                        "scopes": {
                            "type": "array",
                            "items": { "type": "string" },
                            "default": ["admin:*"],
                            "description": "权限范围。当前版本存储 scope，认证时按 admin 服务账号处理；细粒度拦截可后续启用。"
                        }
                    }
                },
                "CreateUserRequest": {
                    "type": "object",
                    "required": ["username", "email"],
                    "properties": {
                        "username": { "type": "string" },
                        "email": { "type": "string", "format": "email" },
                        "password": { "type": "string", "format": "password" },
                        "max_devices": { "type": "integer", "minimum": 1, "default": 1 }
                    }
                },
                "UpdateUserRequest": {
                    "type": "object",
                    "properties": {
                        "status": { "type": "string", "enum": ["active", "disabled"] },
                        "max_devices": { "type": "integer", "minimum": 1 }
                    }
                },
                "GroupRequest": {
                    "type": "object",
                    "required": ["name"],
                    "properties": {
                        "name": { "type": "string" },
                        "routed_subnets": { "type": "array", "items": { "type": "string" } }
                    }
                },
                "SubnetRequest": {
                    "type": "object",
                    "required": ["name", "cidr"],
                    "properties": {
                        "name": { "type": "string" },
                        "cidr": { "type": "string", "example": "10.10.0.0/24" },
                        "description": { "type": "string" }
                    }
                },
                "PeerRegisterRequest": {
                    "type": "object",
                    "required": ["device_name", "wg_public_key"],
                    "properties": {
                        "device_name": { "type": "string" },
                        "wg_public_key": { "type": "string" },
                        "os_info": { "type": "string" },
                        "client_version": { "type": "string" }
                    }
                },
                "PeerHeartbeatRequest": {
                    "type": "object",
                    "properties": {
                        "endpoint": { "type": "string" },
                        "wg_public_key": { "type": "string" },
                        "rtt_ms": { "type": "integer", "format": "int64" },
                        "loss_pct": { "type": "number" }
                    }
                }
            }
        }
    }))
}
