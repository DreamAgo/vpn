/** 统一的页面标题区：标题 + 说明 + 右侧主操作。 */
import type { ReactNode } from 'react';
import { Typography } from 'antd';

interface Props {
  title: ReactNode;
  description?: ReactNode;
  extra?: ReactNode;
}

export function PageHeader({ title, description, extra }: Props) {
  return (
    <div className="page-header">
      <div className="page-header-main">
        <Typography.Title level={4} className="page-header-title">
          {title}
        </Typography.Title>
        {description && <div className="page-header-desc">{description}</div>}
      </div>
      {extra && <div className="page-header-extra">{extra}</div>}
    </div>
  );
}
