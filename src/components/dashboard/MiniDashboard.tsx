import { useEffect, useId, useMemo, useRef, useState } from "react";
import { AlertCircle, ChevronDown, Focus, ListChecks, LoaderCircle, Maximize2, Minus, MoreHorizontal, Pin, Play, Settings, Users, RotateCcw, Square, Check } from "lucide-react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { invokeCommand } from "../../platform/tauri";
import { useAccounts } from "../../store/accounts";
import { useGlobalConfig } from "../../store/globalConfig";
import { useLaunch } from "../../store/launch";
import type { AccountMeta, ModCapsulePool } from "../../store/types";
import { sortAccountsByCardOrder } from "../../utils/accountOrder";
import { accountRegionLabel, requiresTokenMigration } from "../../utils/regionPaths";
import { capsulePickerLabels, compatibleCapsulesForAccount } from "../../features/modCapsules/model";
import { launchModLabel, inspectLaunchGroup, launchGroupAccountIds, launchGroupIssueDetails } from "../../utils/launchGroups";
import { optionalFeaturesAreAvailable } from "../../features/profile/featureProfile";
import { roomAutomationGateway } from "../../features/roomAutomation/gateway";
import type { RoomAutomationWorkflowStatus } from "../../features/roomAutomation/types";
import { showToast } from "../ui/Toast";
import "../../styles/miniMode.css";

interface MiniDashboardProps {
  busy: boolean;
  modCapsulePool?: ModCapsulePool | null;
  onAssign?: (accountId: string, capsuleId: string | null) => Promise<ModCapsulePool | null>;
  onRefresh?: () => Promise<unknown>;
  assigning?: boolean;
  onResize?: (rows: number, extra: number) => void;
  pinned: boolean;
  onPin: () => Promise<void>;
  onExpand: () => Promise<boolean>;
  onConfigure: (account?: AccountMeta) => void;
  onManageGroups: () => void;
  onTasks: () => void;
  onKillAll: () => void;
  onAddAccount: () => void;
  onRoomAutomation: () => void;
}

const regionLabels: Record<string, string> = { "国服": "CN", "亚服": "Asia", "美服": "Americas", "欧服": "Europe" };
let runningRefresh: Promise<Set<string>> | null = null;
function refreshRunning(): Promise<Set<string>> {
  if (runningRefresh) return runningRefresh;
  runningRefresh = invokeCommand<string[]>("refresh_account_running_state").then(values => {
    const ids = new Set(values);
    useAccounts.setState(state => {
      let changed = false;
      const accounts = state.accounts.map(account => {
        const running = ids.has(account.id);
        if (account.is_running === running) return account;
        changed = true;
        return { ...account, is_running: running };
      });
      return changed ? { accounts } : state;
    });
    return ids;
  }).finally(() => { runningRefresh = null; });
  return runningRefresh;
}

export function MiniDashboard(props: MiniDashboardProps) {
  const { accounts, loading: accountsLoading, readIssue, loadAccounts } = useAccounts();
  const { config, saving } = useGlobalConfig();
  const launch = useLaunch();
  const english = config?.app_language === "en-US";
  const copy = (zh: string, en: string) => english ? en : zh;
  const [groupId, setGroupId] = useState(() => {
    try { return localStorage.getItem("d2rhub-mini-launch-group") || ""; } catch { return ""; }
  });
  const [menuOpen, setMenuOpen] = useState(false);
  const [dispatching, setDispatching] = useState(false);
  const [refreshError, setRefreshError] = useState<string | null>(null);
  const [room, setRoom] = useState<RoomAutomationWorkflowStatus | null>(null);
  const actionLock = useRef(false);
  const menuRef = useRef<HTMLDivElement>(null);
  const menuButton = useRef<HTMLButtonElement>(null);
  const menuId = useId();
  const groups = config?.launch_groups ?? [];
  const group = groups.find(item => item.id === groupId);
  // Pending choices are keyed by account, never by row order.
  const [temporary, setTemporary] = useState<Map<string, string | null>>(new Map());
  const scopeKey = JSON.stringify([group?.id, group?.revision ?? 0]);
  // Changing schemes or their saved revisions invalidates all pending selections.
  useEffect(() => { setTemporary(new Map()); }, [scopeKey]);
  const choices = (id: string) => compatibleCapsulesForAccount(props.modCapsulePool ?? null, id)
    .filter(item => !item.requires_unpack && !item.unpack_recovery_required);
  const pickerLabels = useMemo(() => capsulePickerLabels((props.modCapsulePool?.capsules ?? [])
    .filter(item => item.ready && !item.requires_unpack && !item.unpack_recovery_required), english),
  [props.modCapsulePool, english]);
  const effectiveArgs = (id: string, fallback: string) => {
    if (!temporary.has(id)) return fallback;
    const selected = temporary.get(id);
    return selected === null ? "" : choices(id).find(c => c.id === selected)?.launch_arguments ?? fallback;
  };
  useEffect(() => {
    if (!props.modCapsulePool) return;
    setTemporary(previous => {
      const valid = new Map([...previous].filter(([id, value]) => value === null ||
        compatibleCapsulesForAccount(props.modCapsulePool ?? null, id).some(item => item.id === value && !item.requires_unpack && !item.unpack_recovery_required)));
      return valid.size === previous.size ? previous : valid;
    });
  }, [props.modCapsulePool]);
  const preview = group && { ...group, members: group.members?.map(m => ({ ...m,
    mod_args: effectiveArgs(m.account_id, m.mod_args ?? "") })) };
  const availability = preview ? inspectLaunchGroup(preview, accounts, config, props.modCapsulePool) : null;
  const members = group ? new Set(launchGroupAccountIds(group)) : null;
  const visible = sortAccountsByCardOrder(accounts).filter(account => !members || members.has(account.id));
  const eligible = (account: AccountMeta) => account.initialized
    && !requiresTokenMigration(account.auth_mode, account.region, config);
  const remaining = visible.filter(account => eligible(account) && !account.is_running);
  const allRunning = visible.length > 0 && visible.every(account => account.is_running);
  const locked = props.busy || !!props.assigning || saving || dispatching || launch.launching;
  const roomInstalled = optionalFeaturesAreAvailable(config)
    && config?.installed_optional_modules?.includes("room-automation") === true;
  const statsInstalled = optionalFeaturesAreAvailable(config)
    && config?.installed_optional_modules?.includes("automation") === true;

  const resize = props.onResize;
  const extra = (refreshError ? 24 : 0) + (availability?.issues.length ? 24 : 0) + (readIssue ? 24 : 0);
  useEffect(() => {
    if (!props.busy) resize?.(visible.length, extra);
  }, [resize, props.busy, visible.length, extra]);
  useEffect(() => {
    if (!props.modCapsulePool && props.onRefresh) void props.onRefresh();
  }, [props.onRefresh, props.modCapsulePool]);

  useEffect(() => {
    let disposed = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      try {
        if (await getCurrentWindow().isVisible()) {
          await refreshRunning();
          if (!disposed) setRefreshError(null);
        }
      } catch (error) { if (!disposed) setRefreshError(String(error)); }
      if (!disposed) timer = setTimeout(() => { void poll(); }, 2500);
    };
    void poll();
    return () => { disposed = true; clearTimeout(timer); };
  }, []);

  useEffect(() => {
    if (!roomInstalled) { setRoom(null); return; }
    let disposed = false;
    let stop: (() => void) | undefined;
    void roomAutomationGateway.startSync({
      onConfig: () => {},
      onStatus: status => { if (!disposed) setRoom(status); },
    }).then(unlisten => { if (disposed) unlisten(); else stop = unlisten; })
      .catch(error => { if (!disposed) console.error("Mini room status:", error); });
    return () => { disposed = true; stop?.(); };
  }, [roomInstalled]);

  useEffect(() => {
    if (!menuOpen) return;
    menuRef.current?.querySelector<HTMLButtonElement>("button")?.focus();
    const pointer = (event: PointerEvent) => {
      if (event.target instanceof Node && !menuRef.current?.contains(event.target)
        && !menuButton.current?.contains(event.target)) setMenuOpen(false);
    };
    const key = (event: KeyboardEvent) => {
      if (event.key === "Escape") { setMenuOpen(false); menuButton.current?.focus(); }
    };
    document.addEventListener("pointerdown", pointer);
    document.addEventListener("keydown", key);
    return () => { document.removeEventListener("pointerdown", pointer); document.removeEventListener("keydown", key); };
  }, [menuOpen]);

  const run = async (action: () => Promise<unknown>) => {
    try { await action(); }
    catch (error) { showToast("error", String(error)); }
  };

  const start = (accountId?: string) => run(async () => {
    if (actionLock.current || useLaunch.getState().launching || saving) return;
    actionLock.current = true;
    setDispatching(true);
    try {
      const running = await refreshRunning();
      if (useLaunch.getState().launching || useGlobalConfig.getState().saving) return;
      const latest = useAccounts.getState().accounts;
      const currentConfig = useGlobalConfig.getState().config;
      const selected = group ? currentConfig?.launch_groups.find(item => item.id === group.id) : null;
      if (group && !selected) throw new Error(copy("启动方案已删除，请重新选择", "This scheme was removed. Select another."));
      const ids = new Set(visible.filter(account => !accountId || account.id === accountId).map(account => account.id));
      const targets = sortAccountsByCardOrder(latest).filter(account => ids.has(account.id) && !running.has(account.id)
        && account.initialized && !requiresTokenMigration(account.auth_mode, account.region, currentConfig));
      if (!targets.length) return;
      // A selected scheme always supplies its overrides, including single-row launches.
      if (selected) {
        if (selected.revision !== group?.revision) throw new Error(copy("方案已修改，请重试", "Scheme changed. Try again."));
        const inspected = inspectLaunchGroup(preview ?? selected, latest, currentConfig, props.modCapsulePool);
        if (!inspected.can_launch) throw new Error(launchGroupIssueDetails(inspected.issues));
        const ids = targets.map(account => account.id);
        const overrides = Object.fromEntries(ids.filter(id => temporary.has(id)).map(id => [id, temporary.get(id)!]));
        const hasOverrides = Object.keys(overrides).length > 0;
        if (hasOverrides) setTemporary(previous => {
          const next = new Map(previous);
          ids.forEach(id => next.delete(id));
          return next;
        });
        await useLaunch.getState().startSavedScheme(selected.id, selected.revision ?? 0, ids,
          hasOverrides ? overrides : undefined);
      } else await useLaunch.getState().startLaunch(targets.map(account => account.id));
      await refreshRunning();
    } finally { actionLock.current = false; setDispatching(false); }
  });

  const fullAction = (action: () => void) => {
    setMenuOpen(false);
    void run(async () => { if (await props.onExpand()) action(); });
  };
  const activeProgress = Object.values(launch.progress).find(progress => progress.status === "running");
  const failures = new Map<string, string>();
  for (const log of launch.logs) {
    if (log.step === "window" || (log.step === "queue" && log.status === "warning")) continue;
    if (log.status === "error") failures.set(log.account_id, log.message);
    else failures.delete(log.account_id);
  }
  for (const result of launch.results) {
    if (!result.success) failures.set(result.account_id, result.error || copy("启动失败", "Launch failed"));
  }
  const roomOwnsFooter = !launch.launching && !launch.error && !failures.size
    && (room?.running || room?.phase === "error");
  const activeName = accounts.find(account => account.id === activeProgress?.account_id)?.display_name;
  const footer = launch.launching
    ? `${activeName || copy("正在启动", "Launching")} · ${activeProgress?.message || copy("准备中", "Preparing")}`
    : launch.error || (failures.size ? copy(`${failures.size} 个账号启动失败 · 查看详情`, `${failures.size} launches failed · Details`)
      : room?.running ? copy("自动跟房进行中", "Room automation running")
      : room?.phase === "error" ? copy("自动跟房失败 · 查看详情", "Room automation failed · Details")
      : copy("任务空闲", "No active tasks"));

  return <section className="mini-dashboard" data-i18n-skip aria-label={copy("迷你模式", "Mini mode")}>
    <header className="mini-titlebar" data-tauri-drag-region>
      <img src="/logo.png" draggable={false} alt="D2RHub" title={footer} onDoubleClick={() => void run(props.onExpand)} />
      <div className="mini-scope"><select aria-label={copy("账号范围与启动方案", "Account scope and launch scheme")} value={group?.id || ""} disabled={locked} onChange={event => {
        setGroupId(event.target.value);
        setTemporary(new Map());
        try { localStorage.setItem("d2rhub-mini-launch-group", event.target.value); } catch { /* Optional preference. */ }
      }}><option value="">{copy("全部账号", "All accounts")}</option>{groups.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}</select><ChevronDown /></div>
      <div className="mini-grip" data-tauri-drag-region />
      {launch.launching ? <button className="mini-bulk cancel" onClick={() => void launch.cancelLaunch()}><Square />{copy("取消", "Stop")}</button>
        : <button className="mini-bulk" title={footer} disabled={locked || !remaining.length || availability?.can_launch === false} onClick={() => void start()}>{allRunning ? <><Check />{copy("已启动", "Running")}</> : <><Play />{copy("启动", "Start")} {remaining.length}</>}</button>}
      <button className="mini-tool" disabled={props.busy} aria-pressed={props.pinned} title={copy("窗口置顶", "Always on top")} aria-label={copy("窗口置顶", "Always on top")} onClick={() => void run(props.onPin)}><Pin /></button>
      <button ref={menuButton} className="mini-tool" aria-label={copy("更多操作", "More actions")} aria-haspopup="menu" aria-expanded={menuOpen} aria-controls={menuOpen ? menuId : undefined} onClick={() => setMenuOpen(value => !value)} onKeyDown={event => {
        if (event.key === "ArrowDown" || event.key === "ArrowUp") { event.preventDefault(); setMenuOpen(true); }
      }}><MoreHorizontal size={19} /></button>
      <button className="mini-tool" title={copy("最小化到托盘", "Hide to tray")} aria-label={copy("最小化到托盘", "Hide to tray")} onClick={() => void run(() => invokeCommand("hide_main_window"))}><Minus /></button>
    </header>
      {menuOpen && <div ref={menuRef} id={menuId} role="menu" className="mini-more-menu" aria-label={copy("更多操作", "More actions")} onKeyDown={event => {
        if (event.key === "Tab") { setMenuOpen(false); menuButton.current?.focus(); return; }
        const items = Array.from(menuRef.current?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]:not(:disabled)') ?? []);
        const current = items.indexOf(document.activeElement as HTMLButtonElement);
        const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1
          : event.key === "ArrowDown" ? (current + 1) % items.length
          : event.key === "ArrowUp" ? (current - 1 + items.length) % items.length : null;
        if (next !== null && items.length) { event.preventDefault(); items[next].focus(); }
      }}>
        <button role="menuitem" onClick={() => fullAction(() => props.onConfigure())}><Settings size={14} />{copy("打开设置", "Settings")}</button>
        <button role="menuitem" disabled={props.busy} onClick={() => { setMenuOpen(false); void run(props.onExpand); }}><Maximize2 />{copy("恢复完整模式", "Full mode")}</button>
        <button role="menuitem" title={footer} onClick={() => fullAction(roomOwnsFooter ? props.onRoomAutomation : props.onTasks)}><ListChecks /><span>{footer}</span></button>
        <button role="menuitem" onClick={() => fullAction(props.onManageGroups)}>{copy("管理启动方案", "Manage schemes")}</button>
        <button role="menuitem" onClick={() => fullAction(props.onAddAccount)}>{copy("添加账号", "Add account")}</button>
        {roomInstalled && <button role="menuitem" onClick={() => fullAction(props.onRoomAutomation)}>{copy("自动跟房", "Room automation")}</button>}
        {statsInstalled && <button role="menuitem" onClick={() => { setMenuOpen(false); void run(() => invokeCommand("open_stats_page")); }}>{copy("查看统计", "Statistics")}</button>}
        <button role="menuitem" className="mini-danger" onClick={() => fullAction(props.onKillAll)}>{copy("关闭全部…", "Close all…")}</button>
      </div>}
    {!menuOpen && <span className="mini-announcement" role="status">{footer}</span>}
    {readIssue && <button className="mini-notice" disabled={accountsLoading} onClick={() => void loadAccounts()}>
      <AlertCircle size={14} />
      {readIssue === "unavailable" ? copy("账号读取失败，点击重试", "Accounts unavailable · Retry")
        : copy(`${readIssue.skipped} 条账号记录未读取，点击重试`, `${readIssue.skipped} entries unreadable · Retry`)}
    </button>}
    {refreshError && <button className="mini-notice" title={refreshError} onClick={() => void run(async () => { await refreshRunning(); setRefreshError(null); })}><AlertCircle size={14} />{copy("状态刷新失败，点击重试", "Status unavailable · Retry")}</button>}
    {availability && availability.issues.length > 0 && <button className="mini-notice" title={launchGroupIssueDetails(availability.issues)} onClick={() => fullAction(props.onManageGroups)}><AlertCircle size={14} />{copy("方案配置不完整，点击处理", "Scheme needs attention · Edit")}</button>}
    <div className="mini-account-list">
      {!visible.length && !readIssue && (accountsLoading
        ? <span role="status">{copy("正在读取账号", "Loading accounts")}</span>
        : <button className="mini-empty" onClick={() => fullAction(props.onAddAccount)}><Users />{copy("添加账号", "Add account")}</button>)}
      {visible.map(account => {
        const needsConfig = !eligible(account);
        const progress = launch.progress[account.id];
        const active = launch.launching && progress && progress.step !== "done" && progress.status !== "error";
        const failure = failures.get(account.id);
        const status = active ? progress.message : account.is_running ? copy("运行中", "Running")
          : needsConfig ? copy("待配置", "Needs setup") : failure ? copy("启动失败", "Launch failed") : copy("未运行", "Stopped");
        const label = active ? copy("启动中", "Starting") : account.is_running ? copy("切回", "Switch")
          : needsConfig ? copy("配置", "Setup") : failure ? copy("重试", "Retry") : copy("启动", "Start");
        const id = account.id;
        const options = choices(id);
        const member = group?.members?.find(m => m.account_id === id);
        const saved = group ? member?.mod_args ?? "" : account.mod_args ?? "";
        const args = effectiveArgs(id, saved);
        const original = copy("原版", "Original");
        const temporaryChoice = !!group && temporary.has(id);
        const current = options.find(c => c.launch_arguments.trim() === args.trim());
        const savedChoice = temporaryChoice ? options.find(c => c.launch_arguments.trim() === saved.trim()) : undefined;
        const mod = (current && pickerLabels.get(current.id)) ?? launchModLabel(args, original);
        const region = accountRegionLabel(account.region);
        const name = account.display_name || id;
        const disabled = props.busy || active || (!account.is_running && !needsConfig && (locked || availability?.can_launch === false));
        return <article key={id} className="mini-account" data-state={active ? "busy" : account.is_running ? "running" : needsConfig ? "warning" : failure ? "error" : "idle"}>
          <div className="mini-name" title={name + " · " + status}><span className="mini-dot" aria-label={status} role="img" /><strong>{name}</strong></div>
          <span className="mini-region" title={english ? regionLabels[region] : region}>{english ? ({ "国服": "CN", "亚服": "AS", "美服": "US", "欧服": "EU" }[region] ?? region) : region}</span>
          <div className="mini-mod" data-once={temporaryChoice}>
            <select aria-label={name + (group ? copy(" 本次启动 Mod", " Mod for this launch") : copy(" 默认 Mod", " Default Mod"))}
              title={mod + " · " + (group ? copy("仅本次启动，不修改方案", "One launch only") : copy("账号默认 Mod", "Account default"))}
              value={current?.id ?? (args.trim() ? "__current" : "")} disabled={locked}
              onChange={e => {
                const value = e.target.value;
                if (group) {
                  setTemporary(old => {
                    const next = new Map(old);
                    if (value === "__saved" || (options.find(c => c.id === value)?.launch_arguments ?? "").trim() === saved.trim()) next.delete(id);
                    else next.set(id, value || null);
                    return next;
                  });
                } else if (props.onAssign) void run(async () => {
                  if (!await props.onAssign!(id, value || null)) throw new Error(copy("切换 Mod 失败，请刷新后重试", "Mod assignment failed. Refresh and retry."));
                });
              }}>
              {temporaryChoice && <option value="__saved">{copy("恢复方案", "Restore scheme")} · {(savedChoice && pickerLabels.get(savedChoice.id)) ?? launchModLabel(saved, original)}</option>}
              {!current && !!args.trim() && <option value="__current" disabled>{mod}</option>}
              <option value="">{original}</option>
              {options.map(c => <option key={c.id} value={c.id} title={c.launch_arguments}>{pickerLabels.get(c.id) ?? launchModLabel(c.launch_arguments, c.name)}</option>)}
            </select><ChevronDown />
          </div>
          <button className="mini-tool mini-account-action" title={label + " · " + name} disabled={disabled}
            aria-label={`${label} ${account.display_name || account.id}`} onClick={() => {
              if (account.is_running) void run(async () => { await invokeCommand("focus_game_window", { accountId: account.id }); });
              else if (needsConfig) fullAction(() => props.onConfigure(account));
              else void start(account.id);
            }}>{active ? <LoaderCircle /> : account.is_running ? <Focus /> : needsConfig ? <Settings /> : failure ? <RotateCcw /> : <Play />}</button>
        </article>;
      })}
    </div>
  </section>;
}
