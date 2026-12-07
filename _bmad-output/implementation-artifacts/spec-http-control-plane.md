---
title: '全端显式 HTTP 控制面支持'
type: 'feature'
created: '2026-12-05'
status: 'done'
baseline_commit: 'a7a342cc99767111ee776d1764fd4f4b93456676'
context: ['AGENTS.md']
---

<frozen-after-approval reason="用户明确要求调整代码支持 HTTP">

## Intent

**问题：** 无证书部署受到客户端、飞书回调、更新服务和混淆配置中的 HTTPS 限制。

**方案：** 支持用户明确填写的 HTTP 源地址，覆盖服务端、管理后台、Android、桌面、CLI 和网关代理；保留 HTTPS 默认值和验证。

## Boundaries & Constraints

**必须：** HTTP 明文风险可见；地址不得携带账号、查询参数或片段；保留设备授权、令牌、混淆、签名和摘要校验；凭据和更新请求限制同源。

**禁止：** HTTPS 失败后降级；忽略证书错误；修改加密协议、权限、数据库内容、版本号或线上服务；本轮不推送、发布、部署。

## I/O & Edge-Case Matrix

| 输入 | 预期 |
|---|---|
| 显式 `http://host:port` | 登录、设备身份、心跳、更新和回调可用 |
| HTTPS 或省略协议的现有界面输入 | 保留 HTTPS 默认及严格证书验证 |
| 地址含账号、路径、query 或 fragment | 源地址校验拒绝；回调仅允许既定路径 |
| 请求跨源重定向、HTTPS 转 HTTP | 不转发凭据，不下载更新 |
| HTTP 更新包遭篡改 | 签名或摘要检查失败，禁止安装 |
| HTTP 控制面启用混淆 | 仍要求合法 PSK 和原有设备授权 |

</frozen-after-approval>

## Code Map

- `crates/vpn-cli/src/api.rs`、`update.rs`：控制面请求和签名更新。
- `crates/vpn-server/src/services/`：网络、集成、更新镜像设置。
- `crates/vpn-server/src/cluster_gateway.rs`：网关代理控制面地址。
- `mobile/android/app/src/main/`：连接类型、地址验证、下载和明文策略。
- `desktop/src-tauri/src/commands.rs`、`desktop/src/App.tsx`：登录、回调和更新。
- `frontend/src/pages/IntegrationSettingsPage.tsx`：回调输入说明。

## Tasks & Acceptance

- [x] CLI：HTTP 设备凭据和同源请求；签名更新接受显式 HTTP。
- [x] 服务端：回调及镜像允许 HTTP；混淆解除 HTTPS 前提，保留 PSK；网关代理兼容 HTTP。
- [x] Android：连接、恢复会话、下载支持 HTTP；拒绝跨源跳转并展示风险提示。
- [x] 桌面：密码和飞书登录、精确回调导航、更新支持 HTTP；保留更新签名。
- [x] 后台和文档：说明配置、风险、更新和非默认端口，不要求开启 80。
- [x] 验证矩阵，包括真实本地 HTTP 登录、设备头、重定向隔离和更新边界。

**验收：** Given 显式 HTTP 地址，when 登录并恢复连接，then 不因协议限制失败，设备身份照常发送。Given HTTPS 地址，when 证书错误或跳转降级，then 拒绝连接。Given HTTP 更新源，when 内容不可信，then 原有签名和摘要检查仍拒绝安装。Given 单机或集群模式，when 配置 HTTP，then 原有授权与租约检查不变。

## Spec Change Log

- 调查澄清：路径拒绝适用于原本仅接受根源的镜像、CLI 更新和网关配置，以及非法回调路径；桌面更新和 API 原已支持的合法前缀继续兼容。

## Design Notes

Tauri 更新插件若需要允许 HTTP 传输，仅打开该传输选项；无效证书和主机名验证仍保持开启。更新清单、包 URL 和所有重定向均限制为所选服务端源。飞书平台本身的授权与取票 API 继续使用 HTTPS。

## Verification

- Rust：相关服务端、CLI 和网关单元/集成测试及 Clippy。
- Android：离线 JVM 单元测试、适当构建检查。
- 桌面：TypeScript 构建、Rust 检查及相关测试。
- 后台：生产构建和 lint。
- 三种独立审查；记录真实运行结果和平台验证限制。

## 实现验证记录

- CLI：179 单元测试、11 个 API 集成测试、2 个 IPC 测试通过。HTTP 本地真实请求校验设备头、Bearer，以及跨源 307 下的密码和身份隔离。
- 服务端：317 单元测试通过，1 个既有测试忽略；包含 HTTP 混淆必须配置 PSK、HTTP 回调与镜像校验。
- Android：离线 `testDebugUnitTest -x buildRust` 通过，覆盖 HTTP 源和 APK 同源协议/端口限制；未执行 Android 真机连接。
- 桌面：更新 URL 2 个测试、命令测试通过；HTTP 回调导航仅放行指定源及路径。macOS 仅为 WebContent 设置 ATS 例外；未执行系统 WebView 的实际飞书扫码。
- 前后端生产构建及后台 lint 通过。Rust CLI/服务端和桌面严格 Clippy 通过。版本号、线上配置及服务均未修改。

## 审查与修正

- 盲审与边界审查无新增缺陷；验收审查发现两项局部问题，均按 patch 处理，无需改变需求。
- HTTP 飞书回调统一为服务端已有的根路径，同时保留 API 前缀；补充拒绝错误前缀的测试。桌面命令 8 测试和严格 Clippy 复测通过。
- 删除 CLI 更新文档中过时的“拒绝 HTTP”。后台提示缩进整理后，lint 和生产构建复测通过。
- 验收审查已复核两项修正闭环。Linux 网关实机、Android 真机与 macOS WebView 扫码仍未执行。

## Suggested Review Order

**连接与设备身份**

- 控制面地址与设备身份
  [api.rs:137](../../crates/vpn-cli/src/api.rs#L137)

- HTTP 混淆配置仍要求 PSK
  [network_settings_service.rs:422](../../crates/vpn-server/src/services/network_settings_service.rs#L422)

**回调与更新边界**

- 飞书回调与 API 前缀独立校验
  [commands.rs:248](../../desktop/src-tauri/src/commands.rs#L248)

- 更新源、包和重定向维持同源
  [updates.rs:30](../../desktop/src-tauri/src/updates.rs#L30)

- Android HTTP 连接及恢复
  [Api.kt:101](../../mobile/android/app/src/main/java/com/biubiu/vpn/Api.kt#L101)

**测试与使用说明**

- HTTP 设备头与跨源回归
  [api_client.rs:496](../../crates/vpn-cli/tests/api_client.rs#L496)

- 无证书部署与风险说明
  [deployment.md:56](../../docs/deployment.md#L56)
