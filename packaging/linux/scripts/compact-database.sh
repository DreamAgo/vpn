#!/bin/sh
# 停服压缩控制面 SQLite 数据库（VACUUM），回收已删除数据占用的磁盘空间。
#
# 何时需要：迁移 20261217100000_audit_noise_cleanup 清掉了历史上的高频审计记录，
# 释放的页只进入空闲列表，文件大小不变。执行一次本脚本即可把文件缩回实际大小。
#
# 用法：compact-database.sh
#
# 可用环境变量：
#   DB       数据库文件，默认 /var/lib/vpn-server/vpn.db
#   SERVICE  控制面 systemd 服务名，默认 vpn-server
#   BACKUP   压缩前备份目录，默认 /var/lib/vpn-server/backups
#   HEALTH   健康检查地址，默认 http://127.0.0.1:8080/health
#
# 过程：停服 → 备份（含 -wal/-shm）→ 检查空闲页 → VACUUM → 完整性检查 → 启动 → 健康检查。
# 任何一步失败都会用备份恢复原文件并重新启动服务。
set -eu

DB=${DB:-/var/lib/vpn-server/vpn.db}
SERVICE=${SERVICE:-vpn-server}
BACKUP=${BACKUP:-/var/lib/vpn-server/backups}
HEALTH=${HEALTH:-http://127.0.0.1:8080/health}

[ "$(id -u)" -eq 0 ] || { echo "需要 root 权限" >&2; exit 1; }
[ -f "$DB" ] || { echo "数据库不存在：$DB" >&2; exit 1; }

# 优先使用 sqlite3 命令行，没有时用 python3 内置模块。
if command -v sqlite3 >/dev/null 2>&1; then
  sql() { sqlite3 "$DB" "$1"; }
elif command -v python3 >/dev/null 2>&1; then
  sql() {
    python3 - "$DB" "$1" <<'PY'
import sqlite3, sys
con = sqlite3.connect(sys.argv[1], isolation_level=None)
con.execute("PRAGMA secure_delete = OFF")
for row in con.execute(sys.argv[2]):
    print("|".join("" if v is None else str(v) for v in row))
con.close()
PY
  }
else
  echo "需要 sqlite3 或 python3" >&2
  exit 1
fi

size() { du -h "$DB" | cut -f1; }
owner=$(stat -c '%U:%G' "$DB")
stamp=$(date +%Y%m%dT%H%M%S)
saved="$BACKUP/$(basename "$DB").pre-compact-$stamp"

echo "[$(date +%T)] 停止 $SERVICE"
systemctl stop "$SERVICE"

restore() {
  echo "[$(date +%T)] 失败，恢复原数据库" >&2
  for suffix in "" -wal -shm; do
    rm -f "$DB$suffix"
    if [ -f "$saved$suffix" ]; then cp -a "$saved$suffix" "$DB$suffix"; fi
  done
  systemctl start "$SERVICE"
  exit 1
}

mkdir -p "$BACKUP"
for suffix in "" -wal -shm; do
  if [ -f "$DB$suffix" ]; then cp -a "$DB$suffix" "$saved$suffix"; fi
done
echo "[$(date +%T)] 已备份到 $saved（压缩前 $(size)）"

free_pages=$(sql "PRAGMA freelist_count") || restore
total_pages=$(sql "PRAGMA page_count") || restore
echo "[$(date +%T)] 空闲页 $free_pages / 共 $total_pages 页"

sql "PRAGMA wal_checkpoint(TRUNCATE)" >/dev/null || restore
sql "VACUUM" >/dev/null || restore
check=$(sql "PRAGMA integrity_check") || restore
[ "$check" = "ok" ] || { echo "完整性检查失败：$check" >&2; restore; }
chown "$owner" "$DB"
for suffix in -wal -shm; do
  if [ -f "$DB$suffix" ]; then chown "$owner" "$DB$suffix"; fi
done
echo "[$(date +%T)] VACUUM 完成，压缩后 $(size)"

systemctl start "$SERVICE"
i=0
until curl -fsS -m 3 "$HEALTH" >/dev/null 2>&1; do
  i=$((i + 1))
  if [ "$i" -ge 30 ]; then
    echo "健康检查超时" >&2
    systemctl stop "$SERVICE"
    restore
  fi
  sleep 2
done
echo "[$(date +%T)] $SERVICE 已恢复。确认无误后可删除备份：$saved*"
