/**
 * 转发目标 IP 黑名单 API 客户端。
 */
import { http } from './http';
import type {
  CreateForwardBlacklistRequest,
  ForwardBlacklistRuleDto,
  UpdateForwardBlacklistRequest,
} from '@/types/api';

export const forwardBlacklistApi = {
  async list(): Promise<ForwardBlacklistRuleDto[]> {
    const res = await http.get<ForwardBlacklistRuleDto[]>('/admin/forward-blacklist');
    return res.data;
  },

  async create(req: CreateForwardBlacklistRequest): Promise<ForwardBlacklistRuleDto> {
    const res = await http.post<ForwardBlacklistRuleDto>('/admin/forward-blacklist', req);
    return res.data;
  },

  async update(id: string, req: UpdateForwardBlacklistRequest): Promise<ForwardBlacklistRuleDto> {
    const res = await http.patch<ForwardBlacklistRuleDto>(`/admin/forward-blacklist/${id}`, req);
    return res.data;
  },

  async remove(id: string): Promise<void> {
    await http.delete(`/admin/forward-blacklist/${id}`);
  },
};
