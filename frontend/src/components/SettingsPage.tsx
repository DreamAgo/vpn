/**
 * 设置类页面统一布局：
 * - 标题栏吸顶，「保存」等主操作滚动到页面底部也能点到；
 * - 内容列限定宽度，表单不会被拉得过宽；
 * - 分区较多时，宽屏右侧显示分区导航（点击跳转、滚动高亮）。
 */
import type { ReactNode } from 'react';
import { Anchor } from 'antd';

import { PageHeader } from './PageHeader';

export interface SettingsSection {
  id: string;
  title: string;
}

interface Props {
  title: ReactNode;
  description?: ReactNode;
  extra?: ReactNode;
  sections?: SettingsSection[];
  /** 内容列最大宽度，默认 960。 */
  width?: number;
  children: ReactNode;
}

export function SettingsPage({ title, description, extra, sections, width = 960, children }: Props) {
  const withNav = (sections?.length ?? 0) > 2;
  return (
    <div className={`settings-page${withNav ? ' has-nav' : ''}`}>
      <div className="settings-page-header">
        <PageHeader title={title} description={description} extra={extra} />
      </div>
      <div className="settings-page-body">
        <div className="settings-page-content" style={{ maxWidth: width }}>
          {children}
        </div>
        {withNav && (
          <nav className="settings-page-nav" aria-label="页面分区">
            <div className="settings-page-nav-title">本页内容</div>
            <Anchor
              targetOffset={96}
              items={sections!.map((s) => ({ key: s.id, href: `#${s.id}`, title: s.title }))}
            />
          </nav>
        )}
      </div>
    </div>
  );
}
