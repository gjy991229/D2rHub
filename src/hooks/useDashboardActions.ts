import { useRef, useState } from "react";
import { useAccountBatch, refreshBatchRunning } from "./useAccountBatch";
import { useLaunchSchemeShortcut } from "./useLaunchSchemeShortcut";
import { useAccounts } from "../store/accounts";
import { useGlobalConfig } from "../store/globalConfig";
import { useLaunch } from "../store/launch";
import { sortAccountsByCardOrder } from "../utils/accountOrder";
import { invokeCommand } from "../platform/tauri";
import { showToast } from "../components/ui/Toast";

interface Options {
  active: boolean;
  mini: boolean;
  suspended: boolean;
  schemeBusy: boolean;
}

export function useDashboardActions({ active, mini, suspended, schemeBusy }: Options) {
  const accounts = useAccounts(state => state.accounts);
  const { config, saving: configSaving } = useGlobalConfig();
  const launching = useLaunch(state => state.launching);
  const startLaunch = useLaunch(state => state.startLaunch);
  const startBattleNetOnly = useLaunch(state => state.startBattleNetOnly);
  const [showKillConfirm, setShowKillConfirm] = useState(false);
  const [killing, setKilling] = useState(false);
  const [dispatchingBatch, setDispatchingBatch] = useState(false);
  const [killTargets, setKillTargets] = useState<string[] | null>(null);
  const batchLock = useRef(false);
  const batch = useAccountBatch(
    active && !mini && accounts.length > 0,
    suspended, config, launching || killing || dispatchingBatch,
  );
  const schemeShortcutEnabled = useRef(false);
  schemeShortcutEnabled.current = active && !suspended && !schemeBusy && !showKillConfirm;
  useLaunchSchemeShortcut(
    schemeShortcutEnabled.current,
    async group => {
      if (batchLock.current) return;
      batchLock.current = true;
      setDispatchingBatch(true);
      try {
        const settings = useGlobalConfig.getState();
        if (!schemeShortcutEnabled.current || settings.initialLoading || settings.saving || settings.restarting
          || useLaunch.getState().launching) return;
        const current = settings.config?.launch_groups.find(saved => saved.id === group.id);
        if (!current) return;
        batch.clear();
        await useLaunch.getState().startSavedScheme(current.id, current.revision ?? 0);
      } finally {
        setDispatchingBatch(false);
        batchLock.current = false;
        await batch.refresh();
      }
    },
  );
  const startDashboardLaunch = async (requestedIds: string[], dispatch = startLaunch) => {
    if (batchLock.current || launching || configSaving || showKillConfirm) return;
    batchLock.current = true;
    setDispatchingBatch(true);
    try {
      const running = await refreshBatchRunning();
      const requested = new Set(requestedIds);
      const ids = sortAccountsByCardOrder(useAccounts.getState().accounts)
        .filter(account => requested.has(account.id) && !running.has(account.id)).map(account => account.id);
      if (!ids.length) { batch.clear(); showToast("info", "所选账号已经运行或已移除"); return; }
      batch.clear();
      await dispatch(ids);
    } catch (error) { showToast("error", `未启动：${error}`); }
    finally {
      setDispatchingBatch(false);
      batchLock.current = false;
      await batch.refresh();
    }
  };

  function requestClose(targets: string[] | null) {
    if (batchLock.current || launching) return;
    setKillTargets(targets);
    setShowKillConfirm(true);
  }

  async function openBattleNet(id: string) {
    if (batch.selection.mode || batchLock.current || launching || configSaving || showKillConfirm) return;
    batchLock.current = true;
    try {
      await startBattleNetOnly([id]);
    } finally {
      batchLock.current = false;
      await batch.refresh();
    }
  }

  const handleKillAllD2R = async () => {
    if (!showKillConfirm || batchLock.current || launching) return;
    batchLock.current = true;
    setKilling(true);
    try {
      if (killTargets !== null) {
        const running = await refreshBatchRunning();
        const ids = killTargets.filter(id => running.has(id));
        const results = ids.length ? await invokeCommand<{ account_id: string; error: string | null }[]>("close_selected_accounts", { accountIds: ids }) : [];
        const failures = results.filter(result => result.error);
        batch.setSelection(failures.length ? { mode: "close", ids: failures.map(result => result.account_id) } : { mode: null, ids: [] });
        if (failures.length) showToast("error", failures.map(result => `${accounts.find(a => a.id === result.account_id)?.display_name || result.account_id}：${result.error}`).join("；"));
        else showToast("success", `已关闭选中的 ${killTargets.length} 个账号（已退出的账号自动跳过）`);
      } else {
        await invokeCommand("kill_all_d2r_processes");
        showToast("success", "清理完成，所有暗黑2进程已关闭。");
      }
      setShowKillConfirm(false);
      await batch.refresh();
    } catch (e) {
      showToast("error", `关闭进程失败: ${e}`);
    } finally {
      setKilling(false);
      batchLock.current = false;
    }
  };

  return {
    batch, killing, dispatchingBatch, killTargets, showKillConfirm,
    startDashboardLaunch, handleKillAllD2R, openBattleNet,
    requestDashboardClose: () => requestClose(batch.selection.mode === "close" ? [...batch.selection.ids] : null),
    requestCloseAll: () => requestClose(null),
    dismissClose: () => { if (!killing) setShowKillConfirm(false); },
  };
}
