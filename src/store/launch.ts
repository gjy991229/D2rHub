import { create } from "zustand";
import { emitEvent, invokeCommand } from "../platform/tauri";
import type { LaunchAccountEntry, LaunchProgress, LaunchResult } from "./types";
import { showToast } from "../components/ui/Toast";
import { useGlobalConfig } from "./globalConfig";
import { flushAccountQuickSettings } from "../hooks/useAccountQuickSettings";

export interface LaunchLog {
  timestamp: string;
  account_id: string;
  step: string;
  status: string;
  message: string;
}

interface LaunchState {
  launching: boolean;
  progress: Record<string, LaunchProgress>;
  results: LaunchResult[];
  error: string | null;
  logs: LaunchLog[];
  drawerOpen: boolean;

  startLaunch: (accountIds: string[]) => Promise<void>;
  startSavedScheme: (id: string, revision: number, accountIds?: string[]) => Promise<void>;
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

export const useLaunch = create<LaunchState>((set, _get) => ({
  launching: false,
  progress: {},
  results: [],
  error: null,
  logs: [],
  drawerOpen: false,

  startLaunch: async (accountIds: string[]) => {
    set({ launching: true, progress: {}, results: [], error: null });
    try {
      await flushAccountQuickSettings(accountIds);
      const results = await invokeCommand<LaunchResult[]>("launch_accounts", {
        accountIds,
      });
      set({ results, launching: false });

      const hasFailed = results.some((r) => !r.success);
      results
        .filter((result) => result.success && result.error)
        .forEach((result) => showToast("warning", result.error as string));
      emitEvent("launch-ended", {
        success: !hasFailed,
      });
    } catch (e) {
      set({ error: String(e), launching: false });
      showToast("error", `启动失败: ${e}`);
      emitEvent("launch-ended", { success: false });
    }
  },

  startSavedScheme: async (id, revision, accountIds) => {
    set({ launching: true, progress: {}, results: [], error: null });
    try {
      const members = accountIds ?? useGlobalConfig.getState().config?.launch_groups.find(group => group.id === id)?.account_ids ?? [];
      await flushAccountQuickSettings(members);
      const results = await invokeCommand<LaunchResult[]>("launch_saved_scheme", { id, revision, accountIds });
      set({ results, launching: false });
      results.filter(result => result.error).forEach(result => showToast(result.success ? "warning" : "error", result.error!));
      emitEvent("launch-ended", { success: results.every(result => result.success) });
    } catch (error) {
      set({ error: String(error), launching: false });
      showToast("error", `启动方案失败: ${error}`);
      emitEvent("launch-ended", { success: false });
    }
  },

  startSchemeLaunch: async (entries: LaunchAccountEntry[]) => {
    set({ launching: true, progress: {}, results: [], error: null });
    try {
      await flushAccountQuickSettings(entries.map(entry => entry.account_id));
      const results = await invokeCommand<LaunchResult[]>("launch_accounts", { entries });
      set({ results, launching: false });

      const hasFailed = results.some((result) => !result.success);
      results
        .filter((result) => result.success && result.error)
        .forEach((result) => showToast("warning", result.error as string));
      emitEvent("launch-ended", {
        success: !hasFailed,
      });
    } catch (e) {
      set({ error: String(e), launching: false });
      showToast("error", `启动方案失败: ${e}`);
      emitEvent("launch-ended", { success: false });
    }
  },

  startBattleNetOnly: async (accountIds: string[]) => {
    set({ launching: true, progress: {}, results: [], error: null });
    try {
      const results = await invokeCommand<LaunchResult[]>("launch_battle_net_only", {
        accountIds,
      });
      set({ results, launching: false });

      const hasFailed = results.some((r) => !r.success);
      emitEvent("launch-ended", { success: !hasFailed });
    } catch (e) {
      set({ error: String(e), launching: false });
      showToast("error", `启动战网失败: ${e}`);
      emitEvent("launch-ended", { success: false });
    }
  },

  cancelLaunch: async () => {
    try {
      await invokeCommand("cancel_launch");
    } catch {}
  },

  updateProgress: (p: LaunchProgress) => {
    set((state) => ({
      progress: { ...state.progress, [p.account_id]: p },
    }));
  },

  addProgressAndLog: (payload: LaunchProgress) => {
    set((state) => {
      const newLogs = [
        ...state.logs,
        {
          timestamp: new Date().toISOString(),
          account_id: payload.account_id,
          step: payload.step,
          status: payload.status,
          message: payload.message,
        },
      ];
      return {
        progress: {
          ...state.progress,
          [payload.account_id]: payload,
        },
        logs: newLogs.length > 200 ? newLogs.slice(-200) : newLogs,
      };
    });
  },

  reset: () => {
    set({ launching: false, progress: {}, results: [], error: null });
  },

  addLog: (entry: LaunchLog) => {
    set((state) => ({ logs: [...state.logs, entry] }));
  },

  clearLogs: () => {
    set({ logs: [] });
  },

  toggleDrawer: () => {
    set((state) => ({ drawerOpen: !state.drawerOpen }));
  },
}));
