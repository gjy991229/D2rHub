import type { AudioModFeatureGroup } from "../../store/types";

export interface AudioModPrepareProgress {
  account_id: string;
  phase: string;
  percent: number;
  message: string;
}

export interface AudioModPrepareResult {
  account_id: string;
  mod_name: string;
  mod_directory: string;
  launch_arguments: string;
  source_mod_name: string | null;
  feature_groups: AudioModFeatureGroup[];
}

export const navigationModes = ["Full", "Map", "MapWalk", "Head", "Feet"] as const;
export type NavMode = typeof navigationModes[number] | "Off";
const navigationLabels: Record<NavMode, readonly [string, string]> = {
  Full: ["全屏", "Full screen"], Map: ["小地图", "Minimap"],
  MapWalk: ["小地图 · 步行", "Minimap · Walking"],
  Head: ["头顶", "Above character"], Feet: ["脚下", "At feet"], Off: ["关闭", "Off"],
};
export function navigationModeLabel(mode: NavMode, en: boolean) {
  return navigationLabels[mode][en ? 1 : 0];
}
export function installedNavigation(groups: readonly string[]) {
  return navigationModes.find(mode => groups.includes("d2rnav_" + mode.toLowerCase()));
}

export interface AudioModFeatureSelection {
  navMode?: NavMode;
  includeAudioTelemetry: boolean;
  includeSceneAudio?: boolean;
  includeRoomTools: boolean;
  roomToolsDefaultHell?: boolean;
  includeEscNextGame?: boolean;
  includeSceneShortcuts?: boolean;
  includeJcyInventory?: boolean;
  includePartyLoot?: boolean;
  includeHostileAutoRestart?: boolean;
  includeAutoExitOnDeath: boolean;
}

export type AudioModProcessingPurpose = "recognition" | "room-tools" | "manage";

export const AUDIO_TELEMETRY_FEATURE_ID = "audio_telemetry";
export const IN_GAME_ROOM_TOOLS_FEATURE_ID = "in_game_room_tools";
export const PARTY_LOOT_FEATURE_ID = "party_loot";
export const JCY_INVENTORY_FEATURE_ID = "jcy_inventory";
export const SCENE_SHORTCUTS_FEATURE_ID = "scene_shortcuts";
export const ESC_NEXT_GAME_FEATURE_ID = "esc_next_game";
export const AUTO_EXIT_ON_DEATH_FEATURE_ID = "auto_exit_on_death";

export function audioModFeatureDefaultsForPurpose(
  purpose: AudioModProcessingPurpose,
): AudioModFeatureSelection {
  return {
    includeAudioTelemetry: purpose === "recognition",
    includeRoomTools: purpose === "room-tools",
    includeEscNextGame: false,
    includeSceneShortcuts: false,
    includePartyLoot: false,
    includeHostileAutoRestart: false,
    includeAutoExitOnDeath: false,
  };
}

export function audioModFeatureInvokeOptions(
  selection: AudioModFeatureSelection,
): AudioModFeatureSelection {
  return {
    includeAudioTelemetry: selection.includeAudioTelemetry,
    ...(selection.includeAudioTelemetry && selection.includeSceneAudio !== undefined ? { includeSceneAudio: selection.includeSceneAudio } : {}),
    includeRoomTools: selection.includeRoomTools,
    ...(selection.includeRoomTools && selection.roomToolsDefaultHell !== undefined
      ? { roomToolsDefaultHell: selection.roomToolsDefaultHell } : {}),
    includeEscNextGame: !!selection.includeHostileAutoRestart || (selection.includeEscNextGame ?? false),
    includeSceneShortcuts: selection.includeSceneShortcuts ?? false,
    ...(selection.navMode ? { navMode: selection.navMode } : {}),
    ...(selection.includeJcyInventory ? { includeJcyInventory: true } : {}),
    includePartyLoot: selection.includePartyLoot ?? false,
    includeHostileAutoRestart: selection.includeHostileAutoRestart ?? false,
    includeAutoExitOnDeath: selection.includeAutoExitOnDeath,
  };
}

export function hasSelectedAudioModFeature(
  selection: AudioModFeatureSelection,
): boolean {
  return selection.includeAudioTelemetry
    || selection.includeRoomTools
    || (!!selection.navMode && selection.navMode !== "Off")
    || selection.includeJcyInventory
    || selection.includeSceneShortcuts
    || selection.includePartyLoot
    || selection.includeHostileAutoRestart
    || selection.includeEscNextGame
    || selection.includeAutoExitOnDeath;
}

export function selectedAudioModFeatureAddsCapability(
  selection: AudioModFeatureSelection,
  installedGroups: readonly string[],
): boolean {
  return (
    (selection.includeAudioTelemetry && !installedGroups.includes(AUDIO_TELEMETRY_FEATURE_ID))
    || (selection.includeRoomTools && !installedGroups.includes(IN_GAME_ROOM_TOOLS_FEATURE_ID))
    || (!!selection.navMode && selection.navMode !== (installedNavigation(installedGroups) ?? "Off"))
    || (selection.includeJcyInventory && !installedGroups.includes(JCY_INVENTORY_FEATURE_ID))
    || (selection.includeSceneShortcuts && !installedGroups.includes(SCENE_SHORTCUTS_FEATURE_ID))
    || (selection.includePartyLoot && !installedGroups.includes(PARTY_LOOT_FEATURE_ID))
    || (selection.includeHostileAutoRestart && !installedGroups.includes("hostile_auto_restart"))
    || (selection.includeEscNextGame && !installedGroups.includes(ESC_NEXT_GAME_FEATURE_ID))
    || (selection.includeAutoExitOnDeath
      && !installedGroups.includes(AUTO_EXIT_ON_DEATH_FEATURE_ID))
  );
}

export function hasAudioTelemetry(
  groups: readonly string[] | readonly AudioModFeatureGroup[],
): boolean {
  return groups.some((group) => (
    typeof group === "string" ? group : group.id
  ) === AUDIO_TELEMETRY_FEATURE_ID);
}
