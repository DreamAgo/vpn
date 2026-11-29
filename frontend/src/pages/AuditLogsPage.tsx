import { useMemo, useState } from 'react';
import { Alert, App, Button, Descriptions, Space, Table, Tag, Typography } from 'antd';
import type { TableColumnsType } from 'antd';
import { DownloadOutlined } from '@ant-design/icons';
import { keepPreviousData, useQuery } from '@tanstack/react-query';
import dayjs from 'dayjs';
import { PageHeader } from '@/components/PageHeader';
import { EmptyStateWithAction } from '@/components/EmptyStateWithAction';
import { FilterBar, type FilterField } from '@/components/list/FilterBar';
import { ListCard } from '@/components/list/ListCard';
import { numParam, useClampPage, useUrlFilters } from '@/hooks/useUrlFilters';
import { auditApi, auditActionLabels as labels } from '@/services/audit';
import type { AuditLogDto, AuditLogQuery } from '@/types/api';


function metadata(record: AuditLogDto): Record<string, unknown> {
  try { const value = JSON.parse(record.metadata ?? '{}'); return value && typeof value === 'object' && !Array.isArray(value) ? value : {}; }
  catch { return {}; }
}
function outcome(record: AuditLogDto): string {
  const data = metadata(record);
  if (data.outcome === 'committed') return '已提交';
  if (data.outcome === 'failed' || (record.statusCode ?? 0) >= 400 || record.action.endsWith('_failed')) return '失败';
  if (data.outcome === 'success' || (record.statusCode != null && record.statusCode >= 200 && record.statusCode < 400) || record.action.endsWith('_success')) return '成功';
  return '历史记录未提供';
}
const display = (value: unknown) => value === undefined ? '—' : JSON.stringify(value);
function Details({ record }: { record: AuditLogDto }) {
  const data = metadata(record);
  const changes = data.changes && typeof data.changes === 'object' && !Array.isArray(data.changes)
    ? Object.entries(data.changes).map(([field, value]) => ({field, ...(value && typeof value === 'object' ? value : {})})) as {field:string;before?:unknown;after?:unknown;changed?:boolean}[] : [];
  return <Space direction="vertical" style={{width:'100%'}}>
    <Descriptions size="small" column={2} items={[
      {key:'actor',label:'操作者 ID',children:record.userId ?? '未提供'},
      {key:'ip',label:'来源 IP',children:record.ipAddr ?? '未提供'},
      {key:'request',label:'请求 ID',children:String(data.request_id ?? '历史记录未提供')},
      {key:'count',label:'发生次数',children:String(data.occurrences ?? 1)},
      {key:'first',label:'首次发生',children:dayjs(Number(data.first_seen_at ?? record.createdAt)).format('YYYY-MM-DD HH:mm:ss')},
      {key:'last',label:'最近发生',children:dayjs(Number(data.last_seen_at ?? record.createdAt)).format('YYYY-MM-DD HH:mm:ss')},
      {key:'status',label:'HTTP 状态',children:record.statusCode ?? '未提供'},
      {key:'agent',label:'客户端',children:record.userAgent ?? '未提供'},
      {key:'reason',label:'结果说明',children:String(data.reason ?? data.reason_code ?? (data.outcome === 'committed' ? '数据库变更已提交；运行时应用失败会另记失败记录' : '—'))},
    ]}/>
    {changes.length > 0 ? <Table size="small" pagination={false} rowKey="field" dataSource={changes} columns={[
      {title:'变更字段',dataIndex:'field'},
      {title:'变更前',render:(_,r)=>r.changed ? '敏感值不记录' : display(r.before)},
      {title:'变更后',render:(_,r)=>r.changed ? '已变更' : display(r.after)},
    ]}/> : <Space direction="vertical"><Typography.Text type="secondary">此记录未提供字段差异。</Typography.Text>
      {record.action === 'grant.expiry.update' && data.before !== undefined && <pre>{JSON.stringify({before:data.before,expires_at:data.expires_at},null,2)}</pre>}</Space>}
  </Space>;
}
// Export only an explicit safe column set; raw metadata and HTTP headers are never exported.
function csvCell(value: unknown): string {
  let text = String(value ?? '');
  if (/^[\s]*[=+@-]/.test(text)) text = `'${text}`;
  return `"${text.replaceAll('"','""')}"`;
}

const CATEGORY_OPTIONS = [
  ['login', '登录'], ['user', '用户'], ['group', '用户组'], ['peer', '节点'], ['network', '网络/DNS'],
  ['subnet', '网段组'], ['api_key', 'API 密钥'], ['backup', '备份'], ['notification', '通知'],
  ['integration', '集成'], ['cluster', '集群'], ['system', '系统'],
].map(([value, label]) => ({ value, label }));

const DAY = 86_400_000;

export function AuditLogsPage() {
  const { message } = App.useApp();
  const filters = useUrlFilters(20);
  const { values, page, pageSize } = filters;
  const [exporting, setExporting] = useState(false);

  const query: AuditLogQuery = useMemo(() => ({
    from: numParam(values.from), to: numParam(values.to),
    keyword: values.q, action: values.action, username: values.username,
    userId: values.userId, resource: values.resource, ip: values.ip,
    outcome: values.outcome, category: values.category,
  }), [values]);

  const list = useQuery({
    queryKey: ['audit-logs', query, page, pageSize],
    queryFn: () => auditApi.listAuditLogs({ ...query, page, pageSize }),
    placeholderData: keepPreviousData,
  });
  useClampPage(filters, list.data?.total);
  const health = useQuery({ queryKey: ['audit-health'], queryFn: auditApi.health, refetchInterval: 60_000 });
  const healthWarning = health.isError
    ? '无法读取审计健康状态'
    : health.data && (health.data.failedWrites || health.data.failedTransactionWrites || health.data.droppedEvents)
      ? `本次运行：审计写入失败 ${health.data.failedWrites} 次，业务回滚 ${health.data.failedTransactionWrites} 次，过载丢弃 ${health.data.droppedEvents} 条，请检查服务端日志。`
      : undefined;

  const fields: FilterField[] = [
    { kind: 'search', key: 'q', placeholder: '搜索操作者 / 动作 / 目标 / IP', width: 260 },
    { kind: 'dateRange', from: 'from', to: 'to', label: '时间', showTime: true, placeholder: ['默认最近 7 天', '现在'] },
    { kind: 'select', key: 'category', label: '类别', options: CATEGORY_OPTIONS },
    { kind: 'select', key: 'outcome', label: '结果', options: [{ value: 'success', label: '成功 / 已提交' }, { value: 'failed', label: '失败' }] },
    {
      kind: 'select', key: 'action', label: '操作', showSearch: true, width: 220, advanced: true,
      options: Object.entries(labels).map(([value, label]) => ({ value, label })),
    },
    { kind: 'text', key: 'username', label: '操作者', placeholder: '用户名 / 密钥名称', advanced: true },
    { kind: 'text', key: 'userId', label: '操作者 ID', advanced: true },
    { kind: 'text', key: 'resource', label: '目标', placeholder: 'ID / 路径', advanced: true },
    { kind: 'text', key: 'ip', label: '来源 IP', placeholder: '支持部分匹配', advanced: true },
  ];

  const columns: TableColumnsType<AuditLogDto> = [
    { title: '时间', dataIndex: 'createdAt', width: 170, render: (_, r) => <span className="cell-time cell-mono">{dayjs(r.createdAt).format('YYYY-MM-DD HH:mm:ss')}</span> },
    {
      title: '操作者', dataIndex: 'username', width: 160,
      render: (_, r) => r.username || r.userId
        ? <a onClick={() => filters.set(r.userId ? { userId: r.userId } : { username: r.username ?? undefined })}>{r.username ?? r.userId}</a>
        : <Typography.Text type="secondary">未识别</Typography.Text>,
    },
    {
      title: '操作', dataIndex: 'action', width: 170,
      render: (_, r) => <a title={r.action} onClick={() => filters.set({ action: r.action })}>{labels[r.action] ?? r.action}</a>,
    },
    { title: '目标', dataIndex: 'resource', ellipsis: true, render: (_, r) => <span className="cell-mono">{r.resource}</span> },
    {
      title: '来源 IP', dataIndex: 'ipAddr', width: 150,
      render: (_, r) => r.ipAddr ? <a className="cell-mono" onClick={() => filters.set({ ip: r.ipAddr ?? undefined })}>{r.ipAddr}</a> : <Typography.Text type="secondary">—</Typography.Text>,
    },
    { title: '次数', width: 70, render: (_, r) => <span className="cell-mono">{String(metadata(r).occurrences ?? 1)}</span> },
    { title: '结果', width: 110, render: (_, r) => <Tag bordered={false} color={outcome(r) === '失败' ? 'error' : outcome(r) === '历史记录未提供' ? 'default' : 'success'}>{outcome(r)}</Tag> },
  ];

  const exportLogs = async () => {
    setExporting(true);
    try {
      const rows: AuditLogDto[] = [];
      const now = Date.now();
      const to = Math.min(query.to ?? now, now);
      const frozen = { ...query, from: query.from ?? to - 7 * DAY, to };
      for (let p = 1; p <= 100; p++) {
        const data = await auditApi.listAuditLogs({ ...frozen, page: p, pageSize: 100 });
        if (data.total > 10000) throw new Error('结果超过 10000 条，请缩小筛选范围后导出');
        rows.push(...data.items);
        if (rows.length >= data.total || !data.items.length) break;
      }
      const lines = [['时间', '操作者', '操作者ID', '操作', '目标', '来源IP', '结果', '次数', '首次发生', '最近发生', 'HTTP状态', '请求ID'], ...rows.map((r) => [
        dayjs(r.createdAt).format('YYYY-MM-DD HH:mm:ss'), r.username, r.userId, labels[r.action] ?? r.action, r.resource, r.ipAddr, outcome(r), metadata(r).occurrences ?? 1,
        dayjs(Number(metadata(r).first_seen_at ?? r.createdAt)).format('YYYY-MM-DD HH:mm:ss'),
        dayjs(Number(metadata(r).last_seen_at ?? r.createdAt)).format('YYYY-MM-DD HH:mm:ss'), r.statusCode, metadata(r).request_id,
      ])];
      const url = URL.createObjectURL(new Blob(['\uFEFF' + lines.map((row) => row.map(csvCell).join(',')).join('\r\n')], { type: 'text/csv;charset=utf-8' }));
      const link = document.createElement('a'); link.href = url; link.download = 'audit-logs.csv'; link.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      message.success(`已导出 ${rows.length} 条记录`);
    } catch (error) { message.error(error instanceof Error ? error.message : '导出失败'); }
    finally { setExporting(false); }
  };

  return (
    <div>
      <PageHeader
        title="审计日志"
        description="记录登录、配置变更与管理操作；点击表格中的操作者、操作或 IP 可快速筛选"
        extra={<Button icon={<DownloadOutlined />} loading={exporting} onClick={exportLogs}>导出筛选结果（脱敏 CSV）</Button>}
      />
      {healthWarning && <Alert type="warning" showIcon message={healthWarning} style={{ marginBottom: 12 }} />}
      <FilterBar filters={filters} fields={fields} />
      <ListCard
        title="日志记录"
        total={list.data?.total}
        onRefresh={() => void list.refetch()}
        refreshing={list.isFetching}
        error={list.error}
        errorTitle="加载审计日志失败"
      >
        <Table<AuditLogDto>
          rowKey="id"
          size="middle"
          columns={columns}
          dataSource={list.data?.items ?? []}
          loading={list.isPending || (list.isFetching && list.isPlaceholderData)}
          scroll={{ x: 1100 }}
          expandable={{ expandedRowRender: (r) => <Details record={r} /> }}
          pagination={{
            current: page,
            pageSize,
            total: list.data?.total ?? 0,
            showSizeChanger: true,
            pageSizeOptions: [20, 50, 100],
            showTotal: (total, range) => `${range[0]}-${range[1]} / 共 ${total} 条`,
            onChange: (p, size) => filters.setPage(p, size),
          }}
          locale={{
            emptyText: list.isPending ? ' ' : (
              <EmptyStateWithAction
                variant="search-empty"
                title={filters.activeCount > 0 ? '没有符合条件的日志' : '最近 7 天没有日志'}
                description="可调整时间范围或筛选条件"
                onAction={filters.activeCount > 0 ? filters.reset : undefined}
              />
            ),
          }}
        />
      </ListCard>
    </div>
  );
}
