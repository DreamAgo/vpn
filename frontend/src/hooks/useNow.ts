import { useEffect, useState } from 'react';

/** 当前时间（unix ms），每 intervalMs 刷新一次；用于判断授权是否到期等展示逻辑。 */
export function useNow(intervalMs = 30_000): number {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), intervalMs);
    return () => clearInterval(timer);
  }, [intervalMs]);
  return now;
}
