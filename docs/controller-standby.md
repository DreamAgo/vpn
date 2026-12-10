# 控制器主备

控制器（`vpn-server` 主进程）保存全部控制面状态，包括用户、设备、VPN 地址、网关目录、选举状态和审计日志。客户端 API 与网关代理的租约同步都依赖它。网关主节点选举只能解决"网关坏了"，控制器本身仍是单点。

本方案增加一台**备用控制器**：

- 控制面 SQLite 由 Litestream 持续复制到备机。
- 原主故障时，运维在备机上执行一次提升脚本，由备机接管。
- 客户端和网关代理都能记住多个控制地址，自动切换到新主。

不引入外部协调组件，也不做自动切主。

## 设计要点

| 问题 | 做法 |
| --- | --- |
| 状态复制 | Litestream 读取 SQLite WAL，经 SFTP 写入备机目录，`sync-interval` 1 秒（RPO 约 1 秒）。备机平时**不运行** `vpn-server`。 |
| 切换 | 手动执行 `promote.sh`：从副本恢复数据库，执行 `vpn-server promote`，拉起互联接口，再启动服务。 |
| 防双主 | 数据库 `system_config.controller_active_v1` 记录 `{node_id, epoch, since}`。只有记录中的节点能启动，提升时代际加 1。控制器通过 `VPN_CONTROLLER_PEERS` 互查 `GET /api/v1/controller/status`。发现对端代际更高的活动控制器时，拒绝启动或立即退出，退出码为 75。 |
| 客户端入口 | 每个 API 响应携带 `X-Vpn-Control-Urls`（全部控制地址）和 `X-Vpn-Controller-Epoch`（代际）。客户端保存地址列表；遇到连接失败、超时或入口返回 502/503/504 时，按顺序尝试下一个地址，并忽略代际低于已知值的响应。 |
| 网关代理 | `VPN_GATEWAY_CONTROL_URL` 可写多个地址，用逗号分隔。同步失败时轮换到下一个地址，同步响应中的 `controller_epoch` 低于已见值时拒绝应用，避免跟随旧主。 |
| 互联隧道 | 备机使用与原主**相同的互联私钥和地址**，`wg-quick@wg-*` 平时关闭。提升时启动接口并主动握手，网关端 WireGuard 会漫游到新的对端地址，网关配置无需修改。 |
| 按机器不同的配置 | 内置网关的公网入口随数据库一起复制，用 `VPN_NODE_VPN_ENDPOINT`、`VPN_NODE_OBFS_ENDPOINT` 按机器覆盖。 |
| 备份恢复 | 管理后台的数据库恢复会保留本机的活动控制器记录，不会把另一台机器的记录导入后导致无法启动。 |

不设置 `VPN_CONTROLLER_NODE_ID` 时，以上功能全部关闭：

- 不写活动记录；
- 不加响应头；
- 状态接口返回 404；
- 行为与单控制器完全一致。

旧客户端会忽略新增的响应头，仍只使用登录时填写的地址。

## 环境变量

| 变量 | 说明 |
| --- | --- |
| `VPN_CONTROLLER_NODE_ID` | 本机标识，主备不同，例如 `ctl-a`、`ctl-b`。设置后启用主备。 |
| `VPN_CONTROLLER_PEERS` | 其他控制器的源地址，逗号分隔。启动、运行（每 10 秒）和提升时都会检查。 |
| `VPN_CONTROL_URLS` | 客户端可用的全部公网控制地址（含本机），最多 8 个。客户端配置的地址为 HTTPS 时，只接受 HTTPS 地址。 |
| `VPN_NODE_VPN_ENDPOINT` | 本机内置网关的 WireGuard 公网入口（`主机:端口`）。 |
| `VPN_NODE_OBFS_ENDPOINT` | 本机内置网关的 UDP 混淆公网入口（`主机:端口`）。 |
| `VPN_GATEWAY_CONTROL_URL` | （网关代理）控制面地址，可写多个，逗号分隔，1–8 个。 |

## 部署

以下以 `ctl-a`（现主）和 `ctl-b`（备机）为例。备机可复用现有机器，但需满足以下条件：

- 不能与主控制器同机；
- 端口不能冲突；
- 最好与主控制器不在同一机房或同一入口代理之后。

1. **两台使用同一版本的 `vpn-server`。** 旧版本二进制不认识 `promote` 子命令，会忽略参数直接启动服务。
2. **复制一次性文件到备机：**
   - `VPN_DATA_DIR/jwt_private.pem`：不一致会导致切换后所有登录失效；
   - `VPN_CLUSTER_GATEWAYS_FILE` 及其中引用的令牌和密钥；
   - 各 `/etc/wireguard/wg-<网关>.conf`：私钥和地址相同，并为网关端点补上 `Endpoint`，见第 5 步；
   - 环境文件中的其余配置：`VPN_SUBNET`、接口名、后端、证书等。
3. **环境文件：**
   - 主：`VPN_CONTROLLER_NODE_ID=ctl-a`，`VPN_CONTROLLER_PEERS=https://ctl-b...`；
   - 备：`VPN_CONTROLLER_NODE_ID=ctl-b`，`VPN_CONTROLLER_PEERS=https://ctl-a...`；
   - 两边的 `VPN_CONTROL_URLS` 相同；
   - 各自的 `VPN_NODE_*_ENDPOINT` 填写本机公网入口。
4. **systemd drop-in：** 两台都安装 `packaging/linux/controller-standby/vpn-server-ha.conf`，内容为 `RestartPreventExitStatus=75`，避免非活动控制器被反复拉起。
5. **网关互联：**
   - 网关端的 `wg-control` 设置固定 `ListenPort`，例如 47951；
   - 备机的 `wg-<网关>.conf` 中，为该 peer 写 `Endpoint = <网关地址>:47951` 和 `PersistentKeepalive = 25`；
   - 备机上**不要** enable `wg-quick@wg-<网关>`；
   - 网关代理的 `VPN_GATEWAY_CONTROL_URL` 写两台控制器的地址。
6. **Litestream：**
   - 主机安装 Litestream v0.3.x，使用 `litestream.primary.yml` 并 `systemctl enable --now litestream`；
   - 备机创建 `litestream` 用户和 `/var/lib/vpn-replica`，并授权主机的 SSH 公钥；
   - Litestream 依赖 WAL 模式。现有单控制器数据库通常是回滚日志模式（`journal_mode=delete`）。设置 `VPN_CONTROLLER_NODE_ID` 后，控制器以 WAL 模式打开数据库并持久切换，所以要**先按第 7 步重启主机，再启动 Litestream**。
   - 切到 WAL 后，停服备份要同时复制 `vpn.db`、`vpn.db-wal`、`vpn.db-shm`（正常停止时会合并回主文件）。管理后台的备份导出不受影响。
7. **首次启动：** 主机重启 `vpn-server` 后，日志出现"控制器以活动身份启动"（代际 1）。之后用 `curl https://<主>/api/v1/controller/status` 确认响应 `active: true`。备机此时不启动服务。
8. **客户端：** 新版客户端在下一次请求时学习全部控制地址：
   - CLI 和桌面端保存在凭据存储中，与登录的服务器绑定，登出时清除；
   - Android 保存在会话中。
   - 客户端只认登录时填写的地址，以及该地址响应头下发的地址。

### 备机与网关同机

备机可以放在已经运行某台网关代理的机器上（例如网关 `east` 所在主机），但两者不能同时运行：

- 控制器的内置网关和网关代理使用同一个 VPN 子网；
- 两者都需要 WireGuard 数据端口和探测端口；
- 网关代理到控制器的互联隧道两端会落在同一个网络命名空间里。

做法是提升时停掉这台网关，由控制器的内置网关接替：

- 提升时设置 `STOP_UNITS="vpn-gateway-east wg-quick@wg-cluster"`，并且 `TRANSIT_IFACES` 中**不包含**这台网关的互联接口；
- 备机的数据端口、探测端口、接口名可以沿用原主的设置，前提是和这台网关的端口不冲突；`VPN_NODE_*_ENDPOINT` 填本机公网地址；
- 切换期间这台网关显示"未就绪"，原来授权使用它的设备回落到其他网关。若启用了网关主节点选举且它是默认网关，会自动切走；未启用时，请在后台把默认网关改为内置网关。

### 入口代理同时代理两台控制器

如果客户端经同一个反向代理访问控制器（例如 Caddy），可以让代理按顺序转发到两台控制器。这样切换后客户端地址不变，旧客户端也能自动跟随：

```caddyfile
reverse_proxy <原主>:<端口> 127.0.0.1:8080 {
    lb_policy first
    fail_duration 10s
    health_uri /health
    health_interval 5s
}
```

备机未提升时不监听端口，代理只会转发到原主；原主带旧库恢复后会拒绝启动，不会抢回流量。代理本身仍是单点，见"已知限制"。

两台控制器互查状态（`VPN_CONTROLLER_PEERS`）和 Litestream 复制都可以走已有的 SSH 隧道，不必新开公网端口。

## 切换流程（原主故障）

1. **确认原主已停止**：关机、`systemctl stop vpn-server`，或在安全组中封禁其公网和互联端口。原主仍能对外服务时，提升命令会拒绝执行。原主无法登录、但已确认被隔离时，才使用 `--force`。
2. 在备机执行：

   ```bash
   sudo TRANSIT_IFACES="wg-east wg-west" /usr/lib/vpn-server/controller-promote.sh
   ```

   脚本依次执行以下步骤：
   1. 用 `litestream restore` 恢复到最新副本，原有数据库文件改名保留；
   2. 执行 `vpn-server promote`（代际 +1）；
   3. 启动互联接口；
   4. 启动 `vpn-server`。
3. 检查：
   - `/api/v1/controller/status` 返回新节点和新代际；
   - 管理后台的集群网关恢复"就绪"；
   - CLI/桌面端日志出现"控制面地址已切换"。
4. 在新主上配置 Litestream，复制到下一台备机，即修好的原主。

**预计中断时间**取决于运维响应：

- 执行脚本到服务就绪通常不超过 1 分钟；
- 网关代理在下一次同步失败后轮换地址，约 2–10 秒，同时互联隧道在新主握手后漫游，约 5 秒以内；
- 远程网关在租约过期（10 秒）后会暂停转发，直到与新主同步成功；
- 客户端在下一次 API 请求或心跳时换到新地址（≤30 秒）。
- 内置网关的公网入口变化后，客户端需重新连接才能拿到新入口。

## 原主恢复后

原主带着旧数据库启动时，会发现备机代际更高，于是以 75 退出，不会形成双主。若它在故障期间一直在运行，例如只是网络隔离，网络恢复后 10 秒内同样会退出。将它改为新的备机：

1. `systemctl disable --now vpn-server litestream`，并 `systemctl disable --now wg-quick@wg-<网关>`；
2. 把旧数据库移走留档，确保它不会再被当作活动库启动；
3. 按"部署"第 5、6 步反向配置，由新主向它复制。

## 已知限制

- **手动切换**：没有仲裁者，不会自动提升。自动切换需要第三方见证或外部协调组件，留待以后单独决策。
- **数据丢失窗口**：最多丢失约 1 秒内的写入（Litestream `sync-interval`）。提升前无法确认副本是否完全追上。
- **在途请求**：切换瞬间发往旧主的写请求可能丢失。客户端在连接失败或网关错误时会重试下一个地址，个别非幂等请求可能重复提交。
- **网络分区**：`--force` 只能在原主确认被隔离时使用。原主恢复连通后会自行退出，但退出前的 10 秒内，旧主仍可能被少数仍连着它的客户端访问，这些写入会丢失。
- **入口代理**：若多个控制地址经由同一个反向代理（如单台 Caddy），该代理仍是单点。请为每台控制器使用独立入口。
- **审计**：提升操作记录在服务日志中，不写入审计日志表。
- **关闭主备**：网关代理见过代际后，不再接受未声明代际的控制器。去掉 `VPN_CONTROLLER_NODE_ID` 回到单控制器后，需重启各网关代理。
