-- 管理后台列表筛选/排序所需索引（用户创建/登录时间、终端按用户+状态、终端注册时间）。
CREATE INDEX IF NOT EXISTS idx_users_created_at ON users(created_at);
CREATE INDEX IF NOT EXISTS idx_users_last_login_at ON users(last_login_at);
CREATE INDEX IF NOT EXISTS idx_peers_user_status ON peers(user_id, status);
CREATE INDEX IF NOT EXISTS idx_peers_created_at ON peers(created_at);
