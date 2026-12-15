-- 转发目标 IP / 网段黑名单，支持按规则为指定用户放行。
--
-- 每条规则指定一个规范化后的 IPv4 CIDR（单个 IP 规范化为 /32）。
-- 当 enabled = 1 时，除 forward_ip_blacklist_exemptions 中指定的活跃用户外，
-- 所有经过服务端转发到该目标的流量均被 nftables 拦截。

CREATE TABLE forward_ip_blacklist (
    id TEXT PRIMARY KEY NOT NULL,
    cidr TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE UNIQUE INDEX idx_forward_ip_blacklist_cidr ON forward_ip_blacklist(cidr);

CREATE TABLE forward_ip_blacklist_exemptions (
    rule_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    PRIMARY KEY (rule_id, user_id)
);

CREATE INDEX idx_forward_ip_blacklist_ex_user ON forward_ip_blacklist_exemptions(user_id);
