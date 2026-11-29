/**
 * 节点（终端设备）管理页。
 *
 * - 服务端分页 / 排序 / 多条件筛选，筛选条件写入 URL；每 10 秒自动刷新；
 * - 从用户页「查看终端」跳转时带 userId，可在已筛选标签中移除；
 * - 支持批量强制下线 / 彻底删除；详情抽屉展示完整字段。
 */
import { useMemo, useState } from 'react';
import { App, Button, Descriptions, Drawer, Dropdown, Space, Table, Tag, Tooltip, Typography } from 'antd';
import type { MenuProps, TableColumnsType } from 'antd';
import {
  ApiOutlined,
  ClusterOutlined,
  DeleteOutlined,
  DisconnectOutlined,
  LinkOutlined,
  MoreOutlined,
  WifiOutlined,
  PartitionOutlined,
} from '@ant-design/icons';
import { keepPreviousData, useQueries, useQuery, useQueryClient } from '@tanstack/react-query';
import { useNavigate } from 'react-router-dom';
import dayjs from 'dayjs';

import { peersApi } from '@/services/peers';
import { groupsApi } from '@/services/groups';
import { clusterApi, clusterGatewaysQueryKey } from '@/services/cluster';
import { ApiError } from '@/services/http';
import { ErrorCodes } from '@/types/api';
import type { AdminPeerQuery, AdminPeerView } from '@/types/api';
import { NodeStatusDot } from '@/components/NodeStatusDot';
import { EmptyStateWithAction } from '@/components/EmptyStateWithAction';
import { EditPeerRoutesModal } from '@/components/EditPeerRoutesModal';
import { ClusterGatewaysModal } from '@/components/ClusterGatewaysModal';
import { EditPeerGatewayModal } from '@/components/EditPeerGatewayModal';
import { PageHeader } from '@/components/PageHeader';
import { FilterBar, type FilterField } from '@/components/list/FilterBar';
import { ListCard } from '@/components/list/ListCard';
import { DateTime, RelativeTime } from '@/components/list/cells';
import { nameList, runBatch } from '@/utils/batch';
import { filterSignature, numParam, sortOrderOf, useClampPage, useUrlFilters, type FilterValues } from '@/hooks/useUrlFilters';

const { Text } = Typography;

function isSiteGateway(peer: AdminPeerView): boolean {
  return (peer.routedSubnets ?? []).length > 0;
}

function describeError(err: unknown, fallback: string): string {
  if (err instanceof ApiError) {
    switch (err.code) {
      case ErrorCodes.PeerNotFound:
        return '节点不存在或已被移除';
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
  deviceName: 'device_name',
  username: 'username',
  vpnIp: 'vpn_ip',
  lastSeenAt: 'last_seen_at',
  createdAt: 'created_at',
};

const OS_OPTIONS = [
  { value: 'windows', label: 'Windows' },
  { value: 'mac', label: 'macOS' },
  { value: 'linux', label: 'Linux' },
  { value: 'android', label: 'Android' },
  { value: 'ios', label: 'iOS' },
];

function toQuery(values: FilterValues): AdminPeerQuery {
  return {
    search: values.q,
    status: values.status,
    userId: values.userId,
    groupId: values.groupId,
    siteGateway: values.siteGateway,
    os: values.os,
    clientVersion: values.version,
    gatewayId: values.gatewayId,
    lastSeenFrom: numParam(values.seenFrom),
    lastSeenTo: numParam(values.seenTo),
    createdFrom: numParam(values.createdFrom),
    createdTo: numParam(values.createdTo),
  };
}

function Quality({ peer }: { peer: AdminPeerView }) {
  const rtt = peer.gatewayQuality?.rttMs ?? peer.rttMs;
  const loss = peer.gatewayQuality?.lossPct ?? peer.lossPct;
  if (peer.status !== 'online' || (rtt == null && loss == null)) return <Text type="secondary">—</Text>;
  const bad = (loss ?? 0) >= 5 || (rtt ?? 0) >= 200;
  return (
    <div className="cell-stack">
      <span className="cell-mono" style={{ color: bad ? '#d97706' : undefined }}>{rtt == null ? '—' : `${rtt} ms`}</span>
      <span className="cell-muted">丢包 {loss ?? 0}%</span>
    </div>
  );
}

export function PeersPage() {
  const { message, modal } = App.useApp();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const filters = useUrlFilters(20, ['userName']);
  const { values, page, pageSize } = filters;

  const [selected, setSelected] = useState<AdminPeerView[]>([]);
  // 筛选 / 排序变化后清空已选，避免批量操作作用到已不在列表中的节点（翻页保留）。
  const signature = filterSignature(filters);
  const [selectionScope, setSelectionScope] = useState(signature);
  if (selectionScope !== signature) {
    setSelectionScope(signature);
    setSelected([]);
  }
  // 打开时的记录快照：节点离开当前页（筛选 / 轮询刷新）时抽屉仍可继续查看。
  const [detailSnapshot, setDetailSnapshot] = useState<AdminPeerView | null>(null);
  const detailId = detailSnapshot?.id ?? null;
  const openDetail = (peer: AdminPeerView) => setDetailSnapshot(peer);
  const closeDetail = () => setDetailSnapshot(null);
  const [editRoutes, setEditRoutes] = useState<AdminPeerView | null>(null);
  const [showGateways, setShowGateways] = useState(false);
  const [editGateway, setEditGateway] = useState<AdminPeerView | null>(null);
  const [batchRunning, setBatchRunning] = useState(false);

  const gateways = useQuery({
    queryKey: clusterGatewaysQueryKey,
    queryFn: clusterApi.listGateways,
    refetchInterval: (q) => (q.state.data === null ? false : 10_000),
  });
  const clusterEnabled = gateways.data != null;
  const groupsQuery = useQuery({ queryKey: ['groups'], queryFn: groupsApi.listGroups });

  const query: AdminPeerQuery = useMemo(() => ({
    ...toQuery(values),
    page,
    pageSize,
    orderBy: filters.sort ? SORT_COLUMNS[filters.sort] : undefined,
    orderDir: filters.dir,
  }), [values, page, pageSize, filters.sort, filters.dir]);

  const list = useQuery({
    queryKey: ['peers', query],
    queryFn: () => peersApi.listAdminPeers(query),
    placeholderData: keepPreviousData,
    refetchInterval: 10_000,
  });

  const statDefs: { key: string; label: string; icon: React.ReactNode; query: FilterValues }[] = [
    { key: 'all', label: '全部节点', icon: <ApiOutlined />, query: {} },
    { key: 'online', label: '在线', icon: <WifiOutlined />, query: { status: 'online' } },
    { key: 'offline', label: '离线', icon: <DisconnectOutlined />, query: { status: 'offline' } },
    { key: 'site', label: '站点网关', icon: <PartitionOutlined />, query: { siteGateway: 'yes' } },
  ];
  const stats = useQueries({
    queries: statDefs.map((def) => ({
      queryKey: ['peers', 'stat', def.key],
      queryFn: () => peersApi.listAdminPeers({ ...def.query, page: 1, pageSize: 1 }),
      refetchInterval: 15_000,
    })),
  });

  const refresh = () => {
    void queryClient.invalidateQueries({ queryKey: ['peers'] });
  };
  const detail = useMemo(
    () => (detailId ? list.data?.items.find((p) => p.id === detailId) ?? detailSnapshot : null),
    [list.data, detailId, detailSnapshot],
  );
  useClampPage(filters, list.data?.total);

  const confirmForceRemove = (peer: AdminPeerView) => modal.confirm({
    title: `强制下线「${peer.deviceName}」？`,
    content: '将立即撤销该节点的接入，用户需要重新注册设备。',
    okText: '强制下线',
    okButtonProps: { danger: true },
    onOk: async () => {
      try {
        await peersApi.forceRemovePeer(peer.id);
        setDetailSnapshot((snap) => (snap?.id === peer.id ? { ...snap, status: 'force_removed' } : snap));
        message.success('已强制下线节点');
        refresh();
      }
      catch (err) { message.error(describeError(err, '强制下线失败')); }
    },
  });

  const confirmPurge = (peer: AdminPeerView) => modal.confirm({
    title: `彻底删除「${peer.deviceName}」？`,
    content: '将摘除隧道、删除记录并回收 VPN IP，不可恢复。',
    okText: '彻底删除',
    okButtonProps: { danger: true },
    onOk: async () => {
      try {
        await peersApi.purgePeer(peer.id);
        message.success('已彻底删除节点并回收 IP');
        if (detailId === peer.id) closeDetail();
        refresh();
      } catch (err) { message.error(describeError(err, '彻底删除失败')); }
    },
  });

  const rowActions = (peer: AdminPeerView): MenuProps['items'] => [
    { key: 'routes', label: '设置站点网关', onClick: () => setEditRoutes(peer) },
    ...(clusterEnabled ? [{ key: 'gateway', label: '连接网关', onClick: () => setEditGateway(peer) }] : []),
    { key: 'user', label: '只看该用户的节点', onClick: () => filters.set({ userId: peer.userId, userName: peer.username }) },
    { type: 'divider' as const },
    { key: 'force', label: '强制下线', danger: true, disabled: peer.status === 'force_removed' || peer.status === 'deleted', onClick: () => confirmForceRemove(peer) },
    { key: 'purge', label: '彻底删除', danger: true, onClick: () => confirmPurge(peer) },
  ];

  const batch = (kind: 'force' | 'purge') => {
    const targets = selected;
    const label = kind === 'force' ? '强制下线' : '彻底删除';
    modal.confirm({
      title: `${label} ${targets.length} 个节点？`,
      content: kind === 'purge'
        ? `将摘除隧道、删除记录并回收 IP，不可恢复：${nameList(targets.map((p) => p.deviceName))}`
        : `将立即撤销接入：${nameList(targets.map((p) => p.deviceName))}`,
      okText: label,
      okButtonProps: { danger: true },
      onOk: async () => {
        setBatchRunning(true);
        const { ok, failed } = await runBatch(targets, (p) =>
          kind === 'force' ? peersApi.forceRemovePeer(p.id) : peersApi.purgePeer(p.id),
        );
        setBatchRunning(false);
        if (failed) message.warning(`${label}完成：成功 ${ok} 个，失败 ${failed} 个`);
        else message.success(`已${label} ${ok} 个节点`);
        setSelected([]);
        refresh();
      },
    });
  };

  const gatewayName = (id: string) => gateways.data?.find((g) => g.id === id)?.name ?? id;

  const fields: FilterField[] = [
    { kind: 'search', key: 'q', placeholder: '搜索设备名 / 用户 / 邮箱 / IP / endpoint / 公钥', width: 320 },
    {
      kind: 'select', key: 'status', label: '状态', options: [
        { value: 'online', label: '在线' },
        { value: 'offline', label: '离线' },
        { value: 'force_removed', label: '已强制下线' },
        { value: 'deleted', label: '已删除' },
      ],
    },
    {
      kind: 'select', key: 'groupId', label: '用户组', showSearch: true, loading: groupsQuery.isLoading, width: 180,
      options: [{ value: 'none', label: '未分组' }, ...(groupsQuery.data ?? []).map((g) => ({ value: g.id, label: g.name }))],
    },
    { kind: 'select', key: 'siteGateway', label: '站点网关', options: [{ value: 'yes', label: '已启用' }, { value: 'no', label: '未启用' }] },
    { kind: 'hidden', key: 'userId', label: '用户', format: (v, all) => all.userName ?? v, clears: ['userName'] },
    { kind: 'select', key: 'os', label: '系统', advanced: true, options: OS_OPTIONS },
    { kind: 'text', key: 'version', label: '客户端版本', placeholder: '如 0.1.5，前缀匹配', advanced: true },
    ...(clusterEnabled ? [{
      kind: 'select' as const, key: 'gatewayId', label: '当前网关', advanced: true, width: 200,
      options: (gateways.data ?? []).map((g) => ({ value: g.id, label: g.name })),
    }] : []),
    { kind: 'dateRange', from: 'seenFrom', to: 'seenTo', label: '最后心跳', showTime: true, advanced: true },
    { kind: 'dateRange', from: 'createdFrom', to: 'createdTo', label: '注册时间', advanced: true },
  ];

  const columns: TableColumnsType<AdminPeerView> = [
    {
      title: '设备',
      key: 'deviceName',
      dataIndex: 'deviceName',
      sorter: true,
      sortOrder: sortOrderOf(filters, 'deviceName'),
      width: 200,
      render: (_, peer) => (
        <div className="cell-stack">
          <a className="cell-identity-name" onClick={() => openDetail(peer)}>{peer.deviceName}</a>
          <span className="cell-muted">{peer.osInfo ?? '未知系统'}</span>
        </div>
      ),
    },
    {
      title: '状态',
      dataIndex: 'status',
      width: 120,
      render: (_, peer) => (
        <div className="cell-stack">
          <NodeStatusDot status={peer.status} lastSeen={peer.lastSeenAt} size="sm" />
          {peer.status === 'online' && peer.onlineSince && (
            <span className="cell-muted">已在线 {dayjs(peer.onlineSince).fromNow(true)}</span>
          )}
        </div>
      ),
    },
    {
      title: '所属用户',
      key: 'username',
      dataIndex: 'username',
      sorter: true,
      sortOrder: sortOrderOf(filters, 'username'),
      width: 170,
      render: (_, peer) => (
        <div className="cell-stack">
          <Tooltip title="只看该用户的节点">
            <a onClick={() => filters.set({ userId: peer.userId, userName: peer.username })}>{peer.username}</a>
          </Tooltip>
          <span className="cell-muted">{peer.email}</span>
        </div>
      ),
    },
    {
      title: '虚拟 IP',
      key: 'vpnIp',
      dataIndex: 'vpnIp',
      sorter: true,
      sortOrder: sortOrderOf(filters, 'vpnIp'),
      width: 140,
      render: (_, peer) => <Text className="cell-mono" copyable={{ text: peer.vpnIp }}>{peer.vpnIp}</Text>,
    },
    ...(clusterEnabled ? [{
      title: '当前网关',
      key: 'currentGateway',
      width: 150,
      render: (_: unknown, peer: AdminPeerView) =>
        peer.currentGatewayId ? <Tag bordered={false} color="geekblue">{gatewayName(peer.currentGatewayId)}</Tag> : <Text type="secondary">—</Text>,
    }] : []),
    { title: '连接质量', key: 'quality', width: 100, render: (_, peer) => <Quality peer={peer} /> },
    {
      title: '客户端',
      dataIndex: 'clientVersion',
      width: 100,
      render: (_, peer) => peer.clientVersion
        ? <span className="cell-mono">v{peer.clientVersion.replace(/^v/, '')}</span>
        : <Text type="secondary">—</Text>,
    },
    {
      title: '最后心跳',
      key: 'lastSeenAt',
      dataIndex: 'lastSeenAt',
      sorter: true,
      sortOrder: sortOrderOf(filters, 'lastSeenAt'),
      width: 120,
      render: (_, peer) => <RelativeTime value={peer.lastSeenAt} empty="从未" />,
    },
    {
      title: '公网 endpoint',
      dataIndex: 'endpoint',
      width: 170,
      ellipsis: true,
      responsive: ['xl'],
      render: (_, peer) => peer.endpoint ? <span className="cell-mono">{peer.endpoint}</span> : <Text type="secondary">—</Text>,
    },
    {
      title: '站点网关',
      key: 'siteGateway',
      width: 110,
      render: (_, peer) => isSiteGateway(peer)
        ? <Tooltip title={(peer.routedSubnets ?? []).join('、')}><Tag color="blue" bordered={false}>{peer.routedSubnets?.length} 个网段</Tag></Tooltip>
        : <Text type="secondary">—</Text>,
    },
    {
      title: '注册时间',
      key: 'createdAt',
      dataIndex: 'createdAt',
      sorter: true,
      sortOrder: sortOrderOf(filters, 'createdAt'),
      width: 140,
      responsive: ['xxl'],
      render: (_, peer) => <DateTime value={peer.createdAt} />,
    },
    {
      title: '操作',
      key: 'action',
      width: 110,
      fixed: 'right',
      render: (_, peer) => (
        <Space size={0}>
          <Button type="link" size="small" onClick={() => openDetail(peer)}>详情</Button>
          <Dropdown trigger={['click']} menu={{ items: rowActions(peer) }}>
            <Button type="text" size="small" aria-label={`更多操作：${peer.deviceName}`} icon={<MoreOutlined />} />
          </Dropdown>
        </Space>
      ),
    },
  ];

  const hasFilter = filters.activeCount > 0;

  return (
    <div>
      <PageHeader
        title="节点"
        description="已注册的终端设备与站点网关，每 10 秒自动刷新"
        extra={<>
          {clusterEnabled && <Button icon={<ClusterOutlined />} onClick={() => setShowGateways(true)}>集群网关</Button>}
          {gateways.isError && <Button onClick={() => void gateways.refetch()}>重试读取集群网关</Button>}
          <Button icon={<LinkOutlined />} onClick={() => navigate('/connect')}>接入指南</Button>
        </>}
      />

      <div className="stat-strip">
        {statDefs.map((def, i) => {
          const entries = Object.entries(def.query);
          const active = entries.length === 0
            ? filters.activeCount === 0
            : entries.every(([k, v]) => values[k] === v);
          return (
            <button
              key={def.key}
              type="button"
              className={`stat-chip${active ? ' is-active' : ''}`}
              onClick={() => {
                if (entries.length === 0) filters.reset();
                else if (active) filters.set(Object.fromEntries(entries.map(([k]) => [k, undefined])));
                else filters.set(def.query);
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
        title="节点列表"
        total={list.data?.total}
        selectedCount={selected.length}
        onClearSelection={() => setSelected([])}
        batchActions={<>
          <Button size="small" danger icon={<DisconnectOutlined />} loading={batchRunning} onClick={() => batch('force')}>强制下线</Button>
          <Button size="small" danger icon={<DeleteOutlined />} loading={batchRunning} onClick={() => batch('purge')}>彻底删除</Button>
        </>}
        onRefresh={refresh}
        refreshing={list.isFetching}
        error={list.error}
        errorTitle="加载节点列表失败"
      >
        <Table<AdminPeerView>
          rowKey="id"
          columns={columns}
          dataSource={list.data?.items ?? []}
          loading={list.isPending || (list.isFetching && list.isPlaceholderData)}
          scroll={{ x: clusterEnabled ? 1500 : 1350 }}
          rowSelection={{
            selectedRowKeys: selected.map((p) => p.id),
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
              : <EmptyStateWithAction variant="peers-empty" onAction={() => navigate('/connect')} />,
          }}
        />
      </ListCard>

      <Drawer
        title={detail ? detail.deviceName : '节点详情'}
        width={560}
        open={detail !== null}
        onClose={closeDetail}
        extra={detail && (
          <Dropdown trigger={['click']} menu={{ items: rowActions(detail) }}>
            <Button icon={<MoreOutlined />}>操作</Button>
          </Dropdown>
        )}
      >
        {detail && (
          <Descriptions column={1} bordered size="small" items={[
            { key: 'status', label: '状态', children: <NodeStatusDot status={detail.status} lastSeen={detail.lastSeenAt} /> },
            { key: 'user', label: '所属用户', children: `${detail.username}（${detail.email}）` },
            { key: 'ip', label: '虚拟 IP', children: <Text code copyable>{detail.vpnIp}</Text> },
            { key: 'endpoint', label: '公网 endpoint', children: detail.endpoint ?? '—' },
            { key: 'os', label: '操作系统', children: detail.osInfo ?? '—' },
            { key: 'version', label: '客户端版本', children: detail.clientVersion ?? '—' },
            ...(clusterEnabled ? [{ key: 'gw', label: '当前网关', children: detail.currentGatewayId ? gatewayName(detail.currentGatewayId) : '—' }] : []),
            { key: 'quality', label: '连接质量', children: <Quality peer={detail} /> },
            {
              key: 'routes', label: '站点 LAN 网段', children: (
                <Space direction="vertical" size={4}>
                  <div className="tag-list">
                    {detail.routedSubnets?.length
                      ? detail.routedSubnets.map((cidr) => <Tag key={cidr} className="cell-mono">{cidr}</Tag>)
                      : <Text type="secondary">未启用站点网关</Text>}
                  </div>
                  <Button type="link" size="small" style={{ padding: 0 }} onClick={() => setEditRoutes(detail)}>设置站点网关</Button>
                </Space>
              ),
            },
            { key: 'pk', label: 'WireGuard 公钥', children: <Text code copyable={{ text: detail.wgPublicKey }} style={{ wordBreak: 'break-all' }}>{detail.wgPublicKey}</Text> },
            { key: 'seen', label: '最后心跳', children: detail.lastSeenAt ? `${dayjs(detail.lastSeenAt).format('YYYY-MM-DD HH:mm:ss')}（${dayjs(detail.lastSeenAt).fromNow()}）` : '从未' },
            { key: 'created', label: '注册时间', children: dayjs(detail.createdAt).format('YYYY-MM-DD HH:mm:ss') },
          ]} />
        )}
      </Drawer>

      {editRoutes && (
        <EditPeerRoutesModal open peer={editRoutes} onClose={() => setEditRoutes(null)} onSaved={refresh} />
      )}
      {showGateways && gateways.data && (
        <ClusterGatewaysModal gateways={gateways.data} onClose={() => setShowGateways(false)} />
      )}
      {editGateway && gateways.data && (
        <EditPeerGatewayModal key={editGateway.id} peer={editGateway} gateways={gateways.data} onClose={() => setEditGateway(null)} />
      )}
    </div>
  );
}
