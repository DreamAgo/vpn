import { ApiError, http } from './http';

export interface ClusterGateway {
  id: string;
  name: string;
  probeEndpoint: string;
  ready: boolean;
  isDefault: boolean;
}

export interface DeviceGatewayPolicy {
  grantedGatewayIds: string[];
  targetGatewayId: string | null;
  revision: number;
}

export interface DeviceGatewayState extends DeviceGatewayPolicy {
  supported: boolean;
  activeGatewayId: string | null;
  confirmedGatewayId: string | null;
  confirmedRevision: number | null;
}

export type ElectionReason = 'leader_down' | 'failback' | 'manual';

export interface ElectionNode {
  id: string;
  name: string;
  isLeader: boolean;
  priority: number;
  healthy: boolean;
  ready: boolean;
  probeOk: boolean | null;
  changedAt: number;
}

export interface ClusterElection {
  enabled: boolean;
  failback: boolean;
  udpProbe: boolean;
  leaderId: string;
  manualLeaderId: string | null;
  deciding: boolean;
  lastEvent: { at: number; from: string; to: string; reason: ElectionReason } | null;
  nodes: ElectionNode[];
  timing: {
    checkIntervalMs: number;
    downAfterChecks: number;
    upAfterChecks: number;
    startupGraceMs: number;
    minHoldMs: number;
    failbackStableMs: number;
  };
}

export interface ElectionSettings {
  enabled: boolean;
  failback: boolean;
  udpProbe: boolean;
  priorities: { gatewayId: string; priority: number }[];
}

export const clusterGatewaysQueryKey = ['cluster-gateways'] as const;
export const clusterElectionQueryKey = ['cluster-election'] as const;

export const clusterApi = {
  async listGateways(): Promise<ClusterGateway[] | null> {
    try {
      const res = await http.get<ClusterGateway[]>('/admin/cluster/gateways');
      return res.data;
    } catch (err) {
      if (err instanceof ApiError && err.status === 404) return null;
      throw err;
    }
  },

  async setDefaultGateway(gatewayId: string): Promise<void> {
    await http.put('/admin/cluster/default', { gatewayId });
  },

  async getElection(): Promise<ClusterElection> {
    const res = await http.get<ClusterElection>('/admin/cluster/election');
    return res.data;
  },

  async updateElection(settings: ElectionSettings): Promise<ClusterElection> {
    const res = await http.put<ClusterElection>('/admin/cluster/election', settings);
    return res.data;
  },

  async resumeElection(): Promise<ClusterElection> {
    const res = await http.delete<ClusterElection>('/admin/cluster/election/manual');
    return res.data;
  },

  async getDeviceGateway(peerId: string): Promise<DeviceGatewayState> {
    const res = await http.get<DeviceGatewayState>(`/admin/cluster/devices/${encodeURIComponent(peerId)}`);
    return res.data;
  },

  async updateDeviceGateway(peerId: string, policy: DeviceGatewayPolicy): Promise<DeviceGatewayState> {
    const res = await http.put<DeviceGatewayState>(`/admin/cluster/devices/${encodeURIComponent(peerId)}`, policy);
    return res.data;
  },
};
