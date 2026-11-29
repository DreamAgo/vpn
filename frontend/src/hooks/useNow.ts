import { useEffect, useState } from 'react';

/**
 * 当前时间（unix ms），每 intervalMs 刷新一次；用于判断授权是否到期等展示逻辑。
 * enabled=false 时不启动定时器（如抽屉关闭时），避免无意义的重渲染。
 */
export function useNow(intervalMs = 30_000, enabled = true): number {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (!enabled) return;
    // 重新启用时（如抽屉打开）立刻刷新一次，避免沿用关闭前的旧时间。
    const first = setTimeout(() => setNow(Date.now()), 0);
    const timer = setInterval(() => setNow(Date.now()), intervalMs);
    return () => {
      clearTimeout(first);
      clearInterval(timer);
    };
  }, [intervalMs, enabled]);
  return now;
}
