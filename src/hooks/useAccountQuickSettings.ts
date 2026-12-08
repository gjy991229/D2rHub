import { useCallback, useEffect, useRef, useState } from "react";
import { emitEvent, invokeCommand, listenEvent } from "../platform/tauri";

import { useAccounts } from "../store/accounts";
import { showToast } from "../components/ui/Toast";
import { readFramerateCap } from "../utils/gameSettings";

export interface AccountQuickSettings {
  resolution: string;
  fps: number;
}

const DEFAULT_SETTINGS: AccountQuickSettings = {
  resolution: "1280x720",
  fps: 30,
};

type SettingsPatch = Partial<AccountQuickSettings>;
type SettingsSubscriber = () => void;

const settingsSubscribers = new Map<string, Set<SettingsSubscriber>>();
const settingsFlushers = new Map<string, () => Promise<void>>();
export async function flushAccountQuickSettings(accountIds: string[]): Promise<void> {
  await Promise.all(accountIds.map(async id => {
    try {
      await settingsFlushers.get(id)?.();
    } catch (error) {
      const name = useAccounts.getState().accounts.find(account => account.id === id)?.display_name || id;
      showToast("warning", `${name} 的画质修改未保存，使用上次保存的设置继续启动：${error}`);
    }
  }));
}
let settingsListenerPromise: Promise<void> | null = null;

function ensureSettingsListener(): void {
  if (settingsListenerPromise) return;

  settingsListenerPromise = listenEvent<{ accountId: string }>(
    "account-settings-updated",
    (event) => {
      settingsSubscribers.get(event.payload.accountId)?.forEach((subscriber) => subscriber());
    },
  ).then(() => undefined).catch((error) => {
    settingsListenerPromise = null;
    console.warn("Failed to subscribe to account settings updates", error);
  });
}

function subscribeToSettings(accountId: string, subscriber: SettingsSubscriber): () => void {
  const subscribers = settingsSubscribers.get(accountId) ?? new Set<SettingsSubscriber>();
  subscribers.add(subscriber);
  settingsSubscribers.set(accountId, subscribers);
  ensureSettingsListener();

  return () => {
    subscribers.delete(subscriber);
    if (subscribers.size === 0) settingsSubscribers.delete(accountId);
  };
}

function parseSettings(raw: Record<string, unknown>): AccountQuickSettings {
  return {
    resolution: String(raw["Screen Resolution (Windowed)"] ?? DEFAULT_SETTINGS.resolution),
    fps: readFramerateCap(raw, DEFAULT_SETTINGS.fps),
  };
}

function applyPendingPatch(
  settings: AccountQuickSettings,
  patch: SettingsPatch,
): AccountQuickSettings {
  return { ...settings, ...patch };
}

function hasPatch(patch: SettingsPatch): boolean {
  return Object.keys(patch).length > 0;
}

export function useAccountQuickSettings(accountId: string, enabled: boolean) {
  const readEpoch = useRef(0);

  const [settings, setSettings] = useState<AccountQuickSettings>(DEFAULT_SETTINGS);
  const [loaded, setLoaded] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const loadedRef = useRef(false);
  const mountedRef = useRef(true);
  const loadPromiseRef = useRef<Promise<void> | null>(null);
  const savePromiseRef = useRef<Promise<void> | null>(null);
  const pendingPatchRef = useRef<SettingsPatch>({});
  const saveTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const load = useCallback((force = false): Promise<void> => {
    if (loadedRef.current && !force) return Promise.resolve();
    if (loadPromiseRef.current) return force ? loadPromiseRef.current.then(() => load(true), () => load(true)) : loadPromiseRef.current;
    const epoch = readEpoch.current;

    if (mountedRef.current) setLoading(true);
    const request = invokeCommand<Record<string, unknown>>("get_account_settings", { accountId })
      .then((raw) => {
        if (!mountedRef.current || epoch !== readEpoch.current) return;
        setSettings(applyPendingPatch(parseSettings(raw), pendingPatchRef.current));
        loadedRef.current = true;
        setLoaded(true);
        setError(null);
      })
      .catch((loadError) => {
        if (mountedRef.current) {
          loadedRef.current = false;
          setLoaded(false);
          setError(String(loadError));
        }
        throw loadError;
      })
      .finally(() => {
        loadPromiseRef.current = null;
        if (mountedRef.current) setLoading(false);
      });

    loadPromiseRef.current = request;
    return request;
  }, [accountId]);

  const flush = useCallback((): Promise<void> => {
    if (saveTimerRef.current) {
      clearTimeout(saveTimerRef.current);
      saveTimerRef.current = null;
    }

    if (savePromiseRef.current) return savePromiseRef.current;
    const patch = pendingPatchRef.current;
    if (!hasPatch(patch)) return Promise.resolve();
    pendingPatchRef.current = {};

    const request = (async () => {
      try {
        const changes: Record<string, unknown> = {};
        if (patch.resolution !== undefined) changes["Screen Resolution (Windowed)"] = patch.resolution;
        if (patch.fps !== undefined) changes["Framerate Cap"] = patch.fps;
        await invokeCommand("patch_account_settings", { accountId, patch: changes });

        const account = useAccounts.getState().accounts.find((candidate) => candidate.id === accountId);
        if (account && !account.has_customized_settings) {
          useAccounts.getState().updateAccount({ ...account, has_customized_settings: true });
        }

        await emitEvent("account-settings-updated", { accountId }).catch(error => {
          console.warn("Settings saved, but update notification failed", error);
        });
        if (mountedRef.current) setError(null);
      } catch (saveError) {
        // Preserve edits made while this request was running; newer values win.
        pendingPatchRef.current = { ...patch, ...pendingPatchRef.current };
        if (mountedRef.current) setError(String(saveError));
        throw saveError;
      } finally {
        savePromiseRef.current = null;
      }

      // An edit may have arrived while the first request was in flight.
      if (hasPatch(pendingPatchRef.current)) await flush();
    })();

    savePromiseRef.current = request;
    return request;
  }, [accountId]);

  const update = useCallback((patch: SettingsPatch) => {
    setSettings((current) => applyPendingPatch(current, patch));
    pendingPatchRef.current = { ...pendingPatchRef.current, ...patch };
    setError(null);

    if (saveTimerRef.current) clearTimeout(saveTimerRef.current);
    saveTimerRef.current = setTimeout(() => {
      void flush().catch(() => undefined);
    }, 600);
  }, [flush]);

  useEffect(() => {
    settingsFlushers.set(accountId, flush);
    return () => { if (settingsFlushers.get(accountId) === flush) settingsFlushers.delete(accountId); };
  }, [accountId, flush]);

  useEffect(() => {
    if (!enabled) return;
    void load().catch(() => undefined);
  }, [enabled, load]);

  useEffect(() => subscribeToSettings(accountId, () => {
    if (loadedRef.current) void load(true).catch(() => undefined);
  }), [accountId, load]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (saveTimerRef.current) clearTimeout(saveTimerRef.current);
      if (hasPatch(pendingPatchRef.current)) void flush().catch(() => undefined);
    };
  }, [flush]);

  return {
    settings,
    loaded,
    loading,
    error,
    load,
    update,
    flush,
  };
}
