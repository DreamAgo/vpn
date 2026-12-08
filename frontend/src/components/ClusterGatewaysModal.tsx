import { useState } from 'react';
import {
  Alert, App, Button, InputNumber, Modal, Popconfirm, Space, Switch, Table, Tag, Tooltip, Typography,
} from 'antd';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';

import {
  clusterApi, clusterElectionQueryKey, clusterGatewaysQueryKey,
  type ClusterElection, type ClusterGateway, type ElectionReason, type ElectionSettings,
} from '@/services/cluster';
import { ApiError } from '@/services/http';

const { Text } = Typography;

interface Props {
  gateways: ClusterGateway[];
  onClose: () => void;
}

const REASONS: Record<ElectionReason, string> = {
  leader_down: '主网关故障，自动切换',
  failback: '原主网关恢复，自动回切',
  manual: '管理员手动切换',
};

function settingsOf(election: ClusterElection): ElectionSettings {
  return {
    enabled: election.enabled,
    failback: election.failback,
    udpProbe: election.udpProbe,
    priorities: election.nodes.map((node) => ({ gatewayId: node.id, priority: node.priority })),
  };
}

const seconds = (ms: number) => `${Math.round(ms / 1000)} 秒`;

export function ClusterGatewaysModal({ gateways, onClose }: Props) {
  const { message } = App.useApp();
  const queryClient = useQueryClient();
  const election = useQuery({
    queryKey: clusterElectionQueryKey,
    queryFn: clusterApi.getElection,
    refetchInterval: 5000,
  });
  const [draft, setDraft] = useState<ElectionSettings | null>(null);

  const refresh = async () => {
    await queryClient.invalidateQueries({ queryKey: clusterGatewaysQueryKey });
    await queryClient.invalidateQueries({ queryKey: clusterElectionQueryKey });
    await queryClient.invalidateQueries({ queryKey: ['cluster-device'] });
  };
  const fail = (fallback: string) => (err: unknown) =>
    message.error(err instanceof ApiError ? err.message : fallback);

  const setDefault = useMutation({
    mutationFn: clusterApi.setDefaultGateway,
    onSuccess: async () => {
      await refresh();
      message.success('默认网关已更新');
    },
    onError: fail('更新默认网关失败'),
  });
  const saveElection = useMutation({
    mutationFn: clusterApi.updateElection,
    onSuccess: async (data) => {
      queryClient.setQueryData(clusterElectionQueryKey, data);
      setDraft(null);
      await refresh();
      message.success('主节点选举设置已保存');
    },
    onError: fail('保存主节点选举设置失败'),
  });
  const resume = useMutation({
    mutationFn: clusterApi.resumeElection,
    onSuccess: async (data) => {
      queryClient.setQueryData(clusterElectionQueryKey, data);
      await refresh();
      message.success('已恢复按优先级自动选举');
    },
    onError: fail('恢复自动选举失败'),
  });

  const pending = setDefault.isPending || saveElection.isPending || resume.isPending;
  const close = () => {
    if (!pending) onClose();
  };

  const state = election.data;
  const settings = draft ?? (state ? settingsOf(state) : null);
  const edit = (patch: Partial<ElectionSettings>) => {
    if (settings) setDraft({ ...settings, ...patch });
  };
  const priorityOf = (id: string) =>
    settings?.priorities.find((item) => item.gatewayId === id)?.priority ?? 100;
  const setPriority = (id: string, priority: number) => edit({
    priorities: (settings?.priorities ?? []).map((item) =>
      item.gatewayId === id ? { ...item, priority } : item),
  });
  const node = (id: string) => state?.nodes.find((item) => item.id === id);
  const nameOf = (id: string) => gateways.find((gateway) => gateway.id === id)?.name ?? id;

  return (
    <Modal
      open
      title="集群网关"
      width={860}
      onCancel={close}
      maskClosable={false}
      footer={<Button disabled={pending} onClick={close}>关闭</Button>}
    >
      {election.isError && <Alert type="error" showIcon message="读取主节点选举状态失败" style={{ marginBottom: 12 }} />}
      {state && settings && (
        <Space direction="vertical" size={8} style={{ width: '100%', marginBottom: 12 }}>
          <Space size={16} wrap>
            <Space size={6}>
              <Switch checked={settings.enabled} onChange={(enabled) => edit({ enabled })} disabled={pending} />
              <span>主节点自动选举</span>
            </Space>
            <Tooltip title="原主网关恢复并稳定后，自动切回优先级更高的网关">
              <Space size={6}>
                <Switch checked={settings.failback} onChange={(failback) => edit({ failback })} disabled={pending || !settings.enabled} />
                <span>恢复后回切</span>
              </Space>
            </Tooltip>
            <Tooltip title="控制器同时探测各网关的公网 UDP 探测端口，不通即判定故障">
              <Space size={6}>
                <Switch checked={settings.udpProbe} onChange={(udpProbe) => edit({ udpProbe })} disabled={pending || !settings.enabled} />
                <span>UDP 探测</span>
              </Space>
            </Tooltip>
            {draft && (
              <Space size={8}>
                <Button type="primary" size="small" loading={saveElection.isPending} onClick={() => saveElection.mutate(draft)}>
                  保存设置
                </Button>
                <Button size="small" disabled={pending} onClick={() => setDraft(null)}>撤销</Button>
              </Space>
            )}
          </Space>
          <Text type="secondary">
            当前主节点：<Text strong>{nameOf(state.leaderId)}</Text>
            {state.manualLeaderId && <Tag color="orange" style={{ marginLeft: 8 }}>手动指定</Tag>}
            {state.enabled && !state.deciding && <Tag style={{ marginLeft: 8 }}>启动保护期</Tag>}
            {state.lastEvent && (
              <span style={{ marginLeft: 8 }}>
                最近切换：{new Date(state.lastEvent.at).toLocaleString()}，
                {nameOf(state.lastEvent.from)} → {nameOf(state.lastEvent.to)}（{REASONS[state.lastEvent.reason]}）
              </span>
            )}
          </Text>
          {state.manualLeaderId && (
            <Alert
              type="info"
              showIcon
              message="已手动指定主节点，在它故障前不会按优先级回切。"
              action={(
                <Button size="small" loading={resume.isPending} disabled={pending} onClick={() => resume.mutate()}>
                  恢复自动选举
                </Button>
              )}
            />
          )}
          {settings.enabled && (
            <Text type="secondary" style={{ fontSize: 12 }}>
              每 {seconds(state.timing.checkIntervalMs)}检测一次；连续 {state.timing.downAfterChecks} 次失败判定故障并切换到健康网关中优先级最高者（同优先级按 ID）；
              恢复需连续 {state.timing.upAfterChecks} 次成功；回切要求原主稳定 {seconds(state.timing.failbackStableMs)}且新主已保持 {seconds(state.timing.minHoldMs)}。
              优先级 0 表示不参与自动选举。
            </Text>
          )}
        </Space>
      )}
      <Table<ClusterGateway>
        rowKey="id"
        size="small"
        dataSource={gateways}
        pagination={gateways.length > 8 ? { pageSize: 8, showSizeChanger: false } : false}
        scroll={{ x: 760 }}
        locale={{ emptyText: '暂无集群网关' }}
        columns={[
          {
            title: '网关',
            dataIndex: 'name',
            render: (_, gateway) => (
              <Space size={6} wrap>
                <span>{gateway.name}</span>
                {gateway.isDefault && <Tag color="blue">{state?.enabled ? '主节点' : '默认'}</Tag>}
              </Space>
            ),
          },
          {
            title: '优先级',
            width: 110,
            render: (_, gateway) => (
              <InputNumber
                size="small"
                min={0}
                max={1000}
                precision={0}
                value={priorityOf(gateway.id)}
                disabled={!settings || pending}
                onChange={(value) => setPriority(gateway.id, value ?? 0)}
              />
            ),
          },
          {
            title: '探测地址',
            dataIndex: 'probeEndpoint',
            render: (endpoint) => endpoint ? <Text code>{endpoint}</Text> : '—',
          },
          {
            title: '状态',
            width: 150,
            render: (_, gateway) => {
              const health = node(gateway.id);
              return (
                <Space size={4} wrap>
                  {gateway.ready ? <Tag color="green">就绪</Tag> : <Tag>未就绪</Tag>}
                  {health && (
                    <Tooltip title={`自 ${new Date(health.changedAt).toLocaleString()}${health.probeOk === false ? '；UDP 探测不通' : ''}`}>
                      {health.healthy ? <Tag color="green">健康</Tag> : <Tag color="red">故障</Tag>}
                    </Tooltip>
                  )}
                </Space>
              );
            },
          },
          {
            title: '操作',
            width: 112,
            render: (_, gateway) => gateway.isDefault ? null : (
              <Popconfirm
                title={`将「${gateway.name}」设为${state?.enabled ? '主节点' : '默认网关'}？`}
                description={state?.enabled
                  ? '手动指定后，在它故障前不会按优先级自动回切。'
                  : '有 VPN 使用权限的设备可直接使用新的默认网关。'}
                okText={state?.enabled ? '手动切换' : '设为默认'}
                cancelText="取消"
                onConfirm={() => setDefault.mutateAsync(gateway.id)}
              >
                <Button
                  type="link"
                  size="small"
                  disabled={pending || !gateway.ready}
                >
                  {state?.enabled ? '手动切换' : '设为默认'}
                </Button>
              </Popconfirm>
            ),
          },
        ]}
      />
    </Modal>
  );
}
