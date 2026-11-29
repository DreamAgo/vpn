/** 表格单元格通用展示：相对时间、用户头像标识等。 */
import { Tooltip, Typography } from 'antd';
import dayjs from 'dayjs';
import relativeTime from 'dayjs/plugin/relativeTime';
import 'dayjs/locale/zh-cn';

dayjs.extend(relativeTime);
dayjs.locale('zh-cn');

export function RelativeTime({ value, empty = '—' }: { value: number | null | undefined; empty?: string }) {
  if (!value) return <Typography.Text type="secondary">{empty}</Typography.Text>;
  return (
    <Tooltip title={dayjs(value).format('YYYY-MM-DD HH:mm:ss')}>
      <span className="cell-time">{dayjs(value).fromNow()}</span>
    </Tooltip>
  );
}

export function DateTime({ value, withTime = true }: { value: number | null | undefined; withTime?: boolean }) {
  if (!value) return <Typography.Text type="secondary">—</Typography.Text>;
  return <span className="cell-time">{dayjs(value).format(withTime ? 'YYYY-MM-DD HH:mm' : 'YYYY-MM-DD')}</span>;
}

const AVATAR_COLORS = ['#2563eb', '#0891b2', '#7c3aed', '#db2777', '#ea580c', '#16a34a', '#4f46e5', '#0d9488'];

function colorFor(seed: string) {
  let hash = 0;
  for (const ch of seed) hash = (hash * 31 + ch.charCodeAt(0)) >>> 0;
  return AVATAR_COLORS[hash % AVATAR_COLORS.length];
}

export function Identity({
  name,
  sub,
  muted,
  onClick,
}: {
  name: string;
  sub?: React.ReactNode;
  muted?: boolean;
  onClick?: () => void;
}) {
  return (
    <div className={`cell-identity${muted ? ' is-muted' : ''}`}>
      <span className="cell-avatar" style={{ background: colorFor(name) }} aria-hidden>
        {name.slice(0, 1).toUpperCase()}
      </span>
      <div className="cell-identity-text">
        {onClick ? (
          <a className="cell-identity-name" onClick={onClick}>
            {name}
          </a>
        ) : (
          <span className="cell-identity-name">{name}</span>
        )}
        {sub && <span className="cell-identity-sub">{sub}</span>}
      </div>
    </div>
  );
}
