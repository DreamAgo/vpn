#!/bin/sh
# 在备用控制器上执行：从 Litestream 副本恢复控制面数据库，并提升为活动控制器。
#
# 用法：promote.sh [--force]
#   --force  原主无法确认已停止，但已在网络上隔离（关机、断网或安全组封禁）时才使用。
#
# 可用环境变量：
#   ENV_FILE        vpn-server 环境文件，默认 /etc/vpn-server/vpn-server.env
#   REPLICA         Litestream 副本地址，默认 file:///var/lib/vpn-replica/vpn.db
#   TRANSIT_IFACES  需要接管的网关互联接口，空格分隔，例如 "wg-east wg-west"
#   STOP_UNITS      提升前停止并禁用的本机服务，空格分隔。备机与某台网关同机时，
#                   填该网关代理及其互联接口，例如 "vpn-gateway-east wg-quick@wg-cluster"
#   SKIP_RESTORE=1  数据库已手工恢复时跳过恢复步骤
set -eu

ENV_FILE=${ENV_FILE:-/etc/vpn-server/vpn-server.env}
REPLICA=${REPLICA:-file:///var/lib/vpn-replica/vpn.db}
TRANSIT_IFACES=${TRANSIT_IFACES:-}
STOP_UNITS=${STOP_UNITS:-}
FORCE=
case "${1:-}" in
  "") ;;
  --force) FORCE=--force ;;
  *) echo "用法：$0 [--force]" >&2; exit 2 ;;
esac

set -a
# shellcheck disable=SC1090
. "$ENV_FILE"
set +a
: "${VPN_CONTROLLER_NODE_ID:?环境文件未设置 VPN_CONTROLLER_NODE_ID}"
db=${DATABASE_URL#sqlite://}
db=${db%%\?*}
[ -n "$db" ] && [ "$db" != "$DATABASE_URL" ] || { echo "无法从 DATABASE_URL 解析 SQLite 路径" >&2; exit 1; }
owner=$(stat -c %U "$(dirname "$db")")

if systemctl is-active --quiet vpn-server; then
  echo "本机 vpn-server 正在运行，无需提升（或先停止后重试）" >&2
  exit 1
fi

if [ "${SKIP_RESTORE:-0}" != 1 ]; then
  tmp="$db.restore.$$"
  echo "从 $REPLICA 恢复数据库……"
  litestream restore -o "$tmp" "$REPLICA"
  if [ -f "$db" ]; then
    keep="$db.before-promote.$(date +%Y%m%d%H%M%S)"
    mv "$db" "$keep"
    echo "原数据库已保留为 $keep"
  fi
  rm -f "$db-wal" "$db-shm"
  mv "$tmp" "$db"
  chown "$owner" "$db"
fi

# 写入新的活动控制器记录（代际 +1）。原主仍在服务时此步会拒绝。
runuser -u "$owner" -- /usr/bin/vpn-server promote $FORCE

# 同机网关代理与控制器内置网关共用 VPN 子网和端口，必须先停掉。
for unit in $STOP_UNITS; do
  systemctl disable --now "$unit"
done

# 拉起网关互联：本机使用与原主相同的互联私钥并主动握手，网关的 WireGuard 会漫游到本机。
for iface in $TRANSIT_IFACES; do
  systemctl enable --now "wg-quick@$iface"
done

systemctl enable --now vpn-server
echo "已提升。确认无误后，在本机启用 Litestream 复制到新的备机，并按文档把原主改为备机。"
