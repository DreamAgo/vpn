/**
 * 把列表的筛选条件、分页与排序同步到 URL query string。
 *
 * - 刷新页面 / 复制链接 / 浏览器前进后退都能还原同一份筛选结果；
 * - 修改任一筛选条件会把页码重置为 1；
 * - 只保存字符串，数值/布尔由调用方按需转换（见 numParam / boolParam）。
 */
import { useCallback, useEffect, useMemo, useState } from 'react';
import { useSearchParams } from 'react-router-dom';

export type FilterValues = Record<string, string | undefined>;

export interface UrlFilters {
  /** 当前所有筛选值（不含 page / pageSize / sort / dir）。 */
  values: FilterValues;
  page: number;
  pageSize: number;
  sort?: string;
  dir?: 'asc' | 'desc';
  /** 合并更新筛选值；undefined / 空串表示删除该条件。页码回到 1。 */
  set: (patch: FilterValues) => void;
  /** 清空所有筛选条件（保留每页条数）。 */
  reset: () => void;
  setPage: (page: number, pageSize?: number) => void;
  setSort: (sort?: string, dir?: 'asc' | 'desc') => void;
  /** 当前有效筛选条件数。 */
  activeCount: number;
  /** 每次 reset() 递增；输入框据此丢弃防抖中尚未提交的内容。 */
  resetCount: number;
}

const RESERVED = new Set(['page', 'pageSize', 'sort', 'dir']);

export function useUrlFilters(defaultPageSize = 20, ignoreForCount: string[] = []): UrlFilters {
  const [params, setParams] = useSearchParams();

  const values = useMemo(() => {
    const out: FilterValues = {};
    params.forEach((value, key) => {
      if (!RESERVED.has(key) && value !== '') out[key] = value;
    });
    return out;
  }, [params]);

  const page = Math.max(1, Number(params.get('page')) || 1);
  const pageSize = Math.min(100, Math.max(1, Number(params.get('pageSize')) || defaultPageSize));
  const sort = params.get('sort') || undefined;
  const rawDir = params.get('dir');
  const dir = rawDir === 'asc' || rawDir === 'desc' ? rawDir : undefined;

  const set = useCallback(
    (patch: FilterValues) => {
      setParams(
        (prev) => {
          const next = new URLSearchParams(prev);
          for (const [key, value] of Object.entries(patch)) {
            if (value === undefined || value === '') next.delete(key);
            else next.set(key, value);
          }
          next.delete('page');
          return next;
        },
        { replace: true },
      );
    },
    [setParams],
  );

  const [resetCount, setResetCount] = useState(0);
  const reset = useCallback(() => {
    setResetCount((n) => n + 1);
    setParams(
      (prev) => {
        const next = new URLSearchParams();
        const size = prev.get('pageSize');
        if (size) next.set('pageSize', size);
        return next;
      },
      { replace: true },
    );
  }, [setParams]);

  const setPage = useCallback(
    (nextPage: number, nextSize?: number) => {
      setParams(
        (prev) => {
          const next = new URLSearchParams(prev);
          const sizeChanged = nextSize !== undefined && nextSize !== Number(prev.get('pageSize') || defaultPageSize);
          if (sizeChanged) next.set('pageSize', String(nextSize));
          const target = sizeChanged ? 1 : nextPage;
          if (target <= 1) next.delete('page');
          else next.set('page', String(target));
          return next;
        },
        { replace: true },
      );
    },
    [setParams, defaultPageSize],
  );

  const setSort = useCallback(
    (nextSort?: string, nextDir?: 'asc' | 'desc') => {
      setParams(
        (prev) => {
          const next = new URLSearchParams(prev);
          if (nextSort && nextDir) {
            next.set('sort', nextSort);
            next.set('dir', nextDir);
          } else {
            next.delete('sort');
            next.delete('dir');
          }
          next.delete('page');
          return next;
        },
        { replace: true },
      );
    },
    [setParams],
  );

  const ignore = useMemo(() => new Set(ignoreForCount), [ignoreForCount]);
  const activeCount = Object.keys(values).filter((key) => !ignore.has(key)).length;

  return { values, page, pageSize, sort, dir, set, reset, setPage, setSort, activeCount, resetCount };
}

export function numParam(value: string | undefined): number | undefined {
  if (value === undefined || value === '') return undefined;
  const n = Number(value);
  return Number.isFinite(n) ? n : undefined;
}

/** antd Table 的 sortOrder 与 URL 方向互转。 */
export function sortOrderOf(
  filters: Pick<UrlFilters, 'sort' | 'dir'>,
  column: string,
): 'ascend' | 'descend' | null {
  if (filters.sort !== column) return null;
  return filters.dir === 'asc' ? 'ascend' : 'descend';
}

/**
 * 删除 / 批量操作后总数变少时，当前页可能超出最后一页而显示空列表；
 * 此时自动回到最后一页。total 未知（加载中）时不处理。
 */
export function useClampPage(filters: Pick<UrlFilters, 'page' | 'pageSize' | 'setPage'>, total: number | undefined) {
  const { page, pageSize, setPage } = filters;
  useEffect(() => {
    if (total === undefined || page <= 1) return;
    const last = Math.max(1, Math.ceil(total / pageSize));
    if (page > last) setPage(last);
  }, [total, page, pageSize, setPage]);
}

/** 筛选 / 排序条件的签名（不含分页），用于在条件变化时清空已选行。 */
export function filterSignature(filters: Pick<UrlFilters, 'values' | 'sort' | 'dir'>): string {
  return JSON.stringify([filters.values, filters.sort ?? null, filters.dir ?? null]);
}
