/**
 * 节点（peer）管理 API 客户端（Epic 5）。
 *
 * 所有方法返回业务 data（axios 拦截器已解包 ApiResponse）。
 */
import { http } from './http';
import type { AdminPeerQuery, AdminPeerStats, AdminPeerView, Page, PeerEventQuery, PeerEventView } from '@/types/api';

export const peersApi = {
  async listAdminPeers(query: AdminPeerQuery): Promise<Page<AdminPeerView>> {
    const res = await http.get<Page<AdminPeerView>>('/admin/peers', { params: query });
    return res.data;
  },

  /** 节点计数（全部 / 在线 / 离线 / 站点网关），一次请求取代多次 page_size=1。 */
  async getAdminPeerStats(): Promise<AdminPeerStats> {
    const res = await http.get<AdminPeerStats>('/admin/peers/stats');
    return res.data;
  },

  /** 节点变更记录（OS / IP / Endpoint 变化；节点健康监控）。 */
  async listPeerEvents(query: PeerEventQuery = {}): Promise<PeerEventView[]> {
    const res = await http.get<PeerEventView[]>('/admin/peer-events', { params: query });
    return res.data;
  },

  async forceRemovePeer(id: string): Promise<void> {
    await http.delete(`/admin/peers/${id}`);
  },

  /** 彻底删除节点：摘除 WireGuard peer + 删库行 + 回收 VPN IP（记录从列表消失）。 */
  async purgePeer(id: string): Promise<void> {
    await http.delete(`/admin/peers/${id}/purge`);
  },

  async updatePeerRoutes(id: string, routedSubnets: string[]): Promise<string[]> {
    const res = await http.patch<{ warnings: string[] } | null>(`/admin/peers/${id}`, { routedSubnets });
    return res.data?.warnings ?? [];
  },
};
