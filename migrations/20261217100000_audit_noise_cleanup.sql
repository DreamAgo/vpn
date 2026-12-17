-- 审计表瘦身。
--
-- 1. cluster/confirm、cluster/candidates 是客户端每隔几秒自动调用的机器接口，
--    已不再审计（见 crates/vpn-server/src/middleware/audit.rs）。生产上它们产生的
--    post_request 记录占审计表的 99.98%，在这里一次性清掉。
-- 2. 不再创建被复合索引覆盖的冗余索引：
--    idx_audit_logs_time_id(created_at DESC, id DESC) 覆盖 idx_audit_logs_created_at；
--    idx_audit_logs_action_time(action, created_at DESC) 覆盖 idx_audit_logs_action。
--
-- 用“复制保留行 + 换表”代替 DELETE：生产规模（约 155 万行、5 个索引）下逐行
-- DELETE 实测要 40~90 秒，复制几千行再删整表不到 2 秒，不拖慢启动。
-- 表结构与 20260522120500_audit_logs.sql 完全一致；审计表没有外键和触发器引用。
-- 释放的空间进入空闲页，可停服后执行 VACUUM 回收磁盘（见
-- packaging/linux/scripts/compact-database.sh，安装后位于 /usr/lib/vpn-server/compact-database.sh）。
--
-- secure_delete 会把释放的页逐个清零：部分发行版的系统 SQLite 默认开启，删除
-- 近 1GB 的旧表要多花约 60 秒。这里只对本连接关闭（项目内置的 SQLite 默认就是关闭的）。
PRAGMA secure_delete = OFF;

CREATE TABLE audit_logs_compact (
    id TEXT PRIMARY KEY NOT NULL,
    user_id TEXT NULL,
    username TEXT NULL,
    action TEXT NOT NULL,
    resource TEXT NOT NULL,
    ip_addr TEXT NULL,
    user_agent TEXT NULL,
    -- 结构化补充信息（JSON 文本）
    metadata TEXT NULL,
    -- HTTP 状态码（中间件写入；显式事件可为 NULL）
    status_code INTEGER NULL,
    created_at INTEGER NOT NULL
);

INSERT INTO audit_logs_compact
    (id, user_id, username, action, resource, ip_addr, user_agent, metadata, status_code, created_at)
SELECT id, user_id, username, action, resource, ip_addr, user_agent, metadata, status_code, created_at
FROM audit_logs
WHERE NOT (
    action = 'post_request'
    AND resource IN ('/api/v1/cluster/confirm', '/api/v1/cluster/candidates')
);

DROP TABLE audit_logs;
ALTER TABLE audit_logs_compact RENAME TO audit_logs;

CREATE INDEX idx_audit_logs_user_id ON audit_logs(user_id);
CREATE INDEX idx_audit_logs_time_id ON audit_logs(created_at DESC, id DESC);
CREATE INDEX idx_audit_logs_action_time ON audit_logs(action, created_at DESC);
