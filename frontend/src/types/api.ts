/**
 * API 响应契约（与 vpn-api-types Rust crate 对齐）。
 *
 * 后端返回 snake_case JSON，axios 拦截器自动转 camelCase。
 * 因此前端 TypeScript 用 camelCase 字段。
 */

export interface ApiResponse<T = unknown> {
  code: number;
  message: string;
  data: T | null;
  timestamp: number;
  requestId: string;
}

export interface Page<T> {
  items: T[];
  total: number;
  page: number;
  pageSize: number;
}

// ===== Auth DTOs (与 vpn-api-types::auth 对齐) =====

export interface SetupStatusResponse {
  needsSetup: boolean;
}

export interface LoginRequest {
  username: string;
  password: string;
}

export interface LoginResponse {
  accessToken: string;
  refreshToken: string;
  accessExpiresIn: number;
  mustChangePassword: boolean;
}

export interface RefreshRequest {
  refreshToken: string;
}

export interface RefreshResponse {
  accessToken: string;
  accessExpiresIn: number;
}

export interface LogoutRequest {
  refreshToken: string;
}

export interface ChangePasswordRequest {
  oldPassword: string;
  newPassword: string;
}

export interface FirstTimeSetupRequest {
  username: string;
  email: string;
  password: string;
}

export interface FirstTimeSetupResponse {
  userId: string;
  accessToken: string;
  refreshToken: string;
}

export interface SystemInfo {
  version: string;
  vpnSubnet: string;
  serverPublicKey: string;
  serverEndpoint: string;
  listenPort: number;
  startedAt: number;
  /** 服务端配置的 LAN 网段（服务端作网关下发给客户端的 allowed_routes）。 */
  serverRoutes?: string[];
}

export type NetworkMtuMode = 'fixed' | 'auto';

export interface NetworkSettings {
  mode: NetworkMtuMode;
  defaultMtu: number;
  minMtu: number;
  maxMtu: number;
}

export type ObfsMode = 'low-overhead-v1' | 'paranoid-v1';
export type ClientDnsMode = 'disabled' | 'global';

export interface DnsNetworkSettings {
  mode: ClientDnsMode;
  defaultUpstreams: string[];
  forwardRules: Array<{ domain: string; upstreams: string[] }>;
  staticRecords: Array<{ name: string; address: string; ttl: number }>;
}

export interface DataPlaneSettings {
  vpn: {
    vpnSubnet: string;
    vpnListenPort: number;
    vpnEndpoint: string;
    wgBackend: 'noop' | 'kernel' | 'userspace' | 'auto';
    wgInterface: string;
  };
  obfs: {
    enabled: boolean;
    mode: ObfsMode;
    bindAddr: string;
    publicEndpoint: string;
    pathMtu: number;
  };
  mtu: NetworkSettings;
  dns: DnsNetworkSettings;
}

export interface LocalRouteBypassRule {
  localSubnets: string[];
  excludedRoutes: string[];
}

export interface NetworkSettingsView {
  applied: DataPlaneSettings;
  desired: DataPlaneSettings;
  serverRoutes: string[];
  localRouteBypass: LocalRouteBypassRule[];
  restartRequired: boolean;
  pskConfigured: boolean;
}

export interface UpdateNetworkSettingsRequest {
  desired: DataPlaneSettings;
  serverRoutes: string[];
  localRouteBypass?: LocalRouteBypassRule[];
}

export interface EmailNotificationSettings {
  approvalEmailTemplate: { subject: string; body: string; html?: boolean };
  accessExpiryEmailTemplate: { subject: string; body: string; html?: boolean };
  accessExpiryReminderDays: number;
  enabled: boolean;
  smtpHost: string | null;
  smtpPort: number;
  smtpUsername: string | null;
  smtpPasswordSet: boolean;
  from: string | null;
  recipients: string[];
  quietMinutes: number;
  gatewayOfflineEnabled: boolean;
  gatewayRecoveredEnabled: boolean;
  webhook: HttpNotificationChannelSettings;
  feishu: HttpNotificationChannelSettings;
  dingtalk: HttpNotificationChannelSettings;
}

export interface UpdateEmailNotificationSettingsRequest {
  approvalEmailTemplate?: { subject: string; body: string; html?: boolean };
  accessExpiryEmailTemplate?: { subject: string; body: string; html?: boolean };
  accessExpiryReminderDays?: number;
  enabled: boolean;
  smtpHost?: string | null;
  smtpPort: number;
  smtpUsername?: string | null;
  smtpPassword?: string | null;
  from?: string | null;
  recipients: string[];
  quietMinutes: number;
  gatewayOfflineEnabled: boolean;
  gatewayRecoveredEnabled: boolean;
  webhook: HttpNotificationChannelSettings;
  feishu: HttpNotificationChannelSettings;
  dingtalk: HttpNotificationChannelSettings;
}

export interface HttpNotificationChannelSettings {
  enabled: boolean;
  url: string | null;
}

export interface TestEmailNotificationRequest {
  recipient?: string | null;
}

export interface NotificationEventView {
  id: string;
  eventType: string;
  channel: string;
  target: string;
  status: string;
  subject: string;
  error: string | null;
  metadata: string | null;
  createdAt: number;
  sentAt: number | null;
}

export interface NotificationEventQuery {
  eventType?: string;
  status?: string;
  limit?: number;
}

export interface SecretUpdate {
  value?: string | null;
  clear?: boolean;
}

export interface IntegrationSettingsSnapshot {
  feishuLogin: {
    enabled: boolean;
    appId: string | null;
    redirectUri: string | null;
    appSecretSet: boolean;
  };
  feishuApproval: {
    enabled: boolean;
    approvalCode: string | null;
    groupControlId: string | null;
    expiryControlId: string | null;
    reasonControlId: string | null;
    maxDevicesControlId: string | null;
    verificationTokenSet: boolean;
    encryptKeySet: boolean;
    eventMode: FeishuEventMode;
  };
  externalOptions: {
    tokenSet: boolean;
  };
}

export interface IntegrationSettingsView {
  applied: IntegrationSettingsSnapshot;
  desired: IntegrationSettingsSnapshot;
  restartRequired: boolean;
}

/** 飞书事件送达方式：公网 Webhook 推送，或服务端主动建立的长连接。 */
export type FeishuEventMode = 'webhook' | 'long_connection';

export interface FeishuApprovalSubscriptionView {
  appId: string | null;
  approvalCode: string | null;
  lastSuccessAt: number | null;
  canSubscribe: boolean;
}

export interface UpdateIntegrationSettingsRequest {
  feishuLogin: {
    enabled: boolean;
    appId?: string | null;
    redirectUri?: string | null;
    appSecret: SecretUpdate;
  };
  feishuApproval: {
    enabled: boolean;
    approvalCode?: string | null;
    groupControlId?: string | null;
    expiryControlId?: string | null;
    reasonControlId?: string | null;
    maxDevicesControlId?: string | null;
    verificationToken: SecretUpdate;
    encryptKey: SecretUpdate;
    eventMode: FeishuEventMode;
  };
  externalOptions: {
    token: SecretUpdate;
  };
}

// ===== User management DTOs (与 vpn-api-types::user 对齐, Epic 3) =====

export interface UserApprovalGrantDto {
  groupId: string;
  groupName: string;
  expiresAt: number; // Unix 毫秒，独占截止时间
}

export interface FeishuBindingDto {
  unionId: string;
  name: string;
  email: string;
  status: 'unknown' | 'active' | 'inactive' | 'frozen' | 'resigned' | 'deleted';
  blocked: boolean;
  syncedAt: number | null;
  lastError: string | null;
}
export interface FeishuLookupRequest {
  userId: string;
  idType: 'open_id' | 'user_id' | 'union_id';
}

export interface UserDto {
  id: string;
  username: string;
  email: string;
  role: string; // "admin" | "user"
  status: string; // "active" | "disabled"
  mustChangePassword: boolean;
  lastLoginAt: number | null;
  /** 最后在线时间：名下所有终端（含已删除）最近一次心跳（unix ms）；从未在线为 null，仅列表接口填充 */
  lastOnlineAt?: number | null;
  accessMode?: 'legacy' | 'approval_required';
  approvalGrants?: UserApprovalGrantDto[];
  feishuBindings?: FeishuBindingDto[];
  groupIds: string[]; // 所属用户组 id 列表（可属多个组；未分组为空）
  maxDevices: number; // 终端数量上限（≥1，默认 1）
  /** 有效终端数（未删除/未强制下线；仅列表接口填充） */
  deviceCount?: number;
  /** 在线终端数（仅列表接口填充） */
  onlineDeviceCount?: number;
  createdAt: number;
}

// ===== 用户组 DTOs（与 vpn-api-types::group 对齐） =====
export interface UserGroupDto {
  id: string;
  name: string;
  routes: string[]; // 组可路由网段（CIDR）
  memberCount: number;
  createdAt: number;
}

export interface CreateUserGroupRequest {
  name: string;
  routes: string[];
}

export interface UpdateUserGroupRequest {
  name?: string;
  routes?: string[];
}

export interface AssignGroupRequest {
  groupIds: string[]; // 全量覆盖;空数组 → 取消所有分组
}

// ===== 网段目录 DTOs（与 vpn-api-types::subnet 对齐） =====
export interface SubnetDto {
  id: string;
  name: string;
  cidr: string;
  cidrs: string[];
  usageCount: number; // 被用户组/节点/服务端路由引用的次数
  createdAt: number;
}

export interface CreateSubnetRequest {
  name: string;
  cidrs: string[];
}

export interface UpdateSubnetRequest {
  name?: string;
  cidrs?: string[];
}

// ===== 转发 IP 黑名单 DTOs（与 vpn-api-types::blacklist 对齐） =====
export interface BlacklistAllowedUserDto {
  id: string;
  username: string;
  email: string;
  status: string;
}

export interface ForwardBlacklistRuleDto {
  id: string;
  cidr: string;
  description: string;
  enabled: boolean;
  allowedUsers: BlacklistAllowedUserDto[];
  createdAt: number;
  updatedAt: number;
}

export interface CreateForwardBlacklistRequest {
  cidr: string;
  description?: string;
  enabled?: boolean;
  allowedUserIds?: string[];
}

export interface UpdateForwardBlacklistRequest {
  cidr?: string;
  description?: string;
  enabled?: boolean;
  allowedUserIds?: string[];
}

export interface CreateUserRequest {
  username: string;
  email: string;
  password?: string;
  maxDevices?: number; // 终端数量上限（不传默认 1）
}

export interface CreateUserResponse {
  user: UserDto;
  initialPassword: string;
}

/** GET /admin/users/stats：用户页顶部计数卡片。 */
export interface UserStats {
  total: number;
  online: number;
  disabled: number;
  grantExpired: number;
}

export interface ListUsersQuery {
  page?: number;
  pageSize?: number;
  /** 模糊匹配用户名 / 邮箱，或精确匹配用户 ID */
  search?: string;
  status?: string;
  role?: string;
  /** 用户组 ID；"none" 表示未分组 */
  groupId?: string;
  accessMode?: string;
  /** active / expired / none */
  grant?: string;
  /** bound / unbound */
  feishu?: string;
  /** online / offline */
  presence?: string;
  createdFrom?: number;
  createdTo?: number;
  lastLoginFrom?: number;
  lastLoginTo?: number;
  neverLoggedIn?: boolean;
  lastOnlineFrom?: number;
  lastOnlineTo?: number;
  neverOnline?: boolean;
  orderBy?: string;
  orderDir?: 'asc' | 'desc';
}

export interface UpdateUserRequest {
  status?: string; // "active" | "disabled"
  maxDevices?: number; // 终端数量上限（≥1）；调小不影响已注册终端
}

export interface ResetPasswordResponse {
  newPassword: string;
}

// ===== Peer DTOs (与 vpn-api-types::peer 对齐, Epic 4) =====

export interface PeerRegisterRequest {
  wgPublicKey: string;
  deviceName: string;
  osInfo?: string;
  routedSubnets?: string[];
}

export interface PeerRegisterResponse {
  vpnIp: string;
  serverPublicKey: string;
  serverEndpoint: string;
  vpnSubnet: string;
  allowedRoutes?: string[];
}

export interface PeerHeartbeatRequest {
  endpoint?: string;
}

export interface PeerDto {
  id: string;
  userId: string;
  deviceName: string;
  wgPublicKey: string;
  vpnIp: string;
  endpoint: string | null;
  osInfo: string | null;
  lastSeenAt: number | null;
  status: string; // "online" | "offline" | "deleted"
  createdAt: number;
}

// ===== Admin peer / audit DTOs (Epic 5) =====

export interface AdminPeerView {
  id: string;
  userId: string;
  username: string;
  email: string;
  deviceName: string;
  wgPublicKey: string;
  vpnIp: string;
  endpoint: string | null;
  osInfo: string | null;
  lastSeenAt: number | null;
  status: string; // online | offline | deleted | force_removed
  createdAt: number;
  routedSubnets?: string[];
  onlineSince: number | null; // 本次转为在线的起始时刻（unix ms）；不在线为 null
  rttMs: number | null; // 客户端最近上报的心跳往返延迟（毫秒）
  lossPct: number | null; // 客户端最近上报的心跳丢包率（0-100）
  clientVersion: string | null; // 客户端版本
  currentGatewayId?: string;
  gatewayQuality?: {
    rttMs: number | null;
    lossPct: number;
    reportedAt: number;
  };
}

/** 节点属性变更记录（OS / IP / Endpoint / 设备名 / 版本；节点健康监控）。 */
export interface PeerEventView {
  id: string;
  peerId: string;
  deviceName: string | null; // peer 已删除时为 null
  username: string | null;
  field: string; // 'os_info' | 'endpoint' | 'vpn_ip' | 'device_name' | 'client_version'
  oldValue: string | null;
  newValue: string | null;
  createdAt: number;
}

export interface PeerEventQuery {
  peerId?: string; // 只看某个节点；缺省为全部
  limit?: number; // 默认 50，最多 200
}

export interface UpdatePeerRoutesRequest {
  routedSubnets: string[];
}

/** GET /admin/peers/stats：节点页顶部计数卡片（含已删除节点，与列表默认筛选一致）。 */
export interface AdminPeerStats {
  total: number;
  online: number;
  offline: number;
  siteGateway: number;
}

export interface AdminPeerQuery {
  page?: number;
  pageSize?: number;
  /** 模糊匹配用户名 / 邮箱 / 设备名 / 虚拟 IP / endpoint / 公钥 */
  search?: string;
  status?: string;
  userId?: string;
  /** 所属用户的分组 ID；"none" 表示未分组 */
  groupId?: string;
  /** yes / no */
  siteGateway?: string;
  os?: string;
  clientVersion?: string;
  gatewayId?: string;
  lastSeenFrom?: number;
  lastSeenTo?: number;
  createdFrom?: number;
  createdTo?: number;
  orderBy?: string;
  orderDir?: 'asc' | 'desc';
}

export interface AuditLogDto {
  id: string;
  userId: string | null;
  username: string | null;
  action: string;
  resource: string;
  ipAddr: string | null;
  userAgent: string | null;
  metadata: string | null;
  statusCode: number | null;
  createdAt: number;
}

export interface AuditLogQuery {
  resource?: string;
  outcome?: string;
  category?: string;
  from?: number;
  to?: number;
  userId?: string;
  username?: string;
  action?: string;
  /** 来源 IP 子串 */
  ip?: string;
  /** 模糊匹配操作者 / 动作 / 目标 / IP */
  keyword?: string;
  page?: number;
  pageSize?: number;
}

// ===== Service account API Keys =====

export interface ApiKeyDto {
  id: string;
  name: string;
  scopes: string[];
  status: string; // active | revoked
  createdBy: string;
  lastUsedAt: number | null;
  revokedAt: number | null;
  createdAt: number;
}

export interface CreateApiKeyRequest {
  name: string;
  scopes?: string[];
}

export interface CreateApiKeyResponse {
  apiKey: ApiKeyDto;
  key: string;
}

/** 业务错误码（与 vpn-api-types::error_codes 对齐）。 */
export const ErrorCodes = {
  InvalidCredentials: 1001,
  TokenExpired: 1002,
  AccountLocked: 1003,
  AccountDisabled: 1004,
  PasswordTooWeak: 1005,
  MustChangePassword: 1006,
  MissingAuth: 1007,
  RequireAdmin: 2001,
  NoAccess: 2002,
  UserNotFound: 3001,
  PeerNotFound: 3002,
  DuplicateResource: 3003,
  NotInitialized: 3004,
  AlreadyInitialized: 3005,
  RateLimited: 4001,
  PeerQuotaExceeded: 4002,
  IpPoolExhausted: 4003,
  DatabaseError: 5001,
  WireGuardError: 5002,
  InternalError: 5003,
  ConfigError: 5004,
} as const;
