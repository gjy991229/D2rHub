import { create } from "zustand";
import { invokeCommand } from "../platform/tauri";
import type { AccountMeta, WindowPositionPreset } from "./types";
import type { InternationalAccountRegion } from "../utils/regionPaths";
import { showToast } from "../components/ui/Toast";

export interface AccountListing {
  accounts: AccountMeta[];
  skipped: number;
}

// Mutation errors are independent: a failed rename must never look like a failed catalog read.
export type AccountReadIssue = "unavailable" | { skipped: number };

interface AccountsState {
  accounts: AccountMeta[];
  loading: boolean;
  error: string | null;
  readIssue: AccountReadIssue | null;

  loadAccounts: () => Promise<void>;
  createAccount: (nickname: string, authMode?: string, region?: string, token?: string, language?: string, voicelanguage?: string, allowPendingToken?: boolean, steamLogin?: string, steamPassword?: string) => Promise<string>;
  deleteAccount: (id: string) => Promise<void>;
  renameAccount: (id: string, newName: string) => Promise<boolean>;
  updateAccountPositions: (id: string, activePositionId: string | null, positionPresets: WindowPositionPreset[]) => Promise<boolean>;
  captureWindowPosition: (id: string, activate?: boolean) => Promise<AccountMeta | null>;
  updateAccountRegion: (id: string, region: InternationalAccountRegion) => Promise<void>;
  initializeBnetAccount: (id: string) => Promise<void>;
  reinitializeAccount: (id: string) => Promise<void>;
  updateAccount: (account: AccountMeta) => void;
  reorderAccounts: (orderedIds: string[]) => Promise<void>;
  markSettingsCustomized: (id: string) => Promise<void>;
}

let latestAccountRead = 0;

export const useAccounts = create<AccountsState>((set, get) => ({
  accounts: [],
  loading: false,
  error: null,
  readIssue: null,

  loadAccounts: async () => {
    const request = ++latestAccountRead;
    const before = get().accounts;
    set({ loading: true, error: null });
    try {
      const { accounts, skipped } = await invokeCommand<AccountListing>("list_accounts");
      if (request !== latestAccountRead) return;
      if (get().accounts === before) {
        set({ accounts, loading: false, readIssue: skipped ? { skipped } : null });
      } else set({ loading: false });
    } catch (e) {
      if (request === latestAccountRead) set({ error: String(e), loading: false, readIssue: "unavailable" });
    }
  },

  createAccount: async (nickname: string, authMode?: string, region?: string, token?: string, language?: string, voicelanguage?: string, allowPendingToken?: boolean, steamLogin?: string, steamPassword?: string) => {
    try {
      const id = await invokeCommand<string>("create_account", {
        nickname,
        authMode: authMode || null,
        ...(steamLogin ? { steamLogin, steamPassword } : {}),
        region: region || null,
        token: token || null,
        allowPendingToken: allowPendingToken || false,
        language: language || null,
        voicelanguage: voicelanguage || null
      });
      await get().loadAccounts();
      return id;
    } catch (e) {
      set({ error: String(e) });
      throw e;
    }
  },

  deleteAccount: async (id: string) => {
    try {
      await invokeCommand("delete_account", { accountId: id });
      await get().loadAccounts();
    } catch (e) {
      set({ error: String(e) });
      showToast("error", `删除账号失败: ${e}`);
    }
  },

  renameAccount: async (id: string, newName: string) => {
    try {
      await invokeCommand("rename_account", { accountId: id, newName });
      await get().loadAccounts();
      return true;
    } catch (e) {
      set({ error: String(e) });
      showToast("error", `重命名失败: ${e}`);
      return false;
    }
  },

  updateAccountPositions: async (id, activePositionId, positionPresets) => {
    try {
      await invokeCommand("update_account_positions", { accountId: id, activePositionId, positionPresets });
      await get().loadAccounts();
      return true;
    } catch (e) {
      set({ error: String(e) });
      showToast("error", `保存窗口位置失败: ${e}`);
      return false;
    }
  },

  updateAccountRegion: async (id: string, region: InternationalAccountRegion) => {
    set({ error: null });
    try {
      await invokeCommand("update_account_region", { accountId: id, region });
      set((state) => ({
        accounts: state.accounts.map((account) =>
          account.id === id ? { ...account, region } : account
        ),
      }));
    } catch (e) {
      set({ error: String(e) });
      throw e;
    }
  },

  captureWindowPosition: async (id, activate = true) => {
    try {
      const captured = await invokeCommand<AccountMeta>("capture_account_window_position", { accountId: id, activate });
      set(state => ({ accounts: state.accounts.map(account => account.id === id ? {
        ...account, window_x: captured.window_x, window_y: captured.window_y,
        position_presets: captured.position_presets, active_position_id: captured.active_position_id,
      } : account) }));
      return captured;
    } catch (error) {
      showToast("error", `存储当前位置失败：${error}`);
      return null;
    }
  },

  initializeBnetAccount: async (id: string) => {
    set({ error: null });
    try {
      await invokeCommand("initialize_bnet_account", { accountId: id });
      await get().loadAccounts();
    } catch (e) {
      set({ error: String(e) });
      throw e;
    }
  },

  reinitializeAccount: async (id: string) => {
    // 使用自身 store 的 error 状态标记进行中操作，不再耦合 useLaunch
    set({ error: null });
    try {
      await invokeCommand("reinitialize_account", { accountId: id });
      await get().loadAccounts();
    } catch (e) {
      set({ error: String(e) });
      showToast("error", `重置账号失败: ${e}`);
      throw e;
    }
  },

  updateAccount: (account: AccountMeta) => {
    set((state) => ({
      accounts: state.accounts.map((a) =>
        a.id === account.id ? account : a
      ),
    }));
  },

  reorderAccounts: async (orderedIds: string[]) => {
    try {
      await invokeCommand("reorder_accounts", { orderedIds });
      await get().loadAccounts();
    } catch (e) {
      set({ error: String(e) });
      showToast("error", `排序失败: ${e}`);
    }
  },

  markSettingsCustomized: async (id: string) => {
    try {
      await invokeCommand("mark_settings_customized", { accountId: id });
      await get().loadAccounts();
    } catch (e) {
      console.error("mark_settings_customized failed:", e);
    }
  },
}));
