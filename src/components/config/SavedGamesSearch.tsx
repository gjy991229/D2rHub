import { useEffect, useRef, useState } from "react";
import { Channel, invokeCommand } from "../../platform/tauri";
import { Button } from "../ui/Button";

type Progress = { drive: string; completed: number; total: number; directories: number };
type Paths = [string[], string[]];
const fields = ["global_saved_games_path", "cn_saved_games_path"] as const;

export function SavedGamesSearch({ apply, en }: {
  apply: (field: typeof fields[number], path: string) => void;
  en: boolean;
}) {
  const active = useRef<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [progress, setProgress] = useState<Progress | null>(null);
  const [paths, setPaths] = useState<Paths>([[], []]);
  const [status, setStatus] = useState("");
  useEffect(() => () => {
    const id = active.current;
    active.current = null;
    if (id) void invokeCommand("cancel_saved_games_scan", { id }).catch(() => {});
  }, []);

  async function select(index: number, path: string) {
    await invokeCommand("prepare_saved_games_folder", { path });
    apply(fields[index], path);
  }

  async function search(deep: boolean) {
    if (active.current) return;
    const id = crypto.randomUUID();
    active.current = id;
    setBusy(true);
    setProgress(null);
    setStatus("");
    setPaths([[], []]);
    const channel = new Channel<Progress>();
    channel.onmessage = value => { if (active.current === id) setProgress(value); };
    try {
      const matches = await invokeCommand<Paths>("scan_saved_games", { id, deep, progress: channel });
      if (active.current !== id) return;
      setPaths(matches);
      for (const [index, candidates] of matches.entries()) {
        if (active.current !== id) return;
        if (candidates.length === 1) await select(index, candidates[0]);
      }
      const count = matches.flat().length;
      setStatus(en ? `Found ${count} game folders` : `检索完成，找到 ${count} 个游戏配置目录`);
    } catch (error) {
      if (active.current === id) setStatus(String(error));
    } finally {
      if (active.current === id) { active.current = null; setBusy(false); }
    }
  }

  return <div className="space-y-2">
    <Button size="sm" disabled={busy} onClick={() => void search(false)}>{en ? "Find save folders" : "快速查找存档目录"}</Button>
    <Button size="sm" disabled={busy} onClick={() => void search(true)}>{en ? "Search local drives" : "全盘检索存档目录"}</Button>
    {busy && <div role="status"><progress aria-label={en ? "Search progress" : "检索进度"} />{" "}
      {progress && `${progress.drive} · ${progress.completed}/${progress.total} ${en ? "drives" : "个磁盘已完成"} · ${progress.directories} ${en ? "folders scanned" : "个目录已扫描"}`}
      <Button size="sm" onClick={() => void invokeCommand("cancel_saved_games_scan", { id: active.current }).catch(error => setStatus(String(error)))}>{en ? "Cancel" : "取消"}</Button>
    </div>}
    {status && <p role="status">{status}</p>}
    {paths.map((items, index) => items.length > 1 && <label key={index}>{index ? (en ? "China" : "国服") : (en ? "Global" : "国际服")}
      <select defaultValue="" onChange={event => void select(index, event.target.value).catch(error => setStatus(String(error)))}>
        <option disabled value="">{en ? "Choose a folder" : "选择存档目录"}</option>
        {items.map(path => <option key={path}>{path}</option>)}
      </select></label>)}
  </div>;
}
