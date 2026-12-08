/**
 * 用户管理页。
 *
 * - 筛选条件全部写入 URL（可分享 / 刷新保留），服务端分页 + 排序；
 * - 顶部指标卡可一键筛选「在线 / 已禁用 / 授权到期」；
 * - 行内只保留关键信息，完整资料、审批授权与飞书身份在详情抽屉中查看和操作；
 * - 支持批量启用 / 禁用 / 删除。
 */
import { useMemo, useState } from 'react';
import { App, Button, Descriptions, Drawer, Dropdown, Space, Table, Tag, Tooltip, Typography } from 'antd';
import type { MenuProps, TableColumnsType } from 'antd';
import {
  CheckCircleOutlined,
  CloudSyncOutlined,
  DeleteOutlined,
  MoreOutlined,
  PlusOutlined,
  StopOutlined,
  UserOutlined,
  WifiOutlined,
  ClockCircleOutlined,
} from '@ant-design/icons';
import { keepPreviousData, useQueries, useQuery, useQueryClient } from '@tanstack/react-query';
import { useNavigate } from 'react-router-dom';
import dayjs from 'dayjs';

import { GrantExpiryButton } from '@/components/GrantExpiryButton';
import { FeishuBindingModal } from '@/components/FeishuBindingModal';
import { feishuStatusLabels } from '@/services/feishuStatus';
import { usersApi } from '@/services/users';
import { groupsApi } from '@/services/groups';
import { ApiError } from '@/services/http';
import { ErrorCodes } from '@/types/api';
import type { ListUsersQuery, UserDto, UserGroupDto } from '@/types/api';
import { CreateUserModal } from '@/components/CreateUserModal';
import { ResetPasswordModal } from '@/components/ResetPasswordModal';
import { AssignGroupModal } from '@/components/AssignGroupModal';
import { SetMaxDevicesModal } from '@/components/SetMaxDevicesModal';
import { EmptyStateWithAction } from '@/components/EmptyStateWithAction';
import { PageHeader } from '@/components/PageHeader';
import { FilterBar, type FilterField } from '@/components/list/FilterBar';
import { ListCard } from '@/components/list/ListCard';
import { DateTime, Identity, RelativeTime } from '@/components/list/cells';
import { nameList, runBatch } from '@/utils/batch';
import { filterSignature, numParam, sortOrderOf, useClampPage, useUrlFilters, type FilterValues } from '@/hooks/useUrlFilters';
import { useNow } from '@/hooks/useNow';

const { Text } = Typography;

/** 独占截止时刻按上海时区展示，避免浏览器所在时区改变审批日期。 */
const expiryFormatter = new Intl.DateTimeFormat('zh-CN', {
  timeZone: 'Asia/Shanghai', year: 'numeric', month: '2-digit', day: '2-digit',
  hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23',
});

function describeError(err: unknown, fallback: string): string {
  if (err instanceof ApiError) {
    switch (err.code) {
      case ErrorCodes.UserNotFound:
        return '用户不存在或已被删除';
      case ErrorCodes.DuplicateResource:
        return '用户名/邮箱已存在';
      case ErrorCodes.NoAccess:
      case ErrorCodes.RequireAdmin:
        return '无权限执行该操作';
      default:
        return err.message || fallback;
    }
  }
  return fallback;
}

const SORT_COLUMNS: Record<string, string> = {
  username: 'username',
  lastLoginAt: 'last_login_at',
  lastOnlineAt: 'last_online_at',
  createdAt: 'created_at',
};

/** URL 筛选值 → 接口参数。 */
function toQuery(values: FilterValues): ListUsersQuery {
  return {
    search: values.q,
    status: values.status,
    role: values.role,
    groupId: values.groupId,
    accessMode: values.accessMode,
    grant: values.grant,
    feishu: values.feishu,
    presence: values.presence,
    createdFrom: numParam(values.createdFrom),
    createdTo: numParam(values.createdTo),
    lastLoginFrom: numParam(values.loginFrom),
    lastLoginTo: numParam(values.loginTo),
    neverLoggedIn: values.neverLoggedIn === 'true' ? true : undefined,
    lastOnlineFrom: numParam(values.onlineFrom),
    lastOnlineTo: numParam(values.onlineTo),
    neverOnline: values.neverOnline === 'true' ? true : undefined,
  };
}

function GroupTags({ ids, groups }: { ids: string[]; groups?: UserGroupDto[] }) {
  if (!ids.length) return <Text type="secondary">未分组</Text>;
  return (
    <div className="tag-list">
      {ids.map((id) => (
        <Tag key={id} color="blue" bordered={false}>
          {groups?.find((g) => g.id === id)?.name ?? '未知组'}
        </Tag>
      ))}
    </div>
  );
}

function GrantSummary({ user, now }: { user: UserDto; now: number }) {
  if (!user.approvalGrants) return <Text type="secondary">—</Text>;
  const active = user.approvalGrants.filter((g) => g.expiresAt > now);
  const expired = user.approvalGrants.length - active.length;
  const mode = user.accessMode === 'approval_required' ? '审批管控' : '历史规则';
  if (user.approvalGrants.length === 0) {
    return (
      <div className="cell-stack">
        <Text>{mode}</Text>
        <span className="cell-muted">暂无审批授权</span>
      </div>
    );
  }
  const soonest = active.length ? Math.min(...active.map((g) => g.expiresAt)) : null;
  return (
    <Tooltip
      title={user.approvalGrants.map((g) => (
        <div key={g.groupId}>
          {g.groupName}：{expiryFormatter.format(g.expiresAt)} {g.expiresAt > now ? '到期' : '（已到期）'}
        </div>
      ))}
    >
      <div className="cell-stack">
        <Space size={4} wrap>
          {active.length > 0 && <Tag color="success" bordered={false}>{active.length} 个有效</Tag>}
          {expired > 0 && <Tag color="error" bordered={false}>{expired} 个到期</Tag>}
        </Space>
        <span className="cell-muted">
          {soonest ? `最近 ${dayjs(soonest).fromNow(true)}后到期` : mode}
        </span>
      </div>
    </Tooltip>
  );
}

function FeishuCell({ user }: { user: UserDto }) {
  const bindings = user.feishuBindings ?? [];
  if (!bindings.length) return <Text type="secondary">未绑定</Text>;
  const b = bindings[0];
  return (
    <div className="cell-stack">
      <span>{b.name || '已绑定'}</span>
      <span>
        <Tag
          bordered={false}
          color={b.blocked ? 'error' : b.status === 'active' ? 'success' : 'default'}
        >
          {feishuStatusLabels[b.status] || b.status}
        </Tag>
        {b.lastError && (
          <Tooltip title={b.lastError}>
            <Text type="danger" style={{ fontSize: 12 }}>同步异常</Text>
          </Tooltip>
        )}
      </span>
    </div>
  );
}

function DeviceMeter({ user }: { user: UserDto }) {
  const online = user.onlineDeviceCount ?? 0;
  const total = user.deviceCount ?? 0;
  return (
    <Tooltip title={`在线 ${online} 台 · 已注册 ${total} 台 · 上限 ${user.maxDevices} 台`}>
      <span className="device-meter">
        <span className={online > 0 ? 'is-online' : undefined}>{online}</span>
        <span className="cell-muted">/ {total}</span>
        <span className="cell-muted">· 上限 {user.maxDevices}</span>
      </span>
    </Tooltip>
  );
}

function UserDetailDrawer({
  user,
  groups,
  onClose,
  onSaved,
  actions,
}: {
  user: UserDto | null;
  groups?: UserGroupDto[];
  onClose: () => void;
  onSaved: () => void;
  actions: (user: UserDto) => MenuProps['items'];
}) {
  const now = useNow(1000, user !== null);
  return (
    <Drawer
      title={user ? <Identity name={user.username} sub={user.email} /> : '用户详情'}
      width={560}
      open={user !== null}
      onClose={onClose}
      extra={user && (
        <Dropdown trigger={['click']} menu={{ items: actions(user) }}>
          <Button icon={<MoreOutlined />}>操作</Button>
        </Dropdown>
      )}
    >
      {user && (
        <>
          <section className="detail-section">
            <Descriptions column={2} size="small" bordered items={[
              { key: 'status', label: '状态', children: user.status === 'active' ? <Tag color="success">正常</Tag> : <Tag>已禁用</Tag> },
              { key: 'role', label: '角色', children: user.role === 'admin' ? <Tag color="purple">管理员</Tag> : '普通用户' },
              { key: 'devices', label: '终端', span: 2, children: <DeviceMeter user={user} /> },
              { key: 'online', label: '最后在线时间', children: user.lastOnlineAt ? dayjs(user.lastOnlineAt).format('YYYY-MM-DD HH:mm') : '—' },
              { key: 'login', label: '最后登录', children: user.lastLoginAt ? dayjs(user.lastLoginAt).format('YYYY-MM-DD HH:mm') : '从未登录' },
              { key: 'created', label: '创建时间', children: dayjs(user.createdAt).format('YYYY-MM-DD HH:mm') },
              { key: 'id', label: '用户 ID', span: 2, children: <Text copyable className="cell-mono">{user.id}</Text> },
              ...(user.mustChangePassword ? [{ key: 'pwd', label: '密码', span: 2, children: <Tag color="warning">首次登录需修改密码</Tag> }] : []),
            ]} />
          </section>
          <section className="detail-section">
            <div className="detail-section-title">人工分组</div>
            <GroupTags ids={user.groupIds} groups={groups} />
            {user.groupIds.length > 0 && (
              <div className="cell-muted" style={{ marginTop: 6 }}>人工分组不设到期，按账号状态生效</div>
            )}
          </section>
          <section className="detail-section">
            <div className="detail-section-title">
              审批授权 · 北京时间
              <Tag bordered={false}>{user.accessMode === 'approval_required' ? '审批管控' : '历史权限规则'}</Tag>
            </div>
            {!user.approvalGrants?.length ? (
              <Text type="secondary">暂无审批授权</Text>
            ) : (
              <Space direction="vertical" size={8} style={{ width: '100%' }}>
                {user.approvalGrants.map((grant) => (
                  <div key={grant.groupId} className="approval-grant">
                    <div>
                      <Tag color={grant.expiresAt > now ? 'success' : 'error'}>
                        {grant.expiresAt > now ? '有效' : '已到期'}
                      </Tag>
                      {grant.groupName}
                    </div>
                    <Text type="secondary">
                      {expiryFormatter.format(grant.expiresAt)} 到期
                      <GrantExpiryButton userId={user.id} groupId={grant.groupId} groupName={grant.groupName}
                        expiresAt={grant.expiresAt} onSaved={onSaved} />
                    </Text>
                  </div>
                ))}
              </Space>
            )}
          </section>
          <section className="detail-section">
            <div className="detail-section-title">飞书身份</div>
            {!user.feishuBindings?.length ? (
              <Text type="secondary">未绑定</Text>
            ) : (
              user.feishuBindings.map((b) => (
                <Descriptions key={b.unionId} column={1} size="small" bordered items={[
                  { key: 'name', label: '姓名', children: b.name || '—' },
                  { key: 'email', label: '邮箱', children: b.email || '—' },
                  { key: 'status', label: '状态', children: <Tag color={b.blocked ? 'error' : b.status === 'active' ? 'success' : 'default'}>{feishuStatusLabels[b.status] || b.status}</Tag> },
                  { key: 'sync', label: '同步时间', children: b.syncedAt ? dayjs(b.syncedAt).format('YYYY-MM-DD HH:mm:ss') : '尚未同步' },
                  ...(b.lastError ? [{ key: 'err', label: '最近错误', children: <Text type="danger">{b.lastError}</Text> }] : []),
                ]} />
              ))
            )}
          </section>
        </>
      )}
    </Drawer>
  );
}

export function UsersPage() {
  const { message, modal } = App.useApp();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const filters = useUrlFilters(20);
  const { values, page, pageSize } = filters;
  const now = useNow();

  const [selected, setSelected] = useState<UserDto[]>([]);
  // 筛选 / 排序变化后清空已选，避免批量操作作用到已不在列表中的用户（翻页保留）。
  const signature = filterSignature(filters);
  const [selectionScope, setSelectionScope] = useState(signature);
  if (selectionScope !== signature) {
    setSelectionScope(signature);
    setSelected([]);
  }
  // 打开时的记录快照：用户因操作后不再符合筛选、离开当前页时，抽屉仍可继续查看。
  const [detailSnapshot, setDetailSnapshot] = useState<UserDto | null>(null);
  const detailId = detailSnapshot?.id ?? null;
  const openDetail = (user: UserDto) => setDetailSnapshot(user);
  const closeDetail = () => setDetailSnapshot(null);
  const [feishuUser, setFeishuUser] = useState<UserDto | null>(null);
  const [feishuSyncing, setFeishuSyncing] = useState(false);
  const [createOpen, setCreateOpen] = useState(false);
  const [resetPwd, setResetPwd] = useState<string | null>(null);
  const [assignUser, setAssignUser] = useState<UserDto | null>(null);
  const [maxDevUser, setMaxDevUser] = useState<UserDto | null>(null);
  const [batchRunning, setBatchRunning] = useState(false);

  const groupsQuery = useQuery({ queryKey: ['groups'], queryFn: groupsApi.listGroups });
  const groups = groupsQuery.data;

  const query: ListUsersQuery = useMemo(() => ({
    ...toQuery(values),
    page,
    pageSize,
    orderBy: filters.sort ? SORT_COLUMNS[filters.sort] : undefined,
    orderDir: filters.dir,
  }), [values, page, pageSize, filters.sort, filters.dir]);

  const list = useQuery({
    queryKey: ['users', query],
    queryFn: () => usersApi.listUsers(query),
    placeholderData: keepPreviousData,
  });

  // 指标卡：用 page_size=1 只取 total，开销很小。
  const statDefs = [
    { key: 'all', label: '全部用户', icon: <UserOutlined />, query: {}, patch: {} },
    { key: 'online', label: '终端在线', icon: <WifiOutlined />, query: { presence: 'online' }, patch: { presence: 'online' } },
    { key: 'disabled', label: '已禁用', icon: <StopOutlined />, query: { status: 'disabled' }, patch: { status: 'disabled' } },
    { key: 'expired', label: '审批已到期', icon: <ClockCircleOutlined />, query: { grant: 'expired' }, patch: { grant: 'expired' } },
  ] as const;
  const stats = useQueries({
    queries: statDefs.map((def) => ({
      queryKey: ['users', 'stat', def.key],
      queryFn: () => usersApi.listUsers({ ...def.query, page: 1, pageSize: 1 }),
      staleTime: 15_000,
    })),
  });

  const refresh = () => {
    void queryClient.invalidateQueries({ queryKey: ['users'] });
    void queryClient.invalidateQueries({ queryKey: ['groups'] });
  };
  const detailUser = useMemo(
    () => (detailId ? list.data?.items.find((u) => u.id === detailId) ?? detailSnapshot : null),
    [list.data, detailId, detailSnapshot],
  );
  useClampPage(filters, list.data?.total);

  const syncFeishu = async (user: UserDto) => {
    setFeishuSyncing(true);
    try { await usersApi.syncFeishu(user.id); message.success('飞书状态已同步'); }
    catch (error) { message.error(describeError(error, '同步失败')); }
    finally { setFeishuSyncing(false); refresh(); }
  };
  const syncAllFeishu = async () => {
    setFeishuSyncing(true);
    try { const count = await usersApi.syncAllFeishu(); message.success(`已安排 ${count} 个飞书身份后台同步，请稍后刷新`); }
    catch (error) { message.error(describeError(error, '同步失败')); }
    finally { setFeishuSyncing(false); refresh(); }
  };

  const confirmReset = (user: UserDto) => modal.confirm({
    title: `重置「${user.username}」的密码？`,
    content: '将生成新的随机密码，旧密码立即失效。',
    okText: '重置',
    onOk: async () => {
      try { setResetPwd((await usersApi.resetPassword(user.id)).newPassword); }
      catch (err) { message.error(describeError(err, '重置密码失败')); }
    },
  });

  const toggleStatus = async (user: UserDto) => {
    const next = user.status === 'active' ? 'disabled' : 'active';
    try {
      const updated = await usersApi.updateUser(user.id, { status: next });
      setDetailSnapshot((snap) => (snap?.id === user.id ? { ...snap, status: updated.status } : snap));
      message.success(next === 'active' ? '已启用用户' : '已禁用用户，其会话已全部注销');
      refresh();
    } catch (err) {
      message.error(describeError(err, '更新状态失败'));
    }
  };

  const confirmDelete = (user: UserDto) => modal.confirm({
    title: `删除用户「${user.username}」？`,
    content: '删除后不可恢复，该用户的终端将无法再接入。',
    okText: '删除',
    okButtonProps: { danger: true },
    onOk: async () => {
      try {
        await usersApi.deleteUser(user.id);
        message.success('已删除用户');
        if (detailId === user.id) closeDetail();
        refresh();
      } catch (err) {
        message.error(describeError(err, '删除失败'));
      }
    },
  });

  const rowActions = (user: UserDto): MenuProps['items'] => [
    { key: 'peers', label: '查看终端', onClick: () => navigate(`/peers?userId=${encodeURIComponent(user.id)}&userName=${encodeURIComponent(user.username)}`) },
    { key: 'assign-group', label: '分配用户组', onClick: () => setAssignUser(user) },
    { key: 'max-devices', label: '设置终端上限', onClick: () => setMaxDevUser(user) },
    { key: 'reset', label: '重置密码', onClick: () => confirmReset(user) },
    user.feishuBindings?.length
      ? { key: 'feishu', label: '同步飞书状态', disabled: feishuSyncing, onClick: () => void syncFeishu(user) }
      : { key: 'feishu', label: '绑定飞书用户', onClick: () => setFeishuUser(user) },
    { type: 'divider' },
    { key: 'toggle', label: user.status === 'active' ? '禁用' : '启用', onClick: () => void toggleStatus(user) },
    { key: 'delete', label: '删除', danger: true, onClick: () => confirmDelete(user) },
  ];

  const batch = (kind: 'enable' | 'disable' | 'delete') => {
    const targets = selected;
    const label = { enable: '启用', disable: '禁用', delete: '删除' }[kind];
    modal.confirm({
      title: `${label} ${targets.length} 个用户？`,
      content: `${label}：${nameList(targets.map((u) => u.username))}。${
        kind === 'delete' ? '删除后不可恢复。'
          : kind === 'disable' ? '禁用后这些用户的会话会全部注销，终端无法再接入。' : ''}`,
      okText: label,
      okButtonProps: kind === 'delete' ? { danger: true } : undefined,
      onOk: async () => {
        setBatchRunning(true);
        const { ok, failed } = await runBatch(targets, (u) =>
          kind === 'delete'
            ? usersApi.deleteUser(u.id)
            : usersApi.updateUser(u.id, { status: kind === 'enable' ? 'active' : 'disabled' }),
        );
        setBatchRunning(false);
        if (failed) message.warning(`${label}完成：成功 ${ok} 个，失败 ${failed} 个`);
        else message.success(`已${label} ${ok} 个用户`);
        setSelected([]);
        refresh();
      },
    });
  };

  const groupOptions = useMemo(() => [
    { value: 'none', label: '未分组' },
    ...(groups ?? []).map((g) => ({ value: g.id, label: g.name })),
  ], [groups]);

  const fields: FilterField[] = [
    { kind: 'search', key: 'q', placeholder: '搜索用户名 / 邮箱 / 用户 ID' },
    { kind: 'select', key: 'status', label: '状态', options: [{ value: 'active', label: '正常' }, { value: 'disabled', label: '已禁用' }] },
    { kind: 'select', key: 'groupId', label: '用户组', options: groupOptions, showSearch: true, loading: groupsQuery.isLoading, width: 180 },
    { kind: 'select', key: 'presence', label: '终端', options: [{ value: 'online', label: '有在线终端' }, { value: 'offline', label: '无在线终端' }] },
    { kind: 'select', key: 'role', label: '角色', advanced: true, options: [{ value: 'admin', label: '管理员' }, { value: 'user', label: '普通用户' }] },
    { kind: 'select', key: 'accessMode', label: '访问模式', advanced: true, options: [{ value: 'approval_required', label: '审批管控' }, { value: 'legacy', label: '历史权限规则' }] },
    { kind: 'select', key: 'grant', label: '审批授权', advanced: true, options: [{ value: 'active', label: '有有效授权' }, { value: 'expired', label: '仅有已到期授权' }, { value: 'none', label: '无授权' }] },
    { kind: 'select', key: 'feishu', label: '飞书', advanced: true, options: [{ value: 'bound', label: '已绑定' }, { value: 'unbound', label: '未绑定' }] },
    { kind: 'dateRange', from: 'createdFrom', to: 'createdTo', label: '创建时间', advanced: true },
    { kind: 'dateRange', from: 'onlineFrom', to: 'onlineTo', label: '最后在线时间', advanced: true },
    { kind: 'toggle', key: 'neverOnline', label: '从未在线', advanced: true },
    { kind: 'dateRange', from: 'loginFrom', to: 'loginTo', label: '最后登录', advanced: true },
    { kind: 'toggle', key: 'neverLoggedIn', label: '从未登录', advanced: true },
  ];

  const columns: TableColumnsType<UserDto> = [
    {
      title: '用户',
      key: 'username',
      dataIndex: 'username',
      sorter: true,
      sortOrder: sortOrderOf(filters, 'username'),
      width: 240,
      render: (_, user) => (
        <Identity
          name={user.username}
          muted={user.status !== 'active'}
          onClick={() => openDetail(user)}
          sub={<>{user.role === 'admin' && <Tag color="purple" bordered={false} style={{ marginInlineEnd: 4, fontSize: 11, lineHeight: '16px' }}>管理员</Tag>}{user.email}</>}
        />
      ),
    },
    {
      title: '状态',
      dataIndex: 'status',
      width: 90,
      render: (_, user) => user.status === 'active'
        ? <Tag color="success" bordered={false}>正常</Tag>
        : <Tag bordered={false}>已禁用</Tag>,
    },
    { title: '终端 在线/注册', key: 'devices', width: 150, render: (_, user) => <DeviceMeter user={user} /> },
    { title: '用户组', key: 'groups', width: 170, render: (_, user) => <GroupTags ids={user.groupIds} groups={groups} /> },
    { title: '审批授权', key: 'grants', width: 170, render: (_, user) => <GrantSummary user={user} now={now} /> },
    { title: '飞书', key: 'feishu', width: 140, render: (_, user) => <FeishuCell user={user} /> },
    {
      title: '最后在线时间',
      key: 'lastOnlineAt',
      dataIndex: 'lastOnlineAt',
      sorter: true,
      sortOrder: sortOrderOf(filters, 'lastOnlineAt'),
      width: 130,
      render: (_, user) => <RelativeTime value={user.lastOnlineAt} empty="—" />,
    },
    {
      title: '创建时间',
      key: 'createdAt',
      dataIndex: 'createdAt',
      sorter: true,
      sortOrder: sortOrderOf(filters, 'createdAt'),
      width: 150,
      responsive: ['xl'],
      render: (_, user) => <DateTime value={user.createdAt} />,
    },
    {
      title: '操作',
      key: 'action',
      width: 110,
      fixed: 'right',
      render: (_, user) => (
        <Space size={0}>
          <Button type="link" size="small" onClick={() => openDetail(user)}>详情</Button>
          <Dropdown trigger={['click']} menu={{ items: rowActions(user) }}>
            <Button type="text" size="small" aria-label={`更多操作：${user.username}`} icon={<MoreOutlined />} />
          </Dropdown>
        </Space>
      ),
    },
  ];

  const hasFilter = filters.activeCount > 0;

  return (
    <div>
      <PageHeader
        title="用户"
        description="管理账号、用户组、飞书身份与网络访问授权"
        extra={<>
          <Button icon={<CloudSyncOutlined />} onClick={syncAllFeishu} loading={feishuSyncing}>同步飞书用户</Button>
          <Button type="primary" icon={<PlusOutlined />} onClick={() => setCreateOpen(true)}>新建用户</Button>
        </>}
      />

      <div className="stat-strip">
        {statDefs.map((def, i) => {
          const active = def.key === 'all'
            ? filters.activeCount === 0
            : Object.entries(def.query).every(([k, v]) => values[k] === v);
          return (
            <button
              key={def.key}
              type="button"
              className={`stat-chip${active ? ' is-active' : ''}`}
              onClick={() => {
                if (def.key === 'all') filters.reset();
                else if (active) filters.set(Object.fromEntries(Object.keys(def.query).map((k) => [k, undefined])));
                else filters.set(def.patch);
              }}
            >
              <span className="stat-chip-label">{def.icon}{def.label}</span>
              <span className="stat-chip-value">{stats[i].data?.total ?? '—'}</span>
            </button>
          );
        })}
      </div>

      <FilterBar filters={filters} fields={fields} />
      <ListCard
        total={list.data?.total}
        title="用户列表"
        selectedCount={selected.length}
        onClearSelection={() => setSelected([])}
        batchActions={<>
          <Button size="small" icon={<CheckCircleOutlined />} loading={batchRunning} onClick={() => batch('enable')}>启用</Button>
          <Button size="small" icon={<StopOutlined />} loading={batchRunning} onClick={() => batch('disable')}>禁用</Button>
          <Button size="small" danger icon={<DeleteOutlined />} loading={batchRunning} onClick={() => batch('delete')}>删除</Button>
        </>}
        onRefresh={refresh}
        refreshing={list.isFetching}
        error={list.error}
        errorTitle="加载用户列表失败"
      >
        <Table<UserDto>
          rowKey="id"
          columns={columns}
          dataSource={list.data?.items ?? []}
          loading={list.isPending || (list.isFetching && list.isPlaceholderData)}
          scroll={{ x: 1240 }}
          rowSelection={{
            selectedRowKeys: selected.map((u) => u.id),
            onChange: (_keys, rows) => setSelected(rows),
            preserveSelectedRowKeys: true,
          }}
          onChange={(pagination, _f, sorter) => {
            const s = Array.isArray(sorter) ? sorter[0] : sorter;
            const key = s?.order ? String(s.columnKey) : undefined;
            const dir = s?.order === 'ascend' ? 'asc' : s?.order === 'descend' ? 'desc' : undefined;
            if (key !== filters.sort || dir !== filters.dir) filters.setSort(key, dir);
            else filters.setPage(pagination.current ?? 1, pagination.pageSize);
          }}
          pagination={{
            current: page,
            pageSize,
            total: list.data?.total ?? 0,
            showSizeChanger: true,
            pageSizeOptions: [10, 20, 50, 100],
            showTotal: (total, range) => `${range[0]}-${range[1]} / 共 ${total} 条`,
          }}
          locale={{
            emptyText: list.isPending ? ' ' : hasFilter
              ? <EmptyStateWithAction variant="search-empty" onAction={filters.reset} />
              : <EmptyStateWithAction variant="users-empty" onAction={() => setCreateOpen(true)} />,
          }}
        />
      </ListCard>

      <UserDetailDrawer
        user={detailUser}
        groups={groups}
        onClose={closeDetail}
        onSaved={refresh}
        actions={rowActions}
      />
      {feishuUser && <FeishuBindingModal key={feishuUser.id} user={feishuUser} onClose={() => setFeishuUser(null)} onSuccess={refresh} />}
      <CreateUserModal open={createOpen} onClose={() => setCreateOpen(false)} onCreated={refresh} />
      <ResetPasswordModal open={resetPwd !== null} onClose={() => setResetPwd(null)} newPassword={resetPwd ?? ''} />
      <AssignGroupModal open={assignUser !== null} user={assignUser} onClose={() => setAssignUser(null)} onSaved={refresh} />
      <SetMaxDevicesModal open={maxDevUser !== null} user={maxDevUser} onClose={() => setMaxDevUser(null)} onSaved={refresh} />
    </div>
  );
}
