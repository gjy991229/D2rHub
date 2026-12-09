import { useEffect, useId, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { invokeCommand } from "../../platform/tauri";
import { Button } from "../ui/Button";
import { showToast } from "../ui/Toast";

function brand(path: string) {
  const file = path.split(/[\\/]/).pop()?.toLowerCase();
  return file === "msedge.exe" ? "edge" : file === "chrome.exe" ? "chrome" : "";
}

export function BrowserPathField({ type, path, en, disabled, onChange }: {
  type: string; path: string; en: boolean; disabled?: boolean;
  onChange: (type: string, path: string) => void;
}) {
  const id = useId();
  const change = useRef(onChange);
  change.current = onChange;
  const [missing, setMissing] = useState("");
  const selected = type || brand(path);
  useEffect(() => {
    let active = true;
    setMissing("");
    if (!selected || brand(path) === selected) return;
    void invokeCommand<string | null>("detect_browser_path_by_type", { browserType: selected }).then(found => {
      if (!active) return;
      change.current(selected, found ?? "");
      if (!found) setMissing(selected);
    }).catch(error => {
      if (active) { change.current(selected, ""); setMissing(selected); showToast("error", String(error)); }
    });
    return () => { active = false; };
  }, [selected, path]);

  async function browse() {
    try {
      const file = await open({ multiple: false, filters: [{ name: "Edge / Chrome", extensions: ["exe"] }] });
      if (typeof file !== "string") return;
      const browser = brand(file);
      if (!browser) { showToast("error", en ? "Choose chrome.exe or msedge.exe." : "请选择 chrome.exe 或 msedge.exe。"); return; }
      onChange(browser, file);
    } catch (error) { showToast("error", String(error)); }
  }
  return <div className="space-y-2">
    <div className="flex items-center justify-between gap-3"><label className="text-xs text-text-muted" htmlFor={id}>{en ? "Isolated browser" : "隔离浏览器"}</label>
    <select className="h-8 rounded-lg border border-border-default bg-surface-hover px-2 text-xs" id={id} disabled={disabled} value={selected} onChange={event => onChange(event.target.value, "")}>
      <option value="">{en ? "None" : "未指定"}</option><option value="edge">Microsoft Edge</option><option value="chrome">Google Chrome</option>
    </select></div>
    <div className="path-input-row">
      <input className="line-input min-w-0 h-9 px-3 text-xs" aria-label={en ? "Browser path" : "浏览器路径"} value={brand(path) === selected ? path : ""} title={path} readOnly />
      <Button size="sm" disabled={disabled} onClick={() => void browse()}>{en ? "Browse" : "浏览"}</Button>
    </div>
    {missing && <p role="status">{en ? "Browser not found. Browse to choose its executable." : "未找到所选浏览器，请浏览选择程序。"}</p>}
  </div>;
}
