import { useCallback, useEffect, useRef, useState, type MouseEvent } from "react";
import { createPortal } from "react-dom";
import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  ConnState,
  DiagnosticsInfo,
  LogSnapshot,
  StatusResponse,
  changePassword,
  checkForUpdate,
  connect,
  disconnect,
  getLaunchOnStartup,
  getDiagnosticsInfo,
  getStatus,
  onStatusChanged,
  hideWindow,
  installPendingUpdate,
  isLoggedIn,
  login,
  feishuLogin,
  feishuLoginAvailable,
  logout,
  myAccessGroups,
  notify,
  quitApp,
  readRecentLogs,
  savedServer,
  savedUsername,
  setLaunchOnStartup,
  syncTrayState,
} from "./api";
import { formatBytes, formatDuration, formatRate } from "./format";
import { describeExpiry, nearestExpiry, type AccessGroup } from "./accessGroups";
import { useTrafficRates } from "./useTrafficRates";

const POLL_MS = 2500;
const BACKEND_FAILURE_THRESHOLD = 2;
// 权限组期限变化频率低,定期刷新即可;打开账号页时也会立即刷新。
const ACCESS_GROUPS_POLL_MS = 10 * 60 * 1000;

const STATE_META: Record<ConnState, { label: string; detail: string }> = {
  connected: { label: "已连接", detail: "流量正在通过安全链路转发" },
  connecting: { label: "连接中", detail: "正在建立安全隧道" },
  reconnecting: { label: "重连中", detail: "网络波动,隧道正在恢复" },
  disconnected: { label: "未连接", detail: "当前没有活动安全链路" },
  error: { label: "连接异常", detail: "需要处理后重新连接" },
};

type SettingsTab = "connection" | "updates" | "account";
type ActivityEntry = {
  id: number;
  time: string;
  title: string;
  detail?: string;
};

async function copyText(value: string | null | undefined): Promise<void> {
  const text = value?.trim();
  if (!text || text === "--") return;
  await navigator.clipboard?.writeText(text).catch(() => {});
}

function formatVersion(version: string | null | undefined): string | null {
  const value = version?.trim();
  if (!value) return null;
  return value.startsWith("v") ? value : `v${value}`;
}

// Handle the whole header band, including its padding and modal backdrop.
// A single handler avoids relying on the exact child element under the pointer.
function dragWindowFromHeader(event: MouseEvent<HTMLDivElement>) {
  if (!isTauri() || event.button !== 0 || !(event.target instanceof Element)) return;
  if (event.target.closest(
    "button, a, input, textarea, select, [role='button'], [contenteditable='true'], [data-no-window-drag], dialog, .settings-panel, .logs-panel, .modal",
  )) return;

  const shell = event.currentTarget;
  const header = shell.querySelector<HTMLElement>(":scope > .appbar");
  const top = shell.getBoundingClientRect().top;
  const bottom = header?.getBoundingClientRect().bottom ?? top + 52;
  if (event.clientY < top || event.clientY > bottom) return;

  event.preventDefault();
  event.stopPropagation();
  void getCurrentWindow().startDragging().catch((error) => {
    console.warn("无法拖动窗口", error);
  });
}

export default function App() {
  const [loggedIn, setLoggedIn] = useState<boolean | null>(null);
  const [status, setStatus] = useState<StatusResponse | null>(null);
  const [server, setServer] = useState<string>("");
  const [currentUser, setCurrentUser] = useState<string | null>(null);
  // null = 尚未取得或服务端不支持,界面隐藏权限期限。
  const [accessGroups, setAccessGroups] = useState<AccessGroup[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [disconnecting, setDisconnecting] = useState(false);
  const [tick, setTick] = useState(0);
  const [showSettings, setShowSettings] = useState(false);
  const [showLogs, setShowLogs] = useState(false);
  const [settingsTab, setSettingsTab] = useState<SettingsTab>("connection");
  const [showChangePwd, setShowChangePwd] = useState(false);
  const [showUpdatePrompt, setShowUpdatePrompt] = useState(false);
  const updateOperationRef = useRef(false);
  const [updateVersion, setUpdateVersion] = useState<string | null>(null);
  const [updateBody, setUpdateBody] = useState<string | null>(null);
  const [updateBusy, setUpdateBusy] = useState(false);
  const [updateMessage, setUpdateMessage] = useState<string | null>(null);
  const [updateProgress, setUpdateProgress] = useState<string | null>(null);
  const [launchOnStartup, setLaunchOnStartupState] = useState(false);
  const [startupBusy, setStartupBusy] = useState(false);
  const [lastError, setLastError] = useState<string | null>(null);
  const [diagnostics, setDiagnostics] = useState<DiagnosticsInfo | null>(null);
  const [backendUnavailable, setBackendUnavailable] = useState(false);
  const [activity, setActivity] = useState<ActivityEntry[]>([]);
  const [toast, setToast] = useState<string | null>(null);
  const pollRef = useRef<number | null>(null);
  const prevStateRef = useRef<ConnState | null>(null);
  const toastTimerRef = useRef<number | null>(null);
  const backendFailuresRef = useRef(0);
  const refreshIdRef = useRef(0);
  const sessionEndingRef = useRef(false);
  const trafficActive = loggedIn === true && status?.state === "connected" && !backendUnavailable;
  const rates = useTrafficRates(trafficActive, JSON.stringify([server, status?.vpn_ip, status?.since]));
  const displayRate = (value: number | undefined) => formatRate(
    status?.state === "disconnected" && !backendUnavailable ? 0 : value,
  );

  const addActivity = useCallback((title: string, detail?: string) => {
    setActivity((items) => [
      {
        id: Date.now(),
        time: new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }),
        title,
        detail,
      },
      ...items,
    ].slice(0, 5));
  }, []);

  const refresh = useCallback(async () => {
    if (sessionEndingRef.current) return;
    const requestId = ++refreshIdRef.current;
    try {
      const [li, saved, username] = await Promise.all([
        isLoggedIn(),
        savedServer(),
        savedUsername().catch(() => null),
      ]);
      if (sessionEndingRef.current || requestId !== refreshIdRef.current) return;
      setServer(saved ?? "");
      if (!li) {
        backendFailuresRef.current = 0;
        setBackendUnavailable(false);
        void syncTrayState("disconnected");
        setCurrentUser(null);
        setStatus(null);
        setLoggedIn(false);
        return;
      }
      setCurrentUser(username);

      const s = await getStatus();
      if (sessionEndingRef.current || requestId !== refreshIdRef.current) return;
      backendFailuresRef.current = 0;
      setBackendUnavailable(false);
      const prev = prevStateRef.current;
      void syncTrayState(s.state);

      if (s.state === "error" && (s.last_error ?? "").includes("强制下线")) {
        sessionEndingRef.current = true;
        ++refreshIdRef.current;
        prevStateRef.current = null;
        void syncTrayState("disconnected");
        setCurrentUser(null);
        setStatus(null);
        await logout().catch(() => {});
        setLoggedIn(false);
        void notify("已被强制下线", "管理员已将你强制下线,请重新登录后再连接。");
        return;
      }

      if (prev && prev !== s.state) {
        if (s.state === "reconnecting") {
          addActivity("网络波动", "正在自动重连");
          void notify("连接中断", "网络异常,正在自动重连。");
        } else if (s.state === "connected" && prev === "reconnecting") {
          setLastError(null);
          addActivity("已重新连接", "安全链路已恢复");
          void notify("已重新连接", "安全链路已恢复。");
        } else if (s.state === "error") {
          const detail = s.last_error ?? "连接已断开。";
          setLastError(detail);
          addActivity("连接异常", detail);
          void notify("连接出错", detail);
        } else if (s.state === "connected") {
          setLastError(null);
          addActivity("已连接");
        } else if (s.state === "disconnected") {
          addActivity("已断开连接");
        }
      }
      prevStateRef.current = s.state;

      setStatus(s);
      setLoggedIn(true);
    } catch {
      // 旧状态仅保留作诊断展示，不能继续把绿色 Connected 当作实时可信状态。
      if (sessionEndingRef.current || requestId !== refreshIdRef.current) return;
      backendFailuresRef.current += 1;
      if (backendFailuresRef.current >= BACKEND_FAILURE_THRESHOLD) {
        setBackendUnavailable(true);
      }
    }
  }, [addActivity]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void onStatusChanged(() => {
      if (!disposed) void refresh();
    }).then((stop) => {
      if (disposed) { stop(); return; }
      unlisten = stop;
      // Close the gap between the first snapshot and listener registration.
      void refresh();
    }).catch(() => { /* Regular polling still recovers missed notifications. */ });
    void refresh();
    pollRef.current = window.setInterval(refresh, POLL_MS);
    const timer = window.setInterval(() => setTick((x) => x + 1), 1000);
    return () => {
      disposed = true;
      unlisten?.();
      // Prevent a pending refresh from applying after unmount / StrictMode cleanup.
      ++refreshIdRef.current;
      if (pollRef.current) window.clearInterval(pollRef.current);
      window.clearInterval(timer);
    };
  }, [refresh]);

  useEffect(() => {
    return () => {
      if (toastTimerRef.current) window.clearTimeout(toastTimerRef.current);
    };
  }, []);

  useEffect(() => {
    getLaunchOnStartup()
      .then(setLaunchOnStartupState)
      .catch(() => setLaunchOnStartupState(false));
  }, []);

  useEffect(() => {
    getDiagnosticsInfo().then(setDiagnostics).catch(() => setDiagnostics(null));
  }, []);

  const checkUpdates = useCallback(async (manual = false) => {
    if (updateOperationRef.current) return;
    updateOperationRef.current = true;
    setUpdateBusy(true);
    setUpdateMessage(null);
    setUpdateProgress(null);
    try {
      const result = await checkForUpdate();
      if (result.available && result.version) {
        setUpdateVersion(result.version);
        setUpdateBody(result.body);
        setUpdateMessage(`发现新版本 ${result.version}`);
        setShowUpdatePrompt(true);
        if (isTauri()) {
          const appWindow = getCurrentWindow();
          await appWindow.show().then(() => appWindow.setFocus()).catch(console.warn);
        }
      } else {
        setUpdateVersion(null);
        setUpdateBody(null);
        setUpdateMessage("当前已是最新版本");
        if (manual) void notify("已是最新版本", "易链当前无需更新。");
      }
    } catch (e) {
      setUpdateMessage(`检查更新失败: ${String(e)}`);
    } finally {
      updateOperationRef.current = false;
      setUpdateBusy(false);
    }
  }, []);

  useEffect(() => {
    if (!loggedIn) return;
    const timer = window.setTimeout(() => {
      void checkUpdates(false);
    }, 3500);
    return () => window.clearTimeout(timer);
  }, [checkUpdates, loggedIn, server]);

  const loadAccessGroups = useCallback(async () => {
    try {
      setAccessGroups(await myAccessGroups());
    } catch {
      // 网络抖动时保留上次结果;登出时由下方 effect 清空。
    }
  }, []);

  useEffect(() => {
    if (!loggedIn) {
      setAccessGroups(null);
      return;
    }
    void loadAccessGroups();
    const timer = window.setInterval(() => void loadAccessGroups(), ACCESS_GROUPS_POLL_MS);
    return () => window.clearInterval(timer);
  }, [loadAccessGroups, loggedIn, server, currentUser]);

  useEffect(() => {
    if (showSettings && settingsTab === "account" && loggedIn) void loadAccessGroups();
  }, [loadAccessGroups, loggedIn, settingsTab, showSettings]);

  void tick;

  const onConnect = async () => {
    setBusy(true);
    addActivity("开始连接");
    try {
      await connect();
      setLastError(null);
    } catch (e) {
      const detail = String(e);
      setLastError(detail);
      addActivity("连接失败", detail);
      void notify("连接失败", detail);
    } finally {
      setBusy(false);
      refresh();
    }
  };

  const onDisconnect = async () => {
    setBusy(true);
    setDisconnecting(true);
    setLastError(null);
    addActivity("正在断开连接");
    try {
      await disconnect();
      addActivity("已断开连接");
    } catch (e) {
      const detail = String(e);
      setLastError(detail);
      addActivity("断开失败", detail);
      void notify("断开失败", detail);
    } finally {
      setDisconnecting(false);
      setBusy(false);
      refresh();
    }
  };

  const onLogout = async () => {
    setBusy(true);
    sessionEndingRef.current = true;
    ++refreshIdRef.current;
    setCurrentUser(null);
    try {
      await logout();
      addActivity("已登出账号");
      setShowSettings(false);
      setLoggedIn(false);
      setStatus(null);
    } catch (e) {
      sessionEndingRef.current = false;
      void refresh();
      void notify("登出失败", String(e));
    } finally {
      setBusy(false);
    }
  };

  const onToggleLaunchOnStartup = async (enabled: boolean) => {
    setStartupBusy(true);
    try {
      await setLaunchOnStartup(enabled);
      setLaunchOnStartupState(enabled);
      addActivity(enabled ? "已启用开机自启" : "已关闭开机自启");
    } catch (e) {
      const detail = String(e);
      setLastError(detail);
      addActivity("开机自启设置失败", detail);
      void notify("开机自启设置失败", detail);
    } finally {
      setStartupBusy(false);
    }
  };

  const onQuit = () => {
    const currentState = status?.state ?? "disconnected";
    const hasActiveLink =
      currentState === "connected" ||
      currentState === "connecting" ||
      currentState === "reconnecting";
    if (hasActiveLink || busy) {
      const ok = window.confirm("退出易链将断开当前安全链路，确定退出吗？");
      if (!ok) return;
    }
    void quitApp();
  };

  const onCopy = (value: string | null | undefined, label: string) => {
    void copyText(value).then(() => {
      setToast(`已复制${label}`);
      if (toastTimerRef.current) window.clearTimeout(toastTimerRef.current);
      toastTimerRef.current = window.setTimeout(() => setToast(null), 1600);
    });
    addActivity(`已复制${label}`);
  };

  const onInstallUpdate = async () => {
    if (updateOperationRef.current) return;
    updateOperationRef.current = true;
    setShowUpdatePrompt(true);
    setUpdateBusy(true);
    setUpdateProgress(null);
    setUpdateMessage("正在下载更新...");
    try {
      await installPendingUpdate(({ downloaded, total }) => {
        if (total && total > 0) {
          setUpdateProgress(`${Math.round((downloaded / total) * 100)}%`);
        } else {
          setUpdateProgress(formatBytes(downloaded));
        }
      });
      setUpdateMessage("更新已安装，正在重启客户端…");
    } catch (e) {
      setUpdateMessage(`安装更新失败: ${String(e)}`);
    } finally {
      updateOperationRef.current = false;
      setUpdateBusy(false);
    }
  };

  const updatePrompt = showUpdatePrompt && updateVersion ? (
    <UpdatePrompt
      version={updateVersion}
      body={updateBody}
      busy={updateBusy}
      message={updateMessage}
      progress={updateProgress}
      onConfirm={() => void onInstallUpdate()}
      onCancel={() => setShowUpdatePrompt(false)}
    />
  ) : null;

  if (loggedIn === null) {
    return <><BootView />{updatePrompt}</>;
  }

  if (!loggedIn) {
    return (
      <>
      <LoginView
        appVersion={diagnostics?.app_version ?? null}
        onLoggedIn={() => {
          sessionEndingRef.current = false;
          setCurrentUser(null);
          setLoggedIn(true);
          refresh();
        }}
      />
      {updatePrompt}
      </>
    );
  }

  const actualState: ConnState = status?.state ?? "disconnected";
  const state: ConnState = backendUnavailable ? "error" : actualState;
  const meta = STATE_META[state];
  const connected = actualState === "connected";
  const reconnecting = actualState === "reconnecting";
  const tunnelUp = connected || reconnecting;
  const connecting = actualState === "connecting";

  return (
    <div className="app-shell" data-state={state} onMouseDownCapture={dragWindowFromHeader}>
      <header className="appbar">
        <Brand version={diagnostics?.app_version ?? null} />
        <div className="top-actions" data-no-window-drag>
          <IconButton
            title="设置"
            onClick={() => setShowSettings(true)}
            active={showSettings}
          >
            <SettingsIcon />
          </IconButton>
          <WindowControls />
        </div>
      </header>

      <main className="content">
        <section className="status-card">
          <div className="status-head">
            <StatusGlyph state={state} />
            <div className="status-copy">
              <div className="status-kicker">链路状态</div>
              <div className="status-title">{meta.label}</div>
              <div className="status-detail">
                {backendUnavailable
                  ? "客户端后端无响应，显示状态可能已过期"
                  : state === "error" && status?.last_error
                    ? status.last_error
                    : meta.detail}
              </div>
              <CurrentAccount username={currentUser} />
              <AccessExpirySummary
                groups={accessGroups}
                onOpen={() => {
                  setSettingsTab("account");
                  setShowSettings(true);
                }}
              />
            </div>
          </div>

          <button
            className={`primary-action ${tunnelUp ? "disconnect" : "connect"}`}
            disabled={busy || connecting}
            onClick={tunnelUp ? onDisconnect : onConnect}
          >
            {disconnecting ? <><span className="spinner" /> 正在断开…</> : busy || connecting ? <span className="spinner" /> : tunnelUp ? "断开连接" : "建立安全链路"}
          </button>
        </section>

        {reconnecting && <div className="notice">网络异常,正在自动恢复连接。</div>}
        {lastError && <div className="notice" role="alert">{lastError}</div>}
        {backendUnavailable && <div className="notice">无法读取实时状态，请重新打开客户端并查看本地日志。</div>}

        <section className="metric-grid">
          <Metric label="专属地址" value={status?.vpn_ip ?? "--"} onCopy={() => onCopy(status?.vpn_ip, "专属地址")} />
          <Metric label="连接时长" value={status?.since ? formatDuration(status.since) : "--"} />
          <Metric label="下载速率" value={displayRate(rates?.rx)} detail={`累计接收 ${formatBytes(status?.bytes_rx ?? 0)}`} />
          <Metric label="上传速率" value={displayRate(rates?.tx)} detail={`累计发送 ${formatBytes(status?.bytes_tx ?? 0)}`} />
        </section>

        <section className="endpoint-card">
          <div>
            <div className="small-label">服务端</div>
            <button className="copy-value endpoint-value" onClick={() => onCopy(server, "服务端地址")}>
              {server || "--"}
            </button>
          </div>
          <button
            className="text-button"
            onClick={() => {
              setSettingsTab("connection");
              setShowSettings(true);
            }}
          >
            详情
          </button>
        </section>
      </main>

      {showSettings && (
        <SettingsPanel
          tab={settingsTab}
          onTabChange={setSettingsTab}
          onClose={() => setShowSettings(false)}
          status={status}
          server={server}
          currentUser={currentUser}
          accessGroups={accessGroups}
          busy={busy}
          updateBusy={updateBusy}
          updateVersion={updateVersion}
          updateBody={updateBody}
          updateMessage={updateMessage}
          updateProgress={updateProgress}
          launchOnStartup={launchOnStartup}
          startupBusy={startupBusy}
          lastError={lastError}
          activity={activity}
          diagnostics={diagnostics}
          backendUnavailable={backendUnavailable}
          onRefresh={refresh}
          onOpenLogs={() => {
            setShowSettings(false);
            setShowLogs(true);
          }}
          onCheckUpdates={() => checkUpdates(true)}
          onInstallUpdate={onInstallUpdate}
          onToggleLaunchOnStartup={onToggleLaunchOnStartup}
          onChangePassword={() => {
            setShowSettings(false);
            setShowChangePwd(true);
          }}
          onLogout={onLogout}
          onQuit={onQuit}
        />
      )}

      {showLogs && <LogViewer onClose={() => setShowLogs(false)} />}

      {showChangePwd && (
        <ChangePasswordSheet
          onClose={() => setShowChangePwd(false)}
          onChanged={async () => {
            sessionEndingRef.current = true;
            ++refreshIdRef.current;
            setShowChangePwd(false);
            setCurrentUser(null);
            setStatus(null);
            await logout().catch(() => {});
            setLoggedIn(false);
          }}
        />
      )}

      {updatePrompt}
      {toast && <div className="toast">{toast}</div>}
    </div>
  );
}

function UpdatePrompt({ version, body, busy, message, progress, onConfirm, onCancel }: {
  version: string;
  body: string | null;
  busy: boolean;
  message: string | null;
  progress: string | null;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = dialogRef.current;
    dialog?.showModal();
    return () => dialog?.close();
  }, []);
  return createPortal(
    <dialog ref={dialogRef} className="update-dialog" aria-labelledby="update-prompt-title"
      onCancel={(event) => { event.preventDefault(); if (!busy) onCancel(); }}>
      <h2 id="update-prompt-title">发现新版本 {version}</h2>
      <p>确认后将下载并安装更新，完成后自动重启客户端。</p>
      {body && <div className="update-dialog-notes">{body}</div>}
      <p role="status" aria-live="polite">{message}{progress ? ` ${progress}` : ""}</p>
      <div className="update-dialog-actions">
        <button className="text-button" disabled={busy} onClick={onCancel}>取消</button>
        <button className="text-button" disabled={busy} onClick={onConfirm}>
          {busy ? "正在更新…" : "确认更新"}
        </button>
      </div>
    </dialog>, document.body,
  );
}

function Brand({ version }: { version?: string | null }) {
  const displayVersion = formatVersion(version);
  return (
    <div className="brand">
      <div className="brand-mark">易</div>
      <div className="brand-copy">
        <div className="brand-title">
          <div className="brand-name">易链</div>
          {displayVersion && <span className="brand-version" title={displayVersion}>{displayVersion}</span>}
        </div>
        <div className="brand-sub">安全接入中枢</div>
      </div>
    </div>
  );
}

function BootView() {
  return (
    <div className="app-shell boot" data-state="disconnected" onMouseDownCapture={dragWindowFromHeader}>
      <div className="boot-controls" data-no-window-drag>
        <WindowControls />
      </div>
      <div className="boot-card">
        <div className="brand-mark">易</div>
        <div className="boot-text">正在启动...</div>
      </div>
    </div>
  );
}

function WindowControls() {
  const hideToTray = () => {
    void hideWindow();
  };

  return (
    <div className="window-controls" data-no-window-drag>
      <IconButton title="最小化到托盘" onClick={hideToTray}>
        <MinimizeIcon />
      </IconButton>
      <IconButton title="关闭到托盘" onClick={hideToTray}>
        <CloseIcon />
      </IconButton>
    </div>
  );
}

function StatusGlyph({ state }: { state: ConnState }) {
  return (
    <div className="status-glyph" data-state={state} aria-hidden="true">
      <span className="glyph-ring" />
      <span className="glyph-core" />
      <span className="glyph-check" />
    </div>
  );
}

function Metric({ label, value, detail, onCopy }: { label: string; value: string; detail?: string; onCopy?: () => void }) {
  return (
    <div className="metric">
      <span className="small-label">{label}</span>
      {onCopy ? (
        <button className="copy-value metric-value" onClick={onCopy}>
          {value}
        </button>
      ) : (
        <span className="metric-value">{value}</span>
      )}
      {detail && <span className="metric-detail">{detail}</span>}
    </div>
  );
}

function InfoRow({ label, value, onCopy }: { label: string; value: string; onCopy?: () => void }) {
  return (
    <div className="info-row">
      <span>{label}</span>
      {onCopy ? (
        <button className="copy-value info-value" onClick={onCopy}>
          {value}
        </button>
      ) : (
        <strong>{value}</strong>
      )}
    </div>
  );
}

function CurrentAccount({
  username,
  card = false,
}: {
  username: string | null;
  card?: boolean;
}) {
  const displayUsername = username?.trim() || "未知账号";
  return (
    <div className={`current-account${card ? " account-card" : ""}`}>
      <span className="current-account-label">当前账号</span>
      <strong className="current-account-value" title={displayUsername}>
        {displayUsername}
      </strong>
    </div>
  );
}

function AccessExpirySummary({
  groups,
  onOpen,
}: {
  groups: AccessGroup[] | null;
  onOpen: () => void;
}) {
  const summary = groups ? nearestExpiry(groups, Date.now()) : null;
  if (!summary) return null;
  const { group, view, others } = summary;
  const text = `${group.group_name} · ${view.remaining ?? (view.tone === "expired" ? "已到期" : view.label)}`;
  return (
    <button
      className="current-account access-summary"
      data-tone={view.tone}
      title={`${group.group_name}:${view.label}${others > 0 ? `(另有 ${others} 个有期限的权限组)` : ""}`}
      onClick={onOpen}
    >
      <span className="current-account-label">权限到期</span>
      <strong className="current-account-value">{text}</strong>
      {others > 0 && <span className="access-more">+{others}</span>}
    </button>
  );
}

function AccessGroupList({ groups }: { groups: AccessGroup[] | null }) {
  if (groups == null) return null;
  const now = Date.now();
  return (
    <div className="access-card">
      <div className="small-label">权限组</div>
      {groups.length === 0 ? (
        <div className="access-empty">暂无权限组,请联系管理员或发起审批</div>
      ) : (
        <ul className="access-list">
          {groups.map((group) => {
            const view = describeExpiry(group.expires_at, now);
            return (
              <li key={group.group_id} className="access-item" data-tone={view.tone}>
                <span className="access-name" title={group.group_name}>{group.group_name}</span>
                <span className="access-expiry">
                  <span>{view.label}</span>
                  {view.remaining && <em>{view.remaining}</em>}
                </span>
              </li>
            );
          })}
        </ul>
      )}
    </div>
  );
}

function SettingsPanel({
  tab,
  onTabChange,
  onClose,
  status,
  server,
  currentUser,
  accessGroups,
  busy,
  updateBusy,
  updateVersion,
  updateBody,
  updateMessage,
  updateProgress,
  launchOnStartup,
  startupBusy,
  lastError,
  activity,
  diagnostics,
  backendUnavailable,
  onRefresh,
  onOpenLogs,
  onCheckUpdates,
  onInstallUpdate,
  onToggleLaunchOnStartup,
  onChangePassword,
  onLogout,
  onQuit,
}: {
  tab: SettingsTab;
  onTabChange: (tab: SettingsTab) => void;
  onClose: () => void;
  status: StatusResponse | null;
  server: string;
  currentUser: string | null;
  accessGroups: AccessGroup[] | null;
  busy: boolean;
  updateBusy: boolean;
  updateVersion: string | null;
  updateBody: string | null;
  updateMessage: string | null;
  updateProgress: string | null;
  launchOnStartup: boolean;
  startupBusy: boolean;
  lastError: string | null;
  activity: ActivityEntry[];
  diagnostics: DiagnosticsInfo | null;
  backendUnavailable: boolean;
  onRefresh: () => void;
  onOpenLogs: () => void;
  onCheckUpdates: () => void;
  onInstallUpdate: () => void;
  onToggleLaunchOnStartup: (enabled: boolean) => void;
  onChangePassword: () => void;
  onLogout: () => void;
  onQuit: () => void;
}) {
  const state = status?.state ?? "disconnected";
  const stateLabel = STATE_META[state].label;
  const copyDiagnostics = async () => {
    const currentDiagnostics = await getDiagnosticsInfo().catch(() => diagnostics);
    const diagnostic = [
      `产品: 易链`,
      `状态: ${stateLabel}`,
      `服务端: ${server || "--"}`,
      `专属地址: ${status?.vpn_ip ?? "--"}`,
      `最后错误: ${lastError ?? status?.last_error ?? "--"}`,
      `后端状态: ${backendUnavailable ? "不可用（状态可能过期）" : "正常"}`,
      `客户端版本: ${currentDiagnostics?.app_version ?? "--"}`,
      `平台: ${currentDiagnostics ? `${currentDiagnostics.os}/${currentDiagnostics.arch}` : "--"}`,
      `日志目录: ${currentDiagnostics?.log_dir ?? "--"}`,
      `日志状态: ${currentDiagnostics ? (currentDiagnostics.log_error ?? "正常") : "未知（无法读取诊断信息）"}`,
      `时间: ${new Date().toISOString()}`,
    ].join("\n");
    await navigator.clipboard?.writeText(diagnostic).catch(() => {});
  };

  return (
    <>
      <div className="scrim" onClick={onClose} />
      <aside className="settings-panel" role="dialog" aria-label="设置">
        <div className="panel-head">
          <div>
            <div className="panel-title">设置</div>
            <div className="panel-sub">连接、更新与账号</div>
          </div>
          <IconButton title="关闭" onClick={onClose}>
            <CloseIcon />
          </IconButton>
        </div>

        <div className="tabs" role="tablist">
          <button className={tab === "connection" ? "active" : ""} onClick={() => onTabChange("connection")}>
            连接
          </button>
          <button className={tab === "updates" ? "active" : ""} onClick={() => onTabChange("updates")}>
            更新
          </button>
          <button className={tab === "account" ? "active" : ""} onClick={() => onTabChange("account")}>
            账号
          </button>
        </div>

        <div className="tab-body">
          {tab === "connection" && (
            <div className="stack">
              <div className="inline-card">
                <div className="inline-title">权限提示</div>
                <div className="inline-note">
                  首次建立安全链路需要管理员权限来创建系统隧道。窗口关闭后会保留托盘运行，可从托盘重新打开。
                </div>
              </div>
              <InfoRow label="状态" value={stateLabel} />
              <InfoRow label="服务端" value={server || "--"} onCopy={() => void copyText(server)} />
              <InfoRow label="专属地址" value={status?.vpn_ip ?? "--"} onCopy={() => void copyText(status?.vpn_ip)} />
              <InfoRow label="连接时长" value={status?.since ? formatDuration(status.since) : "--"} />
              {(lastError || status?.last_error) && (
                <div className="inline-card error-card">
                  <div className="inline-title">错误详情</div>
                  <div className="inline-note">{lastError ?? status?.last_error}</div>
                </div>
              )}
              <div className={`inline-card ${diagnostics?.log_error ? "error-card" : ""}`}>
                <div className="inline-title">运行诊断</div>
                <div className="inline-note">
                  {diagnostics?.log_error ?? "可复制客户端版本、平台、日志目录和当前错误。"}
                </div>
                <button className="secondary-action compact" onClick={copyDiagnostics}>
                  复制诊断信息
                </button>
                <button className="secondary-action compact" onClick={onOpenLogs}>
                  查看详细日志
                </button>
              </div>
              <div className="inline-card">
                <div className="inline-title">近期事件</div>
                {activity.length > 0 ? (
                  <div className="activity-list">
                    {activity.map((item) => (
                      <div className="activity-item" key={item.id}>
                        <span>{item.time}</span>
                        <strong>{item.title}</strong>
                        {item.detail && <em>{item.detail}</em>}
                      </div>
                    ))}
                  </div>
                ) : (
                  <div className="inline-note">暂无连接事件</div>
                )}
              </div>
              <button className="secondary-action" onClick={onRefresh}>
                刷新状态
              </button>
            </div>
          )}

          {tab === "updates" && (
            <div className="stack">
              <InfoRow label="当前版本" value={formatVersion(diagnostics?.app_version) ?? "--"} />
              <div className="update-card">
                <div className="update-title">
                  {updateVersion ? `发现新版本 ${updateVersion}` : updateMessage ?? "自动检查已启用"}
                </div>
                {updateBody && <div className="update-note">{updateBody}</div>}
                {updateProgress && <div className="update-note">下载进度: {updateProgress}</div>}
              </div>
              <button className="secondary-action" disabled={updateBusy} onClick={onCheckUpdates}>
                {updateBusy ? "检查中..." : "检查更新"}
              </button>
              {updateVersion && (
                <button className="primary-action connect compact" disabled={updateBusy} onClick={onInstallUpdate}>
                  {updateBusy ? "更新中..." : "安装并重启"}
                </button>
              )}
            </div>
          )}

          {tab === "account" && (
            <div className="stack">
              <CurrentAccount username={currentUser} card />
              <AccessGroupList groups={accessGroups} />
              <label className="toggle-row">
                <span>
                  <strong>开机自启</strong>
                  <em>登录系统后自动启动易链并驻留托盘</em>
                </span>
                <input
                  type="checkbox"
                  checked={launchOnStartup}
                  disabled={startupBusy}
                  onChange={(event) => onToggleLaunchOnStartup(event.target.checked)}
                />
              </label>
              <button className="secondary-action" onClick={onChangePassword}>
                修改密码
              </button>
              <button className="secondary-action" disabled={busy} onClick={onLogout}>
                登出账号
              </button>
              <button className="secondary-action danger" onClick={onQuit}>
                退出 App
              </button>
            </div>
          )}
        </div>
      </aside>
    </>
  );
}

function LogViewer({ onClose }: { onClose: () => void }) {
  const [snapshot, setSnapshot] = useState<LogSnapshot | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [copyMessage, setCopyMessage] = useState<string | null>(null);
  const panelRef = useRef<HTMLElement | null>(null);
  const viewportRef = useRef<HTMLDivElement | null>(null);
  const followTailRef = useRef(true);
  const requestIdRef = useRef(0);
  const hasSnapshotRef = useRef(false);
  const pendingSnapshotRef = useRef<LogSnapshot | null>(null);
  const inFlightRef = useRef(false);
  const copyTimerRef = useRef<number | null>(null);

  const refreshLogs = useCallback(async () => {
    if (inFlightRef.current) return;
    inFlightRef.current = true;
    const requestId = ++requestIdRef.current;
    setLoading(true);
    try {
      const next = await readRecentLogs();
      if (requestId !== requestIdRef.current) return;
      if (!followTailRef.current && hasSnapshotRef.current) {
        pendingSnapshotRef.current = next;
      } else {
        pendingSnapshotRef.current = null;
        setSnapshot(next);
      }
      hasSnapshotRef.current = true;
      setError(null);
      window.requestAnimationFrame(() => {
        const viewport = viewportRef.current;
        if (viewport && followTailRef.current) {
          viewport.scrollTop = viewport.scrollHeight;
        }
      });
    } catch (reason) {
      if (requestId !== requestIdRef.current) return;
      setError(String(reason));
    } finally {
      inFlightRef.current = false;
      if (requestId === requestIdRef.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    let timer: number | null = null;
    const stopPolling = () => {
      if (timer !== null) window.clearInterval(timer);
      timer = null;
    };
    const syncPolling = () => {
      stopPolling();
      if (document.visibilityState !== "visible") return;
      void refreshLogs();
      timer = window.setInterval(() => void refreshLogs(), 2000);
    };
    syncPolling();
    document.addEventListener("visibilitychange", syncPolling);
    return () => {
      ++requestIdRef.current;
      stopPolling();
      document.removeEventListener("visibilitychange", syncPolling);
    };
  }, [refreshLogs]);

  useEffect(() => {
    panelRef.current?.focus();
    return () => {
      if (copyTimerRef.current !== null) window.clearTimeout(copyTimerRef.current);
    };
  }, []);

  const onScroll = () => {
    const viewport = viewportRef.current;
    if (!viewport) return;
    const wasFollowing = followTailRef.current;
    followTailRef.current =
      viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight < 28;
    if (!wasFollowing && followTailRef.current && pendingSnapshotRef.current) {
      const pending = pendingSnapshotRef.current;
      pendingSnapshotRef.current = null;
      setSnapshot(pending);
      window.requestAnimationFrame(() => {
        const current = viewportRef.current;
        if (current) current.scrollTop = current.scrollHeight;
      });
    }
  };

  const copyLogs = async () => {
    const content = snapshot?.content.trim();
    if (!content) return;
    try {
      await navigator.clipboard.writeText(content);
      setCopyMessage("已复制");
    } catch {
      setCopyMessage("复制失败");
    }
    if (copyTimerRef.current !== null) window.clearTimeout(copyTimerRef.current);
    copyTimerRef.current = window.setTimeout(() => {
      setCopyMessage(null);
      copyTimerRef.current = null;
    }, 1600);
  };

  const onDialogKeyDown = (event: React.KeyboardEvent<HTMLElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
      return;
    }
    if (event.key !== "Tab") return;
    const focusable = Array.from(
      panelRef.current?.querySelectorAll<HTMLElement>(
        'button:not([disabled]), [href], input:not([disabled]), [tabindex]:not([tabindex="-1"])',
      ) ?? [],
    );
    if (focusable.length === 0) {
      event.preventDefault();
      panelRef.current?.focus();
      return;
    }
    const first = focusable[0];
    const last = focusable[focusable.length - 1];
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  };

  return (
    <>
      <div className="scrim log-scrim" onClick={onClose} />
      <aside
        ref={panelRef}
        className="settings-panel log-panel"
        role="dialog"
        aria-modal="true"
        aria-label="详细日志"
        tabIndex={-1}
        onKeyDown={onDialogKeyDown}
      >
        <div className="panel-head">
          <div>
            <div className="panel-title">详细日志</div>
            <div className="panel-sub">每 2 秒自动刷新 · 最多 500 行 / 256 KiB</div>
          </div>
          <IconButton title="关闭日志" onClick={onClose}>
            <CloseIcon />
          </IconButton>
        </div>

        <div className="log-toolbar">
          <span className="log-status">
            {loading && !snapshot
              ? "正在读取..."
              : snapshot
                ? `${snapshot.line_count} 行${snapshot.truncated ? " · 已截断" : ""}`
                : "暂无快照"}
          </span>
          <div className="log-actions">
            {copyMessage && <span>{copyMessage}</span>}
            <button className="text-button" disabled={!snapshot?.content} onClick={copyLogs}>复制</button>
            <button className="text-button" disabled={loading} onClick={() => void refreshLogs()}>
              {loading ? "刷新中" : "刷新"}
            </button>
          </div>
        </div>

        {snapshot?.truncated && (
          <div className="notice log-notice">仅显示近期内容，更早日志已因安全读取上限省略。</div>
        )}
        {error && (
          <div className="inline-card error-card log-error" role="alert">
            <div className="inline-title">日志读取失败</div>
            <div className="inline-note">{error}</div>
            <button className="secondary-action compact" onClick={() => void refreshLogs()}>重试</button>
          </div>
        )}

        <div className="log-viewport" ref={viewportRef} onScroll={onScroll}>
          {snapshot?.content ? (
            <pre>{snapshot.content}</pre>
          ) : loading ? (
            <div className="log-empty">正在读取近期日志...</div>
          ) : (
            <div className="log-empty">暂无本地日志。连接后将在这里显示分阶段事件。</div>
          )}
        </div>
        <div className="panel-sub log-footnote">
          向上滚动时自动跟随会暂停；回到底部后继续跟随新日志。
        </div>
      </aside>
    </>
  );
}

function ChangePasswordSheet({
  onClose,
  onChanged,
}: {
  onClose: () => void;
  onChanged: () => void;
}) {
  const [cur, setCur] = useState("");
  const [next, setNext] = useState("");
  const [confirm, setConfirm] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  const strong = next.length >= 8 && /[a-zA-Z]/.test(next) && /[0-9]/.test(next);
  const valid = cur.length > 0 && strong && next === confirm;

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setErr(null);
    if (next !== confirm) {
      setErr("两次输入的新密码不一致");
      return;
    }
    setBusy(true);
    try {
      await changePassword(cur, next);
      void notify("密码已修改", "请用新密码重新登录");
      onChanged();
    } catch (e2) {
      setErr(String(e2));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <div className="scrim" onClick={() => !busy && onClose()} />
      <aside className="settings-panel password-panel" role="dialog" aria-label="修改密码">
        <div className="panel-head">
          <div>
            <div className="panel-title">修改密码</div>
            <div className="panel-sub">更新后需要重新登录</div>
          </div>
          <IconButton title="关闭" onClick={onClose} disabled={busy}>
            <CloseIcon />
          </IconButton>
        </div>
        <form className="form-stack" onSubmit={submit}>
          <Field label="当前密码">
            <input type="password" value={cur} autoFocus onChange={(e) => setCur(e.target.value)} />
          </Field>
          <Field label="新密码">
            <input type="password" value={next} onChange={(e) => setNext(e.target.value)} />
          </Field>
          <Field label="确认新密码">
            <input type="password" value={confirm} onChange={(e) => setConfirm(e.target.value)} />
          </Field>
          {!strong && next.length > 0 && <div className="form-note">至少 8 位,且同时包含字母和数字。</div>}
          {err && <div className="form-error">{err}</div>}
          <button type="submit" className="primary-action connect compact" disabled={busy || !valid}>
            {busy ? "提交中..." : "确认修改"}
          </button>
        </form>
      </aside>
    </>
  );
}

function LoginView({
  appVersion,
  onLoggedIn,
}: {
  appVersion: string | null;
  onLoggedIn: () => void;
}) {
  const [server, setServer] = useState("https://");
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [feishuBusy, setFeishuBusy] = useState(false);
  const [feishuEnabled, setFeishuEnabled] = useState(false);
  const [checkingFeishu, setCheckingFeishu] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  useEffect(() => {
    savedServer().then((s) => {
      if (s) setServer(s);
    });
  }, []);

  useEffect(() => {
    const normalized = server.trim();
    if (!normalized || normalized === "https://") {
      setFeishuEnabled(false);
      setCheckingFeishu(false);
      return;
    }
    setCheckingFeishu(true);
    let active = { current: true };
    const timer = window.setTimeout(() => {
      feishuLoginAvailable(normalized)
        .then((enabled) => active.current && setFeishuEnabled(enabled))
        .catch(() => active.current && setFeishuEnabled(false))
        .finally(() => active.current && setCheckingFeishu(false));
    }, 350);
    return () => {
      active.current = false;
      window.clearTimeout(timer);
    };
  }, [server]);

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (feishuBusy) return;
    setErr(null);
    setBusy(true);
    try {
      await login(server.trim(), username.trim(), password);
      onLoggedIn();
    } catch (e2) {
      setErr(String(e2));
    } finally {
      setBusy(false);
    }
  };

  const submitFeishu = async () => {
    setErr(null);
    setFeishuBusy(true);
    try {
      await feishuLogin(server.trim());
      onLoggedIn();
    } catch (e2) {
      setErr(String(e2));
    } finally {
      setFeishuBusy(false);
    }
  };

  return (
    <div className="app-shell auth-shell" data-state="disconnected" onMouseDownCapture={dragWindowFromHeader}>
      <header className="appbar">
        <Brand version={appVersion} />
        <WindowControls />
      </header>
      <main className="login-content">
        <div className="login-copy">
          <div className="login-title">登录客户端</div>
          <div className="login-sub">连接到你的安全接入控制面</div>
        </div>
        <form className="form-stack" onSubmit={submit}>
          <Field label="服务端地址">
            <input
              type="text"
              value={server}
              placeholder="https://access.example.com"
              autoCapitalize="off"
              autoCorrect="off"
              spellCheck={false}
              onChange={(e) => setServer(e.target.value)}
            />
          </Field>
          {server.trim().toLowerCase().startsWith("http://") && (
            <div role="status" className="http-warning">HTTP 会明文传输密码、令牌和密钥，请仅在可信网络中使用。</div>
          )}
          <Field label="用户名">
            <input
              type="text"
              value={username}
              placeholder="username"
              autoCapitalize="off"
              autoCorrect="off"
              spellCheck={false}
              onChange={(e) => setUsername(e.target.value)}
            />
          </Field>
          <Field label="密码">
            <input
              type="password"
              value={password}
              placeholder="password"
              onChange={(e) => setPassword(e.target.value)}
            />
          </Field>
          {err && <div className="form-error">{err}</div>}
          <button className="primary-action connect" disabled={busy || feishuBusy || !server || !username || !password}>
            {busy ? "登录中..." : "登录"}
          </button>
          <div className="login-divider"><span>或</span></div>
          <button
            type="button"
            className="secondary-action feishu-login"
            disabled={!feishuEnabled || checkingFeishu || feishuBusy || busy}
            onClick={submitFeishu}
          >
            {feishuBusy ? "等待浏览器授权..." : checkingFeishu ? "检查飞书登录..." : "使用飞书登录"}
          </button>
          {!checkingFeishu && !feishuEnabled && server.trim() !== "https://" && (
            <div className="form-note">此服务端未启用飞书登录，仍可使用账号密码。</div>
          )}
        </form>
      </main>
    </div>
  );
}

function Field({
  label,
  children,
}: {
  label: string;
  children: React.ReactNode;
}) {
  return (
    <label className="field">
      <span className="field-label">{label}</span>
      {children}
    </label>
  );
}

function IconButton({
  title,
  children,
  onClick,
  disabled,
  active,
}: {
  title: string;
  children: React.ReactNode;
  onClick: () => void;
  disabled?: boolean;
  active?: boolean;
}) {
  return (
    <button
      className={`icon-button${active ? " active" : ""}`}
      title={title}
      aria-label={title}
      disabled={disabled}
      onClick={onClick}
    >
      {children}
    </button>
  );
}

function SettingsIcon() {
  return (
    <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
      <path fill="currentColor" d="M19.4 13.5c.1-.5.1-1 .1-1.5s0-1-.1-1.5l2-1.5-2-3.4-2.4 1a8 8 0 0 0-2.6-1.5L14 2.5h-4l-.4 2.6A8 8 0 0 0 7 6.6l-2.4-1-2 3.4 2 1.5a9 9 0 0 0 0 3l-2 1.5 2 3.4 2.4-1a8 8 0 0 0 2.6 1.5l.4 2.6h4l.4-2.6a8 8 0 0 0 2.6-1.5l2.4 1 2-3.4zM12 15.5A3.5 3.5 0 1 1 12 8a3.5 3.5 0 0 1 0 7.5z" />
    </svg>
  );
}

function CloseIcon() {
  return (
    <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
      <path fill="currentColor" d="m6.4 5 12.6 12.6-1.4 1.4L5 6.4z" />
      <path fill="currentColor" d="M17.6 5 5 17.6 6.4 19 19 6.4z" />
    </svg>
  );
}

function MinimizeIcon() {
  return (
    <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
      <path fill="currentColor" d="M5 11h14v2H5z" />
    </svg>
  );
}
