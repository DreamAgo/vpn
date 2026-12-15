/**
 * 转发 IP 黑名单管理页。
 *
 * 拦截经过服务端转发到目标 IP / 网段的流量，并支持按规则为指定用户放行。
 */
import { useEffect, useMemo, useState } from 'react';
import {
  Alert,
  App,
  Button,
  Form,
  Input,
  Modal,
  Select,
  Space,
  Switch,
  Table,
  Tag,
  Typography,
} from 'antd';
import type { TableColumnsType } from 'antd';
import { PlusOutlined } from '@ant-design/icons';
import { useQuery } from '@tanstack/react-query';

import { forwardBlacklistApi } from '@/services/forwardBlacklist';
import { usersApi } from '@/services/users';
import { ApiError } from '@/services/http';
import { ErrorCodes } from '@/types/api';
import type { BlacklistAllowedUserDto, ForwardBlacklistRuleDto } from '@/types/api';
import { cidrMatches, isValidCidr } from '@/utils/cidr';
import { EmptyStateWithAction } from '@/components/EmptyStateWithAction';
import { PageHeader } from '@/components/PageHeader';
import { FilterBar, type FilterField } from '@/components/list/FilterBar';
import { ListCard } from '@/components/list/ListCard';
import { DateTime } from '@/components/list/cells';
import { useClampPage, useUrlFilters } from '@/hooks/useUrlFilters';

const { Text } = Typography;

const IPV4_RE =
  /^(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$/;

function isValidBlacklistTarget(raw: string): boolean {
  const value = raw.trim();
  if (!value) return false;
  if (value.includes('/')) {
    return isValidCidr(value) && !value.endsWith('/0');
  }
  return IPV4_RE.test(value);
}

function formatTarget(cidr: string): string {
  return cidr.endsWith('/32') ? cidr.slice(0, -3) : cidr;
}

function describeError(err: unknown, fallback: string): string {
  if (err instanceof ApiError) {
    if (err.code === ErrorCodes.DuplicateResource) return '该目标 IP 或网段已在黑名单中';
    if (err.code === ErrorCodes.NoAccess || err.code === ErrorCodes.RequireAdmin)
      return '无权限执行该操作';
    return err.message || fallback;
  }
  return fallback;
}

interface FormValues {
  cidr: string;
  description: string;
  enabled: boolean;
  allowedUserIds: string[];
}

export function ForwardBlacklistPage() {
  const { message, modal } = App.useApp();
  const filters = useUrlFilters(20);
  const { values } = filters;

  const [editing, setEditing] = useState<ForwardBlacklistRuleDto | null>(null);
  const [modalOpen, setModalOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [togglingId, setTogglingId] = useState<string | null>(null);
  const [userSearch, setUserSearch] = useState('');
  const [form] = Form.useForm<FormValues>();

  const rulesQuery = useQuery({
    queryKey: ['forward-blacklist'],
    queryFn: forwardBlacklistApi.list,
  });
  const { refetch } = rulesQuery;

  const usersQuery = useQuery({
    queryKey: ['forward-blacklist-users', userSearch],
    queryFn: () =>
      usersApi.listUsers({
        page: 1,
        pageSize: 100,
        search: userSearch.trim() || undefined,
      }),
    enabled: modalOpen,
  });

  const userOptions = useMemo(() => {
    const map = new Map<string, BlacklistAllowedUserDto>();
    for (const u of editing?.allowedUsers ?? []) {
      map.set(u.id, u);
    }
    for (const u of usersQuery.data?.items ?? []) {
      map.set(u.id, {
        id: u.id,
        username: u.username,
        email: u.email,
        status: u.status,
      });
    }
    return Array.from(map.values()).map((u) => ({
      value: u.id,
      label: u.email ? `${u.username} (${u.email})` : u.username,
      disabled: u.status !== 'active' && !(editing?.allowedUsers ?? []).some((x) => x.id === u.id),
    }));
  }, [editing, usersQuery.data]);

  const rows = useMemo(() => {
    const q = values.q?.trim().toLowerCase() ?? '';
    return (rulesQuery.data ?? []).filter((rule) => {
      if (values.status === 'enabled' && !rule.enabled) return false;
      if (values.status === 'disabled' && rule.enabled) return false;
      if (values.exemption === 'yes' && rule.allowedUsers.length === 0) return false;
      if (values.exemption === 'no' && rule.allowedUsers.length > 0) return false;
      if (q) {
        const hitTarget = cidrMatches(q, rule.cidr) || formatTarget(rule.cidr).includes(q);
        const hitDesc = rule.description.toLowerCase().includes(q);
        const hitUser = rule.allowedUsers.some(
          (u) => u.username.toLowerCase().includes(q) || u.email.toLowerCase().includes(q),
        );
        if (!hitTarget && !hitDesc && !hitUser) return false;
      }
      return true;
    });
  }, [rulesQuery.data, values]);
  useClampPage(filters, rulesQuery.isPending ? undefined : rows.length);

  useEffect(() => {
    if (modalOpen) {
      form.setFieldsValue({
        cidr: editing ? formatTarget(editing.cidr) : '',
        description: editing?.description ?? '',
        enabled: editing ? editing.enabled : true,
        allowedUserIds: editing ? editing.allowedUsers.map((u) => u.id) : [],
      });
    }
  }, [modalOpen, editing, form]);

  const openCreate = () => {
    setEditing(null);
    setUserSearch('');
    setModalOpen(true);
  };

  const openEdit = (rule: ForwardBlacklistRuleDto) => {
    setEditing(rule);
    setUserSearch('');
    setModalOpen(true);
  };

  const handleSave = async (formValues: FormValues) => {
    setSaving(true);
    try {
      const payload = {
        cidr: formValues.cidr.trim(),
        description: formValues.description?.trim() ?? '',
        enabled: formValues.enabled,
        allowedUserIds: formValues.allowedUserIds ?? [],
      };
      if (editing) {
        await forwardBlacklistApi.update(editing.id, payload);
      } else {
        await forwardBlacklistApi.create(payload);
      }
      message.success(editing ? '转发黑名单规则已更新' : '转发黑名单规则已新增');
      setModalOpen(false);
      refetch();
    } catch (err) {
      message.error(describeError(err, '保存失败'));
    } finally {
      setSaving(false);
    }
  };

  const handleToggleEnabled = async (rule: ForwardBlacklistRuleDto, nextEnabled: boolean) => {
    setTogglingId(rule.id);
    try {
      await forwardBlacklistApi.update(rule.id, { enabled: nextEnabled });
      message.success(nextEnabled ? '已启用该黑名单规则' : '已停用该黑名单规则');
      refetch();
    } catch (err) {
      message.error(describeError(err, '更新状态失败'));
    } finally {
      setTogglingId(null);
    }
  };

  const handleDelete = (rule: ForwardBlacklistRuleDto) => {
    modal.confirm({
      title: `删除黑名单规则「${formatTarget(rule.cidr)}」？`,
      content: '删除后该目标地址将不再受此黑名单规则拦截。',
      okText: '删除',
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          await forwardBlacklistApi.remove(rule.id);
          message.success('转发黑名单规则已删除');
          refetch();
        } catch (err) {
          message.error(describeError(err, '删除失败'));
        }
      },
    });
  };

  const columns: TableColumnsType<ForwardBlacklistRuleDto> = [
    {
      title: '目标 IP / 网段',
      dataIndex: 'cidr',
      width: 200,
      render: (cidr: string) => (
        <Space size={6}>
          <Text code>{formatTarget(cidr)}</Text>
          {cidr.endsWith('/32') && <Tag>单 IP</Tag>}
        </Space>
      ),
    },
    {
      title: '说明',
      dataIndex: 'description',
      ellipsis: true,
      render: (desc: string) => (desc ? desc : <Text type="secondary">-</Text>),
    },
    {
      title: '放行用户',
      dataIndex: 'allowedUsers',
      render: (users: BlacklistAllowedUserDto[]) =>
        users.length === 0 ? (
          <Text type="secondary">全部禁止</Text>
        ) : (
          <Space size={[4, 4]} wrap>
            {users.map((u) => (
              <Tag key={u.id} color={u.status === 'active' ? 'green' : 'default'}>
                {u.username}
                {u.status !== 'active' ? '（已禁用）' : ''}
              </Tag>
            ))}
          </Space>
        ),
    },
    {
      title: '状态',
      dataIndex: 'enabled',
      width: 100,
      render: (enabled: boolean, record) => (
        <Switch
          checked={enabled}
          loading={togglingId === record.id}
          checkedChildren="启用"
          unCheckedChildren="停用"
          onChange={(checked) => void handleToggleEnabled(record, checked)}
        />
      ),
    },
    {
      title: '更新时间',
      dataIndex: 'updatedAt',
      width: 180,
      render: (ms: number) => <DateTime value={ms} />,
    },
    {
      title: '操作',
      width: 120,
      render: (_, record) => (
        <Space size="small">
          <Button type="link" size="small" onClick={() => openEdit(record)}>
            编辑
          </Button>
          <Button type="link" size="small" danger onClick={() => handleDelete(record)}>
            删除
          </Button>
        </Space>
      ),
    },
  ];

  const filterFields: FilterField[] = [
    {
      kind: 'search',
      key: 'q',
      placeholder: '搜索目标 IP/CIDR、说明或放行用户',
      width: 280,
    },
    {
      kind: 'select',
      key: 'status',
      label: '规则状态',
      placeholder: '全部状态',
      width: 130,
      options: [
        { label: '已启用', value: 'enabled' },
        { label: '已停用', value: 'disabled' },
      ],
    },
    {
      kind: 'select',
      key: 'exemption',
      label: '放行策略',
      placeholder: '全部策略',
      width: 140,
      options: [
        { label: '有放行用户', value: 'yes' },
        { label: '全部禁止', value: 'no' },
      ],
    },
  ];

  return (
    <div>
      <PageHeader
        title="转发黑名单"
        description="按目标 IP 或网段拦截 VPN 转发流量，并可为指定用户单独放行"
        extra={
          <Button type="primary" icon={<PlusOutlined />} onClick={openCreate}>
            新增黑名单
          </Button>
        }
      />

      <Alert
        type="info"
        showIcon
        style={{ marginBottom: 16 }}
        message="生效说明"
        description="黑名单规则在服务端转发路径（nftables）立即生效，优先级高于路由放行规则。被列入放行名单的用户将豁免对应黑名单拦截；若已启用审批访问控制，放行用户仍需具备相应路由权限。"
      />

      <FilterBar filters={filters} fields={filterFields} />

      <ListCard
        title="转发黑名单列表"
        total={rows.length}
        onRefresh={() => void refetch()}
        refreshing={rulesQuery.isFetching}
        error={rulesQuery.error}
        errorTitle="加载转发黑名单失败"
      >
        <Table<ForwardBlacklistRuleDto>
          rowKey="id"
          loading={rulesQuery.isPending}
          dataSource={rows}
          columns={columns}
          scroll={{ x: 900 }}
          pagination={{
            current: filters.page,
            pageSize: filters.pageSize,
            total: rows.length,
            showSizeChanger: true,
            hideOnSinglePage: true,
            showTotal: (t) => `共 ${t} 条`,
            onChange: (p, size) => filters.setPage(p, size),
          }}
          locale={{
            emptyText: rulesQuery.isPending ? (
              ' '
            ) : filters.activeCount > 0 ? (
              <EmptyStateWithAction variant="search-empty" onAction={filters.reset} />
            ) : (
              <EmptyStateWithAction
                title="暂无转发黑名单规则"
                description="添加禁止转发的目标 IP 或网段，需要时可单独放行指定用户"
                action={
                  <Button type="primary" onClick={openCreate}>
                    新增黑名单
                  </Button>
                }
              />
            ),
          }}
        />
      </ListCard>

      <Modal
        title={editing ? '编辑转发黑名单' : '新增转发黑名单'}
        open={modalOpen}
        onCancel={() => setModalOpen(false)}
        onOk={() => form.submit()}
        confirmLoading={saving}
        destroyOnClose
      >
        <Form form={form} layout="vertical" onFinish={handleSave}>
          <Form.Item
            name="cidr"
            label="目标 IP 或网段"
            extra="支持单个 IPv4（如 10.1.2.3，自动存为 /32）或 IPv4 CIDR（如 10.1.2.0/24）；不允许 0.0.0.0/0"
            rules={[
              { required: true, message: '请输入目标 IP 或 CIDR' },
              {
                validator: (_, value: string) =>
                  !value || isValidBlacklistTarget(value)
                    ? Promise.resolve()
                    : Promise.reject(new Error('请输入合法 IPv4 地址或 CIDR（不允许 /0）')),
              },
            ]}
          >
            <Input placeholder="例如 10.1.2.3 或 10.1.2.0/24" />
          </Form.Item>

          <Form.Item name="description" label="说明" rules={[{ max: 200, message: '最多 200 字' }]}>
            <Input placeholder="例如：核心数据库，仅运维人员可访问" />
          </Form.Item>

          <Form.Item
            name="allowedUserIds"
            label="放行用户"
            extra="留空表示禁止所有用户访问该目标；选中的活跃用户将豁免此黑名单规则"
          >
            <Select
              mode="multiple"
              allowClear
              showSearch
              filterOption={false}
              onSearch={setUserSearch}
              loading={usersQuery.isFetching}
              placeholder="搜索用户名或邮箱以选择放行用户"
              options={userOptions}
            />
          </Form.Item>

          <Form.Item name="enabled" label="启用规则" valuePropName="checked">
            <Switch checkedChildren="启用" unCheckedChildren="停用" />
          </Form.Item>
        </Form>
      </Modal>
    </div>
  );
}
