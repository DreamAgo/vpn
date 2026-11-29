/**
 * 批量操作：后端暂无批量接口，按顺序逐个调用（保持鉴权与审计一致，也避免并发争用写锁）。
 * 返回成功 / 失败数。
 */
export async function runBatch<T>(items: T[], task: (item: T) => Promise<unknown>) {
  let ok = 0;
  let failed = 0;
  for (const item of items) {
    try {
      await task(item);
      ok += 1;
    } catch {
      failed += 1;
    }
  }
  return { ok, failed };
}

/** 确认框里列出批量操作对象：超过 max 个时显示「等 N 个」。 */
export function nameList(names: string[], max = 8): string {
  const shown = names.slice(0, max).join('、');
  return names.length > max ? `${shown} 等 ${names.length} 个` : shown;
}
