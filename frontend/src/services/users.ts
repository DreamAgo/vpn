/**
 * 用户管理 API 客户端（Epic 3）。
 *
 * 所有方法返回业务 data（axios 拦截器已解包 ApiResponse）。
 */
import { http } from './http';
import type {
  CreateUserRequest,
  CreateUserResponse,
  ListUsersQuery,
  Page,
  ResetPasswordResponse,
  UpdateUserRequest,
  UserDto,
  UserStats,
  FeishuBindingDto,
  FeishuLookupRequest,
} from '@/types/api';

export const usersApi = {
  async updateGrantExpiry(id: string, groupId: string, expiresAt: number, expectedExpiresAt: number): Promise<void> {
    await http.patch(`/admin/users/${id}/approval-grants/${groupId}`, { expiresAt, expectedExpiresAt });
  },
  async lookupFeishu(req: FeishuLookupRequest): Promise<FeishuBindingDto> {
    return (await http.post<FeishuBindingDto>('/admin/integrations/feishu/users/lookup', req)).data;
  },
  async bindFeishu(id: string, req: FeishuLookupRequest): Promise<FeishuBindingDto[]> {
    return (await http.post<FeishuBindingDto[]>(`/admin/users/${id}/feishu-binding`, req)).data;
  },
  async syncFeishu(id: string): Promise<FeishuBindingDto[]> {
    return (await http.post<FeishuBindingDto[]>(`/admin/users/${id}/feishu-sync`)).data;
  },
  async syncAllFeishu(): Promise<number> {
    return (await http.post<number>('/admin/integrations/feishu/users/sync')).data;
  },
  async createUser(req: CreateUserRequest): Promise<CreateUserResponse> {
    const res = await http.post<CreateUserResponse>('/admin/users', req);
    return res.data;
  },

  async listUsers(query: ListUsersQuery): Promise<Page<UserDto>> {
    const res = await http.get<Page<UserDto>>('/admin/users', { params: query });
    return res.data;
  },

  /** 用户计数（全部 / 终端在线 / 已禁用 / 审批已到期），一次请求取代多次 page_size=1。 */
  async getUserStats(): Promise<UserStats> {
    const res = await http.get<UserStats>('/admin/users/stats');
    return res.data;
  },

  async updateUser(id: string, req: UpdateUserRequest): Promise<UserDto> {
    const res = await http.patch<UserDto>(`/admin/users/${id}`, req);
    return res.data;
  },

  async resetPassword(id: string): Promise<ResetPasswordResponse> {
    const res = await http.post<ResetPasswordResponse>(`/admin/users/${id}/reset-password`);
    return res.data;
  },

  async deleteUser(id: string): Promise<void> {
    await http.delete(`/admin/users/${id}`);
  },
};
