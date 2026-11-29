/**
 * 列表卡片：标题栏（条数 / 批量操作 / 刷新）+ 错误提示 + 表格内容。
 *
 * 选中行时标题栏切换为批量操作条，避免批量按钮常驻占位。
 */
import type { ReactNode } from 'react';
import { Alert, Button, Space, Tooltip, Typography } from 'antd';
import { CloseOutlined, ReloadOutlined } from '@ant-design/icons';

interface Props {
  title?: ReactNode;
  total?: number;
  /** 已选中的行数；>0 时展示批量操作条。 */
  selectedCount?: number;
  onClearSelection?: () => void;
  batchActions?: ReactNode;
  extra?: ReactNode;
  onRefresh?: () => void;
  refreshing?: boolean;
  error?: unknown;
  errorTitle?: string;
  children: ReactNode;
}

function errorMessage(error: unknown): string {
  if (error instanceof Error && error.message) return error.message;
  return '请检查网络或稍后重试';
}

export function ListCard({
  title,
  total,
  selectedCount = 0,
  onClearSelection,
  batchActions,
  extra,
  onRefresh,
  refreshing,
  error,
  errorTitle = '加载失败',
  children,
}: Props) {
  return (
    <div className="list-card">
      <div className={`list-card-head${selectedCount > 0 ? ' is-selecting' : ''}`}>
        {selectedCount > 0 ? (
          <Space size={12} wrap>
            <Typography.Text strong>已选 {selectedCount} 项</Typography.Text>
            {batchActions}
            <Button type="text" size="small" icon={<CloseOutlined />} onClick={onClearSelection}>
              取消选择
            </Button>
          </Space>
        ) : (
          <Space size={10} align="baseline">
            {title && <span className="list-card-title">{title}</span>}
            {total !== undefined && (
              <Typography.Text type="secondary">共 {total.toLocaleString('zh-CN')} 条</Typography.Text>
            )}
          </Space>
        )}
        <Space size={8} wrap>
          {extra}
          {onRefresh && (
            <Tooltip title="刷新">
              <Button aria-label="刷新列表" icon={<ReloadOutlined spin={refreshing} />} onClick={onRefresh} />
            </Tooltip>
          )}
        </Space>
      </div>
      {error ? (
        <Alert
          className="list-card-error"
          type="error"
          showIcon
          message={errorTitle}
          description={errorMessage(error)}
          action={onRefresh && <Button size="small" onClick={onRefresh}>重试</Button>}
        />
      ) : null}
      {children}
    </div>
  );
}
