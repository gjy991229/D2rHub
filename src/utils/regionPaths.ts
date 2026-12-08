import type { GlobalConfig } from "../store/types";

export type AccountRegion = "CN" | "KR" | "NA" | "EU";
export type InternationalAccountRegion = Exclude<AccountRegion, "CN">;
export type AccountAuthMode = "bnet" | "token";

export const ACCOUNT_REGIONS: readonly AccountRegion[] = ["CN", "KR", "NA", "EU"];
export const INTERNATIONAL_ACCOUNT_REGIONS: readonly InternationalAccountRegion[] = ["KR", "NA", "EU"];

export const ACCOUNT_REGION_LABELS: Record<AccountRegion, string> = {
  CN: "国服",
  KR: "亚服",
  NA: "美服",
  EU: "欧服",
};

export function normalizeAccountRegion(
  region: string | null | undefined,
): AccountRegion | null {
  switch (region?.trim().toUpperCase()) {
    case "CN": return "CN";
    case "KR":
    case "GLOBAL":
    case "ASIA": return "KR";
    case "NA":
    case "US":
    case "AMERICAS": return "NA";
    case "EU":
    case "EUROPE": return "EU";
    default: return null;
  }
}

export function existingAccountRegion(
  raw: string | null | undefined,
  config: GlobalConfig | null | undefined,
): AccountRegion | null {
  if (raw?.trim()) return normalizeAccountRegion(raw);
  const cn = Boolean(config?.cn_game_path?.trim());
  const global = Boolean(config?.global_game_path?.trim());
  return cn === global ? null : cn ? "CN" : "KR";
}

export function normalizeInternationalAccountRegion(
  region: string | null | undefined,
): InternationalAccountRegion | null {
  const normalized = normalizeAccountRegion(region);
  return normalized && normalized !== "CN" ? normalized : null;
}

export function accountRegionLabel(region: string | null | undefined, english = false): string {
  const normalized = normalizeAccountRegion(region);
  if (english) return ({ CN: "China", KR: "Asia", NA: "Americas", EU: "Europe" } as const)[normalized ?? "CN"];
  return ACCOUNT_REGION_LABELS[normalized ?? "CN"];
}

export function isCnRegion(region: string | null | undefined): boolean {
  return region?.trim().toUpperCase() === "CN";
}

export function isInternationalRegion(region: string | null | undefined): boolean {
  return normalizeInternationalAccountRegion(region) !== null;
}

export function requiresTokenMigration(
  authMode: string | null | undefined,
  region: string | null | undefined,
  config?: GlobalConfig | null,
): boolean {
  if (authMode === "token" || authMode === "steam") return false;
  if (isInternationalRegion(region)) return true;
  if (region?.trim() || !config) return false;

  const cnComplete = Boolean(config.cn_game_path?.trim());
  const globalComplete = Boolean(config.global_game_path?.trim());
  return globalComplete && !cnComplete;
}

export function hasConfiguredPathsForRegion(
  config: GlobalConfig | null | undefined,
  region: string | null | undefined,
  authMode: AccountAuthMode,
): boolean {
  if (!config) return false;
  const normalizedRegion = region?.trim().toUpperCase();
  const knownRegion = [
    "CN", "KR", "GLOBAL", "ASIA", "NA", "US", "AMERICAS", "EU", "EUROPE",
  ].includes(normalizedRegion || "");
  if (!knownRegion) return false;

  const gamePath = isCnRegion(region) ? config.cn_game_path : config.global_game_path;
  if (!gamePath?.trim()) return false;
  return isCnRegion(region) ? Boolean(config.cn_battle_net_path?.trim()) : authMode === "token";
}

export function firstConfiguredRegion(
  config: GlobalConfig | null | undefined,
  authMode: AccountAuthMode,
): AccountRegion | null {
  if (hasConfiguredPathsForRegion(config, "CN", authMode)) return "CN";
  if (hasConfiguredPathsForRegion(config, "KR", authMode)) return "KR";
  return null;
}
