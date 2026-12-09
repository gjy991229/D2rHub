import { invokeCommand } from "../../platform/tauri";
import { useId, useEffect, useRef } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { Button } from "../ui/Button";
import { showToast } from "../ui/Toast";

export interface SteamInstallation {
  accounts: string[];
  game_directory: string | null;
}

export function SteamPathField({ en, value, onChange, disabled }: {
  en: boolean; value: string; onChange: (path: string) => void; disabled?: boolean;
}) {
  const id = useId();
  const latest = useRef({ value, onChange });
  latest.current = { value, onChange };
  const edited = useRef(false);
  useEffect(() => {
    if (latest.current.value) return;
    let active = true;
    void invokeCommand<string | null>("detect_steam_path").then(path => {
      if (active && !edited.current && !latest.current.value && path) latest.current.onChange(path);
    }).catch(() => {});
    return () => { active = false; };
  }, []);
  async function browse() {
    try {
      const file = await open({ multiple: false, title: en ? "Choose steam.exe" : "选择 steam.exe",
        filters: [{ name: "steam.exe", extensions: ["exe"] }] });
      if (typeof file === "string") { edited.current = true; onChange(file); }
    } catch (error) {
      showToast("error", String(error));
    }
  }
  return <div className="space-y-1">
    <label className="text-xs text-text-muted" htmlFor={id}>{en ? "Steam path" : "Steam 路径"}</label>
    <div className="path-input-row">
      <input id={id} className="line-input flex-1 min-w-0 h-9 px-3 text-xs" value={value} disabled={disabled}
        placeholder={en ? "Steam folder or steam.exe" : "安装目录或 steam.exe"}
        onChange={event => { edited.current = true; onChange(event.target.value); }} />
      <Button size="sm" disabled={disabled} onClick={() => void browse()} aria-label={en ? "Browse for Steam" : "浏览 Steam 路径"}>{en ? "Browse" : "浏览"}</Button>
    </div>
  </div>;
}
