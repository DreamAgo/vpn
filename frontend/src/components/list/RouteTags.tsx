/** 网段列表：超过 max 个时折叠为「+N」，悬停查看全部。 */
import { Tag, Tooltip } from 'antd';

export function RouteTags({ routes, max = 4, highlight }: { routes: string[]; max?: number; highlight?: (cidr: string) => boolean }) {
  const shown = routes.slice(0, max);
  const rest = routes.length - shown.length;
  return (
    <div className="tag-list">
      {shown.map((r) => (
        <Tag key={r} bordered={false} color={highlight?.(r) ? 'gold' : 'blue'} className="cell-mono">
          {r}
        </Tag>
      ))}
      {rest > 0 && (
        <Tooltip title={<div className="cell-mono">{routes.slice(max).map((r) => <div key={r}>{r}</div>)}</div>}>
          <Tag bordered={false}>+{rest}</Tag>
        </Tooltip>
      )}
    </div>
  );
}
