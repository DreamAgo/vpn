/**
 * 网段组管理页。
 *
 * 集中维护"命名网段"(名称 + CIDR);在用户组路由 / 服务端 LAN / 节点路由等处可直接下拉选择。
 */
import { useEffect, useMemo, useState } from 'react';
import { Button, Space, App, Typography, Table, Modal, Form, Input, Tag } from 'antd';
import type { TableColumnsType } from 'antd';
import { PlusOutlined } from '@ant-design/icons';
import { useQuery } from '@tanstack/react-query';

import { subnetsApi } from '@/services/subnets';
import { ApiError } from '@/services/http';
import { ErrorCodes } from '@/types/api';
import type { SubnetDto } from '@/types/api';
import { cidrMatches, isValidCidr, parseCidrText } from '@/utils/cidr';
import { EmptyStateWithAction } from '@/components/EmptyStateWithAction';
import { PageHeader } from '@/components/PageHeader';
import { FilterBar, type FilterField } from '@/components/list/FilterBar';
import { ListCard } from '@/components/list/ListCard';
import { RouteTags } from '@/components/list/RouteTags';
import { DateTime } from '@/components/list/cells';
import { useClampPage, useUrlFilters } from '@/hooks/useUrlFilters';

const { Text } = Typography;

const cidrsOf = (s: SubnetDto) => s.cidrs ?? parseCidrText(s.cidr);

function describeError(err: unknown, fallback: string): string {
  if (err instanceof ApiError) {
    if (err.code === ErrorCodes.DuplicateResource) return '网段组名称已存在';
    if (err.code === ErrorCodes.NoAccess || err.code === ErrorCodes.RequireAdmin)
      return '无权限执行该操作';
    return err.message || fallback;
  }
  return fallback;
}

interface FormValues {
  name: string;
  cidr: string;
}

export function SubnetsPage() {
  const { message, modal } = App.useApp();
  const filters = useUrlFilters(20);
  const { values } = filters;
  const [editing, setEditing] = useState<SubnetDto | null>(null);
  const [modalOpen, setModalOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [form] = Form.useForm<FormValues>();

  const subnetsQuery = useQuery({
    queryKey: ['subnets'],
    queryFn: subnetsApi.listSubnets,
  });
  const { refetch } = subnetsQuery;

  const rows = useMemo(() => {
    const q = values.q?.trim().toLowerCase() ?? '';
    return (subnetsQuery.data ?? []).filter((s) => {
      if (q && !s.name.toLowerCase().includes(q) && !cidrsOf(s).some((c) => cidrMatches(q, c))) return false;
      if (values.usage === 'used' && s.usageCount === 0) return false;
      if (values.usage === 'unused' && s.usageCount > 0) return false;
      return true;
    });
  }, [subnetsQuery.data, values]);
  useClampPage(filters, subnetsQuery.isPending ? undefined : rows.length);

  useEffect(() => {
    if (modalOpen) {
      form.setFieldsValue({ name: editing?.name ?? '', cidr: editing ? (editing.cidrs ?? parseCidrText(editing.cidr)).join('\n') : '' });
    }
  }, [modalOpen, editing, form]);

  const openCreate = () => {
    setEditing(null);
    setModalOpen(true);
  };
  const openEdit = (s: SubnetDto) => {
    setEditing(s);
    setModalOpen(true);
  };

  const handleSave = async (values: FormValues) => {
    setSaving(true);
    try {
      const name = values.name.trim();
      const cidrs = parseCidrText(values.cidr);
      if (editing) {
        await subnetsApi.updateSubnet(editing.id, { name, cidrs });
      } else {
        await subnetsApi.createSubnet({ name, cidrs });
      }
      message.success(editing ? '网段组已更新' : '网段组已新增');
      setModalOpen(false);
      refetch();
    } catch (err) {
      message.error(describeError(err, '保存失败'));
    } finally {
      setSaving(false);
    }
  };

  const confirmDelete = (s: SubnetDto) => modal.confirm({
    title: `删除网段组「${s.name}」？`,
    content: s.usageCount > 0
      ? `该网段已被 ${s.usageCount} 处引用（用户组/节点/服务端路由）。删除仅从可选目录移除，已保存的网段值不受影响。`
      : '删除后不影响已保存到各处的网段值，仅从可选目录移除。',
    okText: '删除',
    okButtonProps: { danger: true },
    onOk: async () => {
      try {
        await subnetsApi.deleteSubnet(s.id);
        message.success('已删除网段组');
        refetch();
      } catch (err) {
        message.error(describeError(err, '删除失败'));
      }
    },
  });

  const q = values.q?.trim() ?? '';
  const fields: FilterField[] = [
    { kind: 'search', key: 'q', placeholder: '搜索名称 / 网段，输入 IP 可反查所在网段组' },
    { kind: 'select', key: 'usage', label: '使用情况', options: [{ value: 'used', label: '已被引用' }, { value: 'unused', label: '未使用' }] },
  ];

  const columns: TableColumnsType<SubnetDto> = [
    {
      title: '名称',
      dataIndex: 'name',
      width: 200,
      sorter: (a, b) => a.name.localeCompare(b.name, 'zh-CN'),
      render: (n: string, record) => <a className="cell-identity-name" onClick={() => openEdit(record)}>{n}</a>,
    },
    {
      title: '网段（CIDR）',
      key: 'cidr',
      render: (_, record) => <RouteTags routes={cidrsOf(record)} max={6} highlight={q ? (c) => cidrMatches(q, c) : undefined} />,
    },
    {
      title: '网段数',
      key: 'count',
      width: 90,
      sorter: (a, b) => cidrsOf(a).length - cidrsOf(b).length,
      render: (_, record) => <span className="cell-mono">{cidrsOf(record).length}</span>,
    },
    {
      title: '路由引用',
      dataIndex: 'usageCount',
      width: 100,
      sorter: (a, b) => a.usageCount - b.usageCount,
      render: (n: number) => n > 0 ? <Tag color="gold" bordered={false}>{n} 处</Tag> : <Text type="secondary">未使用</Text>,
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
        title="网段组"
        description="集中维护命名网段，每组可含多个 CIDR，供用户组 / 服务端 / 节点路由一次选择"
        extra={<Button type="primary" icon={<PlusOutlined />} onClick={openCreate}>新增网段组</Button>}
      />
      <FilterBar filters={filters} fields={fields} />
      <ListCard
        title="网段组列表"
        total={rows.length}
        onRefresh={() => void refetch()}
        refreshing={subnetsQuery.isFetching}
        error={subnetsQuery.error}
        errorTitle="加载网段组失败"
      >
        <Table<SubnetDto>
          rowKey="id"
          columns={columns}
          dataSource={rows}
          loading={subnetsQuery.isPending}
          scroll={{ x: 900 }}
          pagination={{
            current: filters.page,
            pageSize: filters.pageSize,
            showSizeChanger: true,
            hideOnSinglePage: true,
            onChange: (p, size) => filters.setPage(p, size),
          }}
          locale={{
            emptyText: subnetsQuery.isPending ? ' ' : filters.activeCount > 0
              ? <EmptyStateWithAction variant="search-empty" onAction={filters.reset} />
              : <EmptyStateWithAction title="还没有网段组" description="把常用 CIDR 命名保存，配置路由时直接选择" action={<Button type="primary" onClick={openCreate}>新增网段组</Button>} />,
          }}
        />
      </ListCard>

      <Modal
        open={modalOpen}
        title={editing ? '编辑网段组' : '新增网段组'}
        onCancel={() => !saving && setModalOpen(false)}
        onOk={() => form.submit()}
        confirmLoading={saving}
        okText="保存"
        cancelText="取消"
        destroyOnClose
      >
        <Form<FormValues> form={form} layout="vertical" preserve={false} onFinish={handleSave}>
          <Form.Item
            name="name"
            label="名称"
            rules={[
              { required: true, message: '请输入名称' },
              { whitespace: true, message: '名称不能为空白' },
            ]}
          >
            <Input placeholder="如：办公网 / Docker 网络 / 数据中心" maxLength={64} />
          </Form.Item>
          <Form.Item
            name="cidr"
            label="网段（CIDR）"
            rules={[
              { required: true, message: '请输入 CIDR' },
              {
                validator: (_r, v: string) =>
                  !v || (parseCidrText(v).length > 0 && parseCidrText(v).every(isValidCidr))
                    ? Promise.resolve()
                    : Promise.reject(new Error(`请每行输入一个合法 CIDR：${parseCidrText(v).filter((c) => !isValidCidr(c)).join('、') || '不能为空'}`)),
              },
            ]}
            extra="每行一个 CIDR，也支持空格或逗号分隔；保存时归一化并去重。编辑此组不会自动修改已保存的路由。"
          >
            <Input.TextArea autoSize={{ minRows: 7, maxRows: 14 }} placeholder={'135.10.0.0/16\n10.196.184.0/24\n10.196.163.126/32'} />
          </Form.Item>
        </Form>
      </Modal>
    </div>
  );
}
