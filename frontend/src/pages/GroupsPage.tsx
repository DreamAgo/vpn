/**
 * 用户组管理页。
 *
 * - 组的可路由网段决定其成员经 VPN 可访问的网段（访问控制）；
 * - 列表在前端筛选（组数量有限），支持按名称 / 网段（含按 IP 反查所在网段）/ 成员情况筛选；
 * - 成员数可直接跳转到用户、节点列表查看该组成员。
 */
import { useMemo, useState } from 'react';
import { App, Button, Space, Table, Tooltip, Typography } from 'antd';
import type { TableColumnsType } from 'antd';
import { PlusOutlined } from '@ant-design/icons';
import { useQuery } from '@tanstack/react-query';
import { useNavigate } from 'react-router-dom';

import { groupsApi } from '@/services/groups';
import { ApiError } from '@/services/http';
import { ErrorCodes } from '@/types/api';
import type { UserGroupDto } from '@/types/api';
import { EditGroupModal } from '@/components/EditGroupModal';
import { EmptyStateWithAction } from '@/components/EmptyStateWithAction';
import { PageHeader } from '@/components/PageHeader';
import { FilterBar, type FilterField } from '@/components/list/FilterBar';
import { ListCard } from '@/components/list/ListCard';
import { RouteTags } from '@/components/list/RouteTags';
import { DateTime } from '@/components/list/cells';
import { useClampPage, useUrlFilters } from '@/hooks/useUrlFilters';
import { cidrMatches } from '@/utils/cidr';

const { Text } = Typography;

function describeError(err: unknown, fallback: string): string {
  if (err instanceof ApiError) {
    switch (err.code) {
      case ErrorCodes.DuplicateResource:
        return '用户组名称已存在';
      case ErrorCodes.NoAccess:
      case ErrorCodes.RequireAdmin:
        return '无权限执行该操作';
      default:
        return err.message || fallback;
    }
  }
  return fallback;
}

export function GroupsPage() {
  const { message, modal } = App.useApp();
  const navigate = useNavigate();
  const filters = useUrlFilters(20);
  const { values } = filters;
  const [editing, setEditing] = useState<UserGroupDto | null>(null);
  const [modalOpen, setModalOpen] = useState(false);

  const groups = useQuery({ queryKey: ['groups'], queryFn: groupsApi.listGroups });

  const rows = useMemo(() => {
    const q = values.q?.trim().toLowerCase() ?? '';
    return (groups.data ?? []).filter((g) => {
      if (q && !g.name.toLowerCase().includes(q) && !g.routes.some((r) => cidrMatches(q, r))) return false;
      if (values.members === 'has' && g.memberCount === 0) return false;
      if (values.members === 'none' && g.memberCount > 0) return false;
      if (values.routes === 'has' && g.routes.length === 0) return false;
      if (values.routes === 'none' && g.routes.length > 0) return false;
      return true;
    });
  }, [groups.data, values]);
  useClampPage(filters, groups.isPending ? undefined : rows.length);

  const openCreate = () => { setEditing(null); setModalOpen(true); };
  const openEdit = (g: UserGroupDto) => { setEditing(g); setModalOpen(true); };

  const confirmDelete = (g: UserGroupDto) => modal.confirm({
    title: `删除用户组「${g.name}」？`,
    content: g.memberCount > 0
      ? `该组有 ${g.memberCount} 名成员，删除后他们将解组并回退到全局默认网段。`
      : '删除后不可恢复。',
    okText: '删除',
    okButtonProps: { danger: true },
    onOk: async () => {
      try {
        await groupsApi.deleteGroup(g.id);
        message.success('已删除用户组（成员已自动解组）');
        void groups.refetch();
      } catch (err) {
        message.error(describeError(err, '删除失败'));
      }
    },
  });

  const q = values.q?.trim() ?? '';
  const fields: FilterField[] = [
    { kind: 'search', key: 'q', placeholder: '搜索组名 / 网段，输入 IP 可反查所在网段' },
    { kind: 'select', key: 'members', label: '成员', options: [{ value: 'has', label: '有成员' }, { value: 'none', label: '无成员' }] },
    { kind: 'select', key: 'routes', label: '可路由网段', options: [{ value: 'has', label: '已配置' }, { value: 'none', label: '未配置' }] },
  ];

  const columns: TableColumnsType<UserGroupDto> = [
    {
      title: '组名',
      dataIndex: 'name',
      width: 200,
      sorter: (a, b) => a.name.localeCompare(b.name, 'zh-CN'),
      render: (name: string, g) => <a className="cell-identity-name" onClick={() => openEdit(g)}>{name}</a>,
    },
    {
      title: '可路由网段',
      dataIndex: 'routes',
      render: (routes: string[]) => routes.length === 0
        ? <Text type="secondary">仅 VPN 子网 + 站点网关</Text>
        : <RouteTags routes={routes} max={5} highlight={q ? (r) => cidrMatches(q, r) : undefined} />,
    },
    {
      title: '成员',
      dataIndex: 'memberCount',
      width: 150,
      sorter: (a, b) => a.memberCount - b.memberCount,
      render: (n: number, g) => n > 0 ? (
        <Space size={12}>
          <Tooltip title="查看组内用户"><a onClick={() => navigate(`/users?groupId=${g.id}`)}>{n} 人</a></Tooltip>
          <Tooltip title="查看组内用户的节点"><a onClick={() => navigate(`/peers?groupId=${g.id}`)}>节点</a></Tooltip>
        </Space>
      ) : <Text type="secondary">0 人</Text>,
    },
    {
      title: '创建时间',
      dataIndex: 'createdAt',
      width: 160,
      sorter: (a, b) => a.createdAt - b.createdAt,
      render: (t: number) => <DateTime value={t} />,
    },
    {
      title: '操作',
      key: 'action',
      width: 130,
      fixed: 'right',
      render: (_, record) => (
        <Space size={0}>
          <Button type="link" size="small" onClick={() => openEdit(record)}>编辑</Button>
          <Button type="link" size="small" danger onClick={() => confirmDelete(record)}>删除</Button>
        </Space>
      ),
    },
  ];

  return (
    <div>
      <PageHeader
        title="用户组"
        description="组的可路由网段决定其成员经 VPN 可访问的网段；未分组用户回退到全局默认网段"
        extra={<Button type="primary" icon={<PlusOutlined />} onClick={openCreate}>新建用户组</Button>}
      />
      <FilterBar filters={filters} fields={fields} />
      <ListCard
        title="用户组列表"
        total={rows.length}
        onRefresh={() => void groups.refetch()}
        refreshing={groups.isFetching}
        error={groups.error}
        errorTitle="加载用户组失败"
      >
        <Table<UserGroupDto>
          rowKey="id"
          columns={columns}
          dataSource={rows}
          loading={groups.isPending}
          scroll={{ x: 860 }}
          pagination={{
            current: filters.page,
            pageSize: filters.pageSize,
            showSizeChanger: true,
            hideOnSinglePage: true,
            onChange: (p, size) => filters.setPage(p, size),
          }}
          locale={{
            emptyText: groups.isPending ? ' ' : filters.activeCount > 0
              ? <EmptyStateWithAction variant="search-empty" onAction={filters.reset} />
              : <EmptyStateWithAction title="还没有用户组" description="创建用户组并配置可路由网段，按组控制访问范围" onAction={openCreate} action={<Button type="primary" onClick={openCreate}>新建用户组</Button>} />,
          }}
        />
      </ListCard>
      <EditGroupModal
        open={modalOpen}
        group={editing}
        onClose={() => setModalOpen(false)}
        onSaved={() => void groups.refetch()}
      />
    </div>
  );
}
