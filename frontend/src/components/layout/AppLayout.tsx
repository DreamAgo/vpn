import { useMemo, type ReactNode } from 'react';
import { ProLayout, type ProLayoutProps } from '@ant-design/pro-components';
import { useQuery } from '@tanstack/react-query';
import { Dropdown, App, Button, Tooltip } from 'antd';
import { Outlet, useLocation, useNavigate } from 'react-router-dom';
import {
  DashboardOutlined,
  BarChartOutlined,
  UserOutlined,
  TeamOutlined,
  PartitionOutlined,
  ApiOutlined,
  FileTextOutlined,
  SettingOutlined,
  LogoutOutlined,
  LinkOutlined,
  DatabaseOutlined,
  KeyOutlined,
  BellOutlined,
  GlobalOutlined,
  AppstoreOutlined,
  MoonOutlined,
  SunOutlined,
  CloudDownloadOutlined,
  StopOutlined,
} from '@ant-design/icons';

import { useAuthStore } from '@/stores/authStore';
import { RestartServerButton } from '@/components/RestartServerButton';
import { EventNotifications } from '@/components/EventNotifications';
import { systemApi } from '@/services/auth';
import {
  getThemeSurfaces,
  type ThemeMode,
  type ThemePalette,
} from '@/theme';

interface NavItem {
  path: string;
  name: string;
  icon: ReactNode;
}

interface NavGroup {
  key: string;
  name: string;
  items: NavItem[];
}

/** 管理端导航：按使用场景分组，常用的放上面。 */
const adminNav: NavGroup[] = [
  {
    key: 'overview',
    name: '概览',
    items: [
      { path: '/dashboard', name: '仪表盘', icon: <DashboardOutlined /> },
      { path: '/traffic', name: '流量统计', icon: <BarChartOutlined /> },
    ],
  },
  {
    key: 'identity',
    name: '用户与权限',
    items: [
      { path: '/users', name: '用户', icon: <UserOutlined /> },
      { path: '/groups', name: '用户组', icon: <TeamOutlined /> },
      { path: '/subnets', name: '网段组', icon: <PartitionOutlined /> },
    ],
  },
  {
    key: 'devices',
    name: '设备与接入',
    items: [
      { path: '/peers', name: '节点', icon: <ApiOutlined /> },
      { path: '/client-versions', name: '客户端版本', icon: <CloudDownloadOutlined /> },
      { path: '/connect', name: '接入指南', icon: <LinkOutlined /> },
    ],
  },
  {
    key: 'security',
    name: '安全与审计',
    items: [
      { path: '/forward-blacklist', name: '转发黑名单', icon: <StopOutlined /> },
      { path: '/audit-logs', name: '审计日志', icon: <FileTextOutlined /> },
      { path: '/api-keys', name: 'API Key', icon: <KeyOutlined /> },
    ],
  },
  {
    key: 'system',
    name: '系统设置',
    items: [
      { path: '/network-settings', name: '网络设置', icon: <GlobalOutlined /> },
      { path: '/notifications', name: '通知设置', icon: <BellOutlined /> },
      { path: '/integration-settings', name: '集成设置', icon: <AppstoreOutlined /> },
      { path: '/backup', name: '备份恢复', icon: <DatabaseOutlined /> },
    ],
  },
];

const userNav: NavGroup[] = [
  { key: 'help', name: '帮助', items: [{ path: '/connect', name: '接入指南', icon: <LinkOutlined /> }] },
];

function routeForRole(role: string | null): ProLayoutProps['route'] {
  const nav = role === 'admin' ? adminNav : userNav;
  return {
    path: '/',
    routes: nav.map((group) => ({
      path: `/__group/${group.key}`,
      name: group.name,
      children: group.items.map((item) => ({ path: item.path, name: item.name, icon: item.icon })),
    })),
  };
}

function formatVersion(version: string | null | undefined): string | null {
  const value = version?.trim();
  if (!value) return null;
  return value.startsWith('v') ? value : `v${value}`;
}

interface AppLayoutProps {
  palette: ThemePalette;
  themeMode: ThemeMode;
  onThemeModeChange: (mode: ThemeMode) => void;
}

function Brand({ collapsed, palette }: { collapsed?: boolean; palette: ThemePalette }) {
  return (
    <div
      className="app-brand"
      style={{
        display: 'flex',
        alignItems: 'center',
        gap: 12,
        minHeight: 44,
        padding: collapsed ? 0 : '0 2px',
      }}
    >
      <span
        style={{
          width: 30,
          height: 30,
          borderRadius: 7,
          background: palette.primary,
          color: '#fff',
          display: 'inline-flex',
          alignItems: 'center',
          justifyContent: 'center',
          fontWeight: 700,
          fontSize: 15,
          flex: 'none',
        }}
      >
        易
      </span>
      {!collapsed && (
        <div className="app-brand-text" style={{ lineHeight: 1.1 }}>
          <div
            style={{
              fontWeight: 700,
              fontSize: 17,
              color: 'var(--ink)',
            }}
          >
            易链
          </div>
          <div
            style={{
              fontSize: 12,
              color: 'var(--ink-soft)',
              marginTop: 4,
            }}
          >
            安全接入管理
          </div>
        </div>
      )}
    </div>
  );
}

function ThemeModeToggle({
  value,
  onChange,
}: {
  value: ThemeMode;
  onChange: (mode: ThemeMode) => void;
}) {
  const next = value === 'dark' ? 'light' : 'dark';
  return (
    <Tooltip title={value === 'dark' ? '切换到浅色模式' : '切换到黑夜模式'}>
      <Button
        type="text"
        aria-label={value === 'dark' ? '切换到浅色模式' : '切换到黑夜模式'}
        icon={value === 'dark' ? <SunOutlined /> : <MoonOutlined />}
        onClick={() => onChange(next)}
        style={{ color: 'var(--ink-soft)' }}
      />
    </Tooltip>
  );
}

export function AppLayout({
  palette,
  themeMode,
  onThemeModeChange,
}: AppLayoutProps) {
  const location = useLocation();
  const navigate = useNavigate();
  const { modal } = App.useApp();
  const username = useAuthStore((s) => s.username);
  const role = useAuthStore((s) => s.role);
  const logout = useAuthStore((s) => s.logout);
  const surfaces = getThemeSurfaces(themeMode);
  const selectedBg = themeMode === 'dark' ? `rgba(${palette.rgb}, 0.16)` : palette.wash;
  const route = useMemo(() => routeForRole(role), [role]);
  const { data: systemInfo, isError: systemInfoError } = useQuery({
    queryKey: ['system-info'],
    queryFn: () => systemApi.getSystemInfo(),
    enabled: role === 'admin',
    staleTime: 60_000,
  });
  const serverVersion = formatVersion(systemInfo?.version);
  const serverVersionLabel = serverVersion ?? (systemInfoError ? '读取失败' : '读取中');

  const handleLogout = () => {
    modal.confirm({
      title: '退出登录',
      content: '确定要退出当前账号吗？',
      okText: '退出',
      cancelText: '取消',
      onOk: async () => {
        await logout();
        navigate('/login', { replace: true });
      },
    });
  };

  return (
    <ProLayout
      title=""
      logo={false}
      layout="side"
      siderWidth={224}
      fixSiderbar
      fixedHeader
      contentWidth="Fluid"
      location={{ pathname: location.pathname }}
      route={route}
      token={{
        bgLayout: surfaces.bg,
        header: {
          colorBgHeader: surfaces.card,
          colorHeaderTitle: surfaces.ink,
          colorTextRightActionsItem: surfaces.inkSoft,
          heightLayoutHeader: 60,
        },
        sider: {
          colorMenuBackground: surfaces.card,
          colorMenuItemDivider: surfaces.line,
          colorTextMenu: surfaces.inkSoft,
          colorTextMenuSecondary: surfaces.inkFaint,
          colorTextMenuSelected: themeMode === 'dark' ? palette.primary : palette.primaryHover,
          colorBgMenuItemSelected: selectedBg,
          colorBgMenuItemHover: surfaces.menuHover,
          colorTextMenuActive: themeMode === 'dark' ? palette.primary : palette.primaryHover,
          colorTextMenuItemHover: surfaces.ink,
        },
        pageContainer: {
          paddingBlockPageContainerContent: 0,
          paddingInlinePageContainerContent: 0,
        },
      }}
      menu={{ type: 'group' }}
      menuHeaderRender={(_logo, _title, props) => <Brand collapsed={props?.collapsed} palette={palette} />}
      menuFooterRender={(props) =>
        role === 'admin' ? (
          <div
            aria-label={`服务端版本 ${serverVersionLabel}`}
            title={`服务端版本 ${serverVersionLabel}`}
            style={{
              padding: props?.collapsed ? '12px 4px' : '12px 20px',
              color: 'var(--ink-faint)',
              fontFamily: 'var(--font-mono, ui-monospace, monospace)',
              fontSize: 11,
              textAlign: props?.collapsed ? 'center' : 'left',
              whiteSpace: 'nowrap',
              overflow: 'hidden',
              textOverflow: 'ellipsis',
            }}
          >
            {props?.collapsed ? serverVersionLabel : `服务端 ${serverVersionLabel}`}
          </div>
        ) : null
      }
      actionsRender={() => [
        role === 'admin' ? <RestartServerButton key="restart-server" /> : null,
        role === 'admin' ? <EventNotifications key="events" /> : null,
        <ThemeModeToggle
          key="theme-mode"
          value={themeMode}
          onChange={onThemeModeChange}
        />,
      ]}
      menuItemRender={(item, dom) => (
        <a
          onClick={() => item.path && navigate(item.path)}
          style={{ display: 'flex', alignItems: 'center' }}
        >
          {dom}
        </a>
      )}
      avatarProps={{
        size: 'small',
        title: username ?? 'admin',
        icon: <UserOutlined />,
        render: (_, dom) => (
          <Dropdown
            menu={{
              items: [
                {
                  key: 'account',
                  icon: <SettingOutlined />,
                  label: '账号设置',
                  onClick: () => navigate('/account'),
                },
                { type: 'divider' },
                {
                  key: 'logout',
                  icon: <LogoutOutlined />,
                  label: '退出登录',
                  danger: true,
                  onClick: handleLogout,
                },
              ],
            }}
          >
            {dom}
          </Dropdown>
        ),
      }}
    >
      <main className="app-content">
        <Outlet />
      </main>
    </ProLayout>
  );
}
