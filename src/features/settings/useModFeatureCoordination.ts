import { useCallback } from "react";

import { showToast } from "../../components/ui/Toast";
import type { AccountMeta, GlobalConfig } from "../../store/types";
import {
  AUDIO_TELEMETRY_CAPSULE_FEATURE,
  ROOM_TOOLS_CAPSULE_FEATURE,
  selectedCapsuleForAccount,
} from "../modCapsules/model";
import type { ModCapsuleController } from "../modCapsules/useModCapsulePool";
import type { ModProcessingRequest } from "../mods/workflow/types";

interface CoordinationOptions {
  accounts: AccountMeta[];
  trackingTargetId: string;
  modCatalog: ModCapsuleController;
  toggleAudio: (enabled: boolean, accountId?: string) => Promise<void>;
  openProcessing: (request: ModProcessingRequest) => void;
  onGlobalCommitted: (config: GlobalConfig) => void;
}

export function useModFeatureCoordination({
  trackingTargetId,
  modCatalog,
  toggleAudio,
  openProcessing,
}: CoordinationOptions) {
  const prepareFeature = useCallback(async (
    accountId: string,
    capsuleId: string,
    purpose: "recognition" | "room-tools",
    autoStart = false,
  ) => {
    const capsule = modCatalog.pool?.capsules.find((entry) => entry.id === capsuleId);
    if (!capsule) {
      showToast("error", "选择的 Mod 已不在可用列表中，请重新扫描");
      return;
    }
    const requiredFeature = purpose === "recognition"
      ? AUDIO_TELEMETRY_CAPSULE_FEATURE
      : ROOM_TOOLS_CAPSULE_FEATURE;
    if (capsule.feature_groups.includes(requiredFeature)) {
      const assigned = await modCatalog.assign(accountId, capsule.id);
      if (!assigned) return;
      if (purpose === "recognition") await toggleAudio(true, accountId);
      return;
    }
    openProcessing({
      accountId, edition: capsule.edition === "Steam" ? "Steam" : capsule.edition === "Global" ? "Global" : "CN",
      origin: purpose === "recognition" ? "recognition" : "room-automation",
      autoStart: autoStart && capsule.processed,
      source: { name: capsule.name, processed: capsule.processed || capsule.update_required },
    });
  }, [modCatalog, openProcessing, toggleAudio]);

  const toggleRecognition = useCallback(async (enabled: boolean): Promise<boolean> => {
    if (!enabled) {
      await toggleAudio(false);
      return true;
    }
    const preferredAccountId = trackingTargetId;
    if (!preferredAccountId) {
      await toggleAudio(true);
      return true;
    }
    const selected = selectedCapsuleForAccount(modCatalog.pool, preferredAccountId);
    if (selected?.feature_groups.includes(AUDIO_TELEMETRY_CAPSULE_FEATURE)) {
      await toggleAudio(true, preferredAccountId);
      return true;
    }
    if (selected) {
      await prepareFeature(preferredAccountId, selected.id, "recognition");
      return true;
    }
    openProcessing({ origin: "recognition", accountId: preferredAccountId });
    return true;
  }, [modCatalog.pool, openProcessing, prepareFeature, toggleAudio, trackingTargetId]);

  const saveRoomLaunchScheme = useCallback(async (accountIds: string[]) => {
    if (!accountIds.length) return;
    window.dispatchEvent(new CustomEvent("edit-launch-scheme-from-room", { detail: accountIds }));
  }, []);

  return { prepareFeature, toggleRecognition, saveRoomLaunchScheme };
}
