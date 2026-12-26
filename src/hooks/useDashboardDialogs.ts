import { useCallback, useEffect, useState } from "react";
import type { AccountMeta } from "../store/types";
import { listenEvent } from "../platform/tauri";
import { showToast } from "../components/ui/Toast";

type AccountDialog = { mode: "create" } | { mode: "token" | "reinitialize"; account: AccountMeta };

export function useDashboardDialogs(petModuleAvailable: boolean) {
  const [account, setAccount] = useState<AccountDialog | null>(null);
  const [settings, setSettings] = useState({
    open: false, tab: null as string | null, accountId: null as string | null, revision: 0,
  });
  const openSettings = useCallback((tab: string | null = null, accountId: string | null = null) => {
    setSettings(current => ({ open: true, tab, accountId, revision: current.revision + 1 }));
  }, []);
  const closeSettings = useCallback(() => setSettings(current => ({ ...current, open: false })), []);

  useEffect(() => {
    if (!petModuleAvailable) return;
    let cancelled = false;
    const listener = listenEvent("pet-open-wardrobe", () => {
      if (!cancelled) openSettings("pet");
    });
    void listener.catch(error => {
      if (!cancelled) showToast("error", String(error));
    });
    return () => { cancelled = true; void listener.then(unlisten => unlisten()).catch(() => {}); };
  }, [petModuleAvailable, openSettings]);

  return {
    settings, openSettings, closeSettings,
    openModManager: (action?: "add", edition?: string | null) =>
      openSettings(action === "add" ? `mod-processing:add:${edition ?? ""}`
        : edition ? `mod-processing:library:${edition}` : "mod-processing"),
    showInit: account !== null,
    tokenUpdateAccount: account?.mode === "token" ? account.account : null,
    reinitializeAccount: account?.mode === "reinitialize" ? account.account : null,
    openCreate: () => setAccount({ mode: "create" }),
    openToken: (account: AccountMeta) => setAccount({ mode: "token", account }),
    openReinitialize: (account: AccountMeta) => setAccount({ mode: "reinitialize", account }),
    closeAccount: () => setAccount(null),
  };
}
