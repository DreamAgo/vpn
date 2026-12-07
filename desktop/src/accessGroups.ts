// 权限组到期时间的展示逻辑(纯函数,便于单测)。
// expires_at 为 Unix 毫秒的独占截止时间;null 表示管理员手工分配、长期有效。

export interface AccessGroup {
  group_id: string;
  group_name: string;
  expires_at: number | null;
}

export type ExpiryTone = "ok" | "warn" | "expired" | "permanent";

const DAY_MS = 86_400_000;
/** 剩余不足该天数时提示即将到期。 */
export const EXPIRY_WARN_DAYS = 7;

export interface ExpiryView {
  tone: ExpiryTone;
  /** 例如 "2026-12-31 18:00 到期" / "长期有效" / "已于 2026-12-01 到期" */
  label: string;
  /** 例如 "剩 3 天" / "剩 5 小时";长期有效或已到期时为空 */
  remaining: string | null;
}

function pad(n: number): string {
  return n.toString().padStart(2, "0");
}

export function formatExpiryDate(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function formatRemaining(ms: number): string {
  if (ms >= DAY_MS) return `剩 ${Math.floor(ms / DAY_MS)} 天`;
  const hours = Math.floor(ms / 3_600_000);
  if (hours >= 1) return `剩 ${hours} 小时`;
  return `剩 ${Math.max(1, Math.ceil(ms / 60_000))} 分钟`;
}

export function describeExpiry(expiresAt: number | null, now: number): ExpiryView {
  if (expiresAt == null) return { tone: "permanent", label: "长期有效", remaining: null };
  const left = expiresAt - now;
  if (left <= 0) {
    return { tone: "expired", label: `已于 ${formatExpiryDate(expiresAt)} 到期`, remaining: null };
  }
  return {
    tone: left < EXPIRY_WARN_DAYS * DAY_MS ? "warn" : "ok",
    label: `${formatExpiryDate(expiresAt)} 到期`,
    remaining: formatRemaining(left),
  };
}

/**
 * 状态卡片上的一行摘要:只关心有期限的审批授权。
 * 优先展示最早到期的有效授权;全部到期时展示最近一次到期;没有期限授权返回 null。
 */
export function nearestExpiry(
  groups: AccessGroup[],
  now: number,
): { group: AccessGroup; view: ExpiryView; others: number } | null {
  const timed = groups.filter((g) => g.expires_at != null);
  if (timed.length === 0) return null;
  const active = timed
    .filter((g) => (g.expires_at as number) > now)
    .sort((a, b) => (a.expires_at as number) - (b.expires_at as number));
  const group =
    active[0] ??
    [...timed].sort((a, b) => (b.expires_at as number) - (a.expires_at as number))[0];
  return { group, view: describeExpiry(group.expires_at, now), others: timed.length - 1 };
}
