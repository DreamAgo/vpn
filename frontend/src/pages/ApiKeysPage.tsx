import { useMemo, useState } from 'react';
import {
  Alert,
  App,
  Button,
  Form,
  Input,
  Modal,
  Space,
  Table,
  Tag,
  Typography,
  type TableColumnsType,
} from 'antd';
import { KeyOutlined, PlusOutlined, StopOutlined } from '@ant-design/icons';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import dayjs from 'dayjs';

import { apiKeysApi } from '@/services/apiKeys';
import { PageHeader } from '@/components/PageHeader';
import { FilterBar, type FilterField } from '@/components/list/FilterBar';
import { ListCard } from '@/components/list/ListCard';
import { RelativeTime } from '@/components/list/cells';
import { useClampPage, useUrlFilters } from '@/hooks/useUrlFilters';
import { useNow } from '@/hooks/useNow';
import type { ApiKeyDto, CreateApiKeyResponse } from '@/types/api';

const { Text, Paragraph } = Typography;

const DEFAULT_SCOPE = 'admin:*';


export function ApiKeysPage() {
  const { message, modal } = App.useApp();
  const queryClient = useQueryClient();
  const [createOpen, setCreateOpen] = useState(false);
  const [created, setCreated] = useState<CreateApiKeyResponse | null>(null);
  const [form] = Form.useForm<{ name: string; scopes: string }>();

  const filters = useUrlFilters(20);
  const { values } = filters;
  const now = useNow(60_000);
  const keysQuery = useQuery({
    queryKey: ['api-keys'],
    queryFn: () => apiKeysApi.listApiKeys(),
  });
  const rows = useMemo(() => {
    const q = values.q?.trim().toLowerCase() ?? '';
    return (keysQuery.data ?? []).filter((k) => {
      if (q && ![k.name, k.id, k.createdBy, ...k.scopes].some((v) => v?.toLowerCase().includes(q))) return false;
      if (values.status && k.status !== values.status) return false;
      if (values.usage === 'never' && k.lastUsedAt) return false;
      if (values.usage === 'recent' && (!k.lastUsedAt || now - k.lastUsedAt > 7 * 86_400_000)) return false;
      if (values.usage === 'stale' && (!k.lastUsedAt || now - k.lastUsedAt <= 30 * 86_400_000)) return false;
      return true;
    });
  }, [keysQuery.data, values, now]);
  useClampPage(filters, keysQuery.isPending ? undefined : rows.length);
  const fields: FilterField[] = [
    { kind: 'search', key: 'q', placeholder: '搜索名称 / ID / 权限范围' },
    { kind: 'select', key: 'status', label: '状态', options: [{ value: 'active', label: '启用' }, { value: 'revoked', label: '已吊销' }] },
    { kind: 'select', key: 'usage', label: '使用情况', options: [{ value: 'recent', label: '近 7 天用过' }, { value: 'stale', label: '超过 30 天未用' }, { value: 'never', label: '从未使用' }] },
  ];

  const createMutation = useMutation({
    mutationFn: apiKeysApi.createApiKey,
    onSuccess: (resp) => {
      setCreated(resp);
      setCreateOpen(false);
      form.resetFields();
      queryClient.invalidateQueries({ queryKey: ['api-keys'] });
    },
    onError: (err) => {
      message.error(err instanceof Error ? err.message : '创建 API Key 失败');
    },
  });

  const revokeMutation = useMutation({
    mutationFn: apiKeysApi.revokeApiKey,
    onSuccess: () => {
      message.success('API Key 已吊销');
      queryClient.invalidateQueries({ queryKey: ['api-keys'] });
    },
    onError: (err) => {
      message.error(err instanceof Error ? err.message : '吊销 API Key 失败');
    },
  });

  const columns = useMemo<TableColumnsType<ApiKeyDto>>(
    () => [
      {
        title: '名称',
        dataIndex: 'name',
        render: (_, record) => (
          <Space direction="vertical" size={2}>
            <Text strong>{record.name}</Text>
            <Text type="secondary" style={{ fontSize: 12 }}>
              {record.id}
            </Text>
          </Space>
        ),
      },
      {
        title: '权限范围',
        dataIndex: 'scopes',
        render: (_, record) => (
          <Space size={[4, 4]} wrap>
            {record.scopes.map((scope) => (
              <Tag key={scope} color={scope === DEFAULT_SCOPE ? 'blue' : 'default'}>
                {scope}
              </Tag>
            ))}
          </Space>
        ),
      },
      {
        title: '状态',
        dataIndex: 'status',
        width: 110,
        render: (_, record) =>
          record.status === 'active' ? <Tag color="success">启用</Tag> : <Tag>已吊销</Tag>,
      },
      {
        title: '最近使用',
        dataIndex: 'lastUsedAt',
        width: 150,
        sorter: (a, b) => (a.lastUsedAt ?? 0) - (b.lastUsedAt ?? 0),
        render: (_, record) => <RelativeTime value={record.lastUsedAt} empty="从未" />,
      },
      {
        title: '创建时间',
        dataIndex: 'createdAt',
        width: 150,
        sorter: (a, b) => a.createdAt - b.createdAt,
        render: (_, record) => (
          <span title={dayjs(record.createdAt).format('YYYY-MM-DD HH:mm:ss')}>
            {dayjs(record.createdAt).format('YYYY-MM-DD')}
          </span>
        ),
      },
      {
        title: '操作',
        key: 'actions',
        width: 110,
        render: (_, record) => (
          <Button
            danger
            type="link"
            size="small"
            icon={<StopOutlined />}
            disabled={record.status !== 'active'}
            loading={revokeMutation.isPending && revokeMutation.variables === record.id}
            onClick={() => {
              modal.confirm({
                title: '吊销 API Key',
                content: `确定吊销「${record.name}」吗？吊销后使用该 Key 的外部系统会立即失效。`,
                okText: '吊销',
                okButtonProps: { danger: true },
                cancelText: '取消',
                onOk: () => revokeMutation.mutateAsync(record.id),
              });
            }}
          >
            吊销
          </Button>
        ),
      },
    ],
    [modal, revokeMutation]
  );

  const submitCreate = async () => {
    const values = await form.validateFields();
    const scopes = values.scopes
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
    createMutation.mutate({ name: values.name, scopes });
  };

  return (
    <div>
      <PageHeader
        title="API Key"
        description="供第三方系统调用开放 API 的服务账号密钥"
        extra={<Button type="primary" icon={<PlusOutlined />} onClick={() => setCreateOpen(true)}>创建 API Key</Button>}
      />
      <Alert
        type="info"
        showIcon
        style={{ marginBottom: 16 }}
        message="API Key 创建后只显示一次"
        description="请保存在外部系统密钥管理中，不要写入前端代码或公开仓库。不再使用的 Key 请及时吊销。"
      />
      <FilterBar filters={filters} fields={fields} />
      <ListCard
        title="API Key 列表"
        total={rows.length}
        onRefresh={() => void keysQuery.refetch()}
        refreshing={keysQuery.isFetching}
        error={keysQuery.error}
        errorTitle="加载 API Key 失败"
      >
        <Table<ApiKeyDto>
          scroll={{ x: 820 }}
          rowKey="id"
          loading={keysQuery.isPending}
          columns={columns}
          dataSource={rows}
          pagination={{
            current: filters.page,
            pageSize: filters.pageSize,
            hideOnSinglePage: true,
            showSizeChanger: true,
            onChange: (p, size) => filters.setPage(p, size),
          }}
        />
      </ListCard>

      <Modal
        title="创建 API Key"
        open={createOpen}
        onCancel={() => setCreateOpen(false)}
        onOk={submitCreate}
        okText="创建"
        confirmLoading={createMutation.isPending}
      >
        <Form
          form={form}
          layout="vertical"
          initialValues={{ scopes: DEFAULT_SCOPE }}
          style={{ marginTop: 12 }}
        >
          <Form.Item
            name="name"
            label="名称"
            rules={[{ required: true, message: '请输入名称' }]}
          >
            <Input prefix={<KeyOutlined />} placeholder="例如：billing-system" />
          </Form.Item>
          <Form.Item
            name="scopes"
            label="权限范围"
            tooltip="多个 scope 用英文逗号分隔。当前后端默认按服务账号管理员处理，scope 会先存储下来。"
          >
            <Input placeholder="admin:*" />
          </Form.Item>
        </Form>
      </Modal>

      <Modal
        title="API Key 已创建"
        open={created !== null}
        onCancel={() => setCreated(null)}
        footer={[
          <Button key="done" type="primary" onClick={() => setCreated(null)}>
            我已保存
          </Button>,
        ]}
      >
        <Alert
          type="warning"
          showIcon
          message="请立即保存密钥"
          description="关闭窗口后无法再次查看明文 API Key，只能吊销后重新创建。"
          style={{ marginBottom: 16 }}
        />
        <Paragraph copyable={{ text: created?.key ?? '' }}>
          <Text code style={{ wordBreak: 'break-all', whiteSpace: 'normal' }}>
            {created?.key}
          </Text>
        </Paragraph>
      </Modal>
    </div>
  );
}
