import { create } from "zustand";
import { nextProgress } from "./launchProgress";
import { emitEvent, invokeCommand } from "../platform/tauri";
import type { LaunchAccountEntry, LaunchProgress, LaunchResult } from "./types";
import { showToast } from "../components/ui/Toast";
import { useGlobalConfig } from "./globalConfig";
import { flushAccountQuickSettings } from "../hooks/useAccountQuickSettings";

export interface LaunchLog extends LaunchProgress {
  timestamp: string;
}

export type RetryLaunch = (eligibleIds: string[]) => Promise<void>;

function applyProgress(state: LaunchState, event: LaunchProgress) {
  const previous = state.progress[event.account_id];
  const next = nextProgress(previous, event);
  return !next || next === previous ? state.progress : { ...state.progress, [event.account_id]: next };
}

interface LaunchState {
  launching: boolean;
  progress: Record<string, LaunchProgress>;
  results: LaunchResult[];
  retryFailed: RetryLaunch | null;
  error: string | null;
  logs: LaunchLog[];
  drawerOpen: boolean;

  startLaunch: (accountIds: string[]) => Promise<void>;
  startSavedScheme: (id: string, revision: number, accountIds?: string[], modChoices?: Record<string, string | null>) => Promise<void>;
  startSchemeLaunch: (entries: LaunchAccountEntry[]) => Promise<void>;
  startBattleNetOnly: (accountIds: string[]) => Promise<void>;
  cancelLaunch: () => Promise<void>;
  updateProgress: (p: LaunchProgress) => void;
  addProgressAndLog: (p: LaunchProgress) => void;
  reset: () => void;
  addLog: (entry: LaunchLog) => void;
  clearLogs: () => void;
  toggleDrawer: () => void;
}

export const useLaunch = create<LaunchState>((set, get) => {
  // Before dispatch there is no backend cancellation ticket for this launch.
  let preparing: { cancelled: boolean } | null = null;

  async function run(
    flushIds: string[] | null,
    request: () => Promise<LaunchResult[]>,
    failureMessage: string,
    notify: "warnings" | "all" | "none" = "warnings",
    retry?: RetryLaunch,
  ) {
    if (get().launching) return;
    const attempt = { cancelled: false };
    preparing = attempt;
    set({ launching: true, progress: {}, results: [], error: null, retryFailed: null });
    try {
      if (flushIds) await flushAccountQuickSettings(flushIds);
      if (preparing !== attempt) return;
      preparing = null;
      if (attempt.cancelled) {
        set({ launching: false });
        emitEvent("launch-ended", { success: false });
        return;
      }
      const results = await request();
      // A retry belongs only to this receipt. Keep the original launch mode and overrides,
      // intersecting the failures with a fresh list of stopped, available accounts.
      const failed = results.filter(result => !result.success).map(result => result.account_id);
      const retryFailed: RetryLaunch | null = retry && failed.length ? async eligible => {
        if (get().results !== results || get().launching) return;
        const ids = failed.filter(id => eligible.includes(id));
        if (ids.length) await retry(ids);
      } : null;
      set({ results, retryFailed, launching: false });
      for (const result of results) {
        if (result.error && (notify === "all" || (notify === "warnings" && result.success))) {
          showToast(result.success ? "warning" : "error", result.error);
        }
      }
      emitEvent("launch-ended", { success: results.every(result => result.success) });
    } catch (error) {
      if (preparing === attempt) preparing = null;
      set({ error: String(error), launching: false });
      showToast("error", failureMessage + "：" + String(error));
      emitEvent("launch-ended", { success: false });
    }
  }

  return {
    launching: false,
    progress: {},
    results: [],
    retryFailed: null,
    error: null,
    logs: [],
    drawerOpen: false,

    startLaunch: accountIds => run(
      accountIds,
      () => invokeCommand<LaunchResult[]>("launch_accounts", { accountIds }),
      "启动失败", "warnings", ids => get().startLaunch(ids),
    ),

    startSavedScheme: (id, revision, accountIds, modChoices) => run(
      accountIds ?? useGlobalConfig.getState().config?.launch_groups.find(group => group.id === id)?.account_ids ?? [],
      () => invokeCommand<LaunchResult[]>("launch_saved_scheme", { id, revision, accountIds, ...(modChoices ? { modChoices } : {}) }),
      "启动方案失败", "all",
      ids => get().startSavedScheme(id, revision, ids, modChoices && Object.fromEntries(
        Object.entries(modChoices).filter(([key]) => ids.includes(key)),
      )),
    ),

    startSchemeLaunch: entries => run(
      entries.map(entry => entry.account_id),
      () => invokeCommand<LaunchResult[]>("launch_accounts", { entries }),
      "启动方案失败", "warnings",
      ids => get().startSchemeLaunch(entries.filter(entry => ids.includes(entry.account_id))),
    ),

    startBattleNetOnly: accountIds => run(
      null,
      () => invokeCommand<LaunchResult[]>("launch_battle_net_only", { accountIds }),
      "启动战网失败", "none",
    ),

    cancelLaunch: async () => {
      if (preparing) {
        preparing.cancelled = true;
        return;
      }
      try {
        await invokeCommand("cancel_launch");
      } catch (error) {
        showToast("error", useGlobalConfig.getState().config?.app_language === "en-US"
          ? 'Could not cancel launch: ' + String(error)
          : '取消启动失败：' + String(error));
      }
    },

    updateProgress: event => set(state => ({ progress: applyProgress(state, event) })),

    addProgressAndLog: event => set(state => ({
      progress: applyProgress(state, event),
      logs: [...state.logs, { ...event, timestamp: new Date().toISOString() }].slice(-200),
    })),

    reset: () => {
      preparing = null;
      set({ launching: false, progress: {}, results: [], error: null, retryFailed: null });
    },

    addLog: (entry: LaunchLog) => {
      set((state) => ({ logs: [...state.logs, entry].slice(-200) }));
    },

    clearLogs: () => {
      set({ logs: [] });
    },

    toggleDrawer: () => {
      set((state) => ({ drawerOpen: !state.drawerOpen }));
    },
  };
});
