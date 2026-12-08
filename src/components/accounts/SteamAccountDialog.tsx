import { useEffect, useRef, useState } from "react";
import { invokeCommand } from "../../platform/tauri";
import { useAccounts } from "../../store/accounts";
import { Button } from "../ui/Button";
import { Modal } from "../ui/Modal";
import { Input } from "../ui/Input";
import { useGlobalConfig } from "../../store/globalConfig";
import { SteamPathField, type SteamInstallation } from "./SteamPathField";

export function SteamAccountDialog({ en, initialAlias, initialRegion, onBack, onClose, onDone }: {
  initialAlias: string;
  initialRegion: string;
  en: boolean;
  onBack: () => void;
  onClose: () => void;
  onDone: (id: string) => void;
}) {
  const { config, patch } = useGlobalConfig();
  const [steamPath, setSteamPath] = useState(config?.steam_path ?? "");
  const [installation, setInstallation] = useState<SteamInstallation | null>(null);
  const [login, setLogin] = useState("");
  const [alias, setAlias] = useState(initialAlias);
  const [region, setRegion] = useState(initialRegion === "CN" ? "KR" : initialRegion);
  const [error, setError] = useState("");
  const [refresh, setRefresh] = useState(0);
  const [saving, setSaving] = useState(false);
  const savingRef = useRef(false);
  const { createAccount } = useAccounts();

  useEffect(() => {
    let active = true;
    setError("");
    setInstallation(null);
    const timer = window.setTimeout(() => {
      void invokeCommand<SteamInstallation>("get_steam_installation", { steamPath: steamPath.trim() }).then(result => {
        if (!active) return;
        setInstallation(result);
        setLogin(previous => result.accounts.includes(previous) ? previous : result.accounts[0] || "");
      }).catch(reason => { if (active) setError(String(reason)); });
    }, 200);
    return () => { active = false; window.clearTimeout(timer); };
  }, [refresh, steamPath]);

  const save = async () => {
    if (!login || !installation?.game_directory || savingRef.current) return;
    savingRef.current = true;
    setSaving(true);
    setError("");
    try {
      if (steamPath.trim() !== (config?.steam_path ?? "")) {
        await patch({ steam_path: steamPath.trim() });
      }
      const id = await createAccount(alias.trim() || login, "steam", region, undefined, undefined, undefined, false, login);
      onDone(id);
      onClose();
    } catch (reason) {
      setError(String(reason));
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  };

  return <Modal open title={en ? "Add Steam account" : "添加 Steam 账号"} onClose={onClose} dismissible={!saving}
    footer={<><Button variant="ghost" disabled={saving} onClick={onBack}>{en ? "Back" : "返回"}</Button>
      <Button variant="primary" loading={saving} disabled={!login || !installation?.game_directory} onClick={() => void save()}>{en ? "Add account" : "添加账号"}</Button></>}>
    <div className="account-init space-y-3" data-i18n-skip="true">
      <p>{en ? "Sign in once in Steam with Remember me. Switching accounts restarts Steam. Complete Steam Guard in Steam when prompted." : "请先在 Steam 登录并勾选「记住我」。切换账号会重启 Steam；如需 Steam Guard 验证，请在 Steam 窗口完成。"}</p>
      <SteamPathField en={en} value={steamPath} disabled={saving} onChange={path => {
        if (path === steamPath) return;
        setInstallation(null);
        setLogin("");
        setSteamPath(path);
      }} />
      <label className="block">{en ? "Steam login" : "Steam 登录名"}
        <select className="w-full" value={login} disabled={saving || !installation?.accounts.length} onChange={event => setLogin(event.target.value)}>
          {installation?.accounts.map(name => <option key={name}>{name}</option>)}
        </select>
      </label>
      {installation && !installation.accounts.length && <p role="status">{en ? "No remembered accounts. Sign in to Steam, then refresh." : "未找到已记住的账号。请在 Steam 登录后刷新。"}</p>}
      {installation && !installation.game_directory && <p role="status">{en ? "Install Diablo II: Resurrected in your Steam library, then refresh." : "未在 Steam 游戏库中找到暗黑 II 重制版，请安装后刷新。"}</p>}
      <Button size="sm" disabled={saving} onClick={() => setRefresh(n => n + 1)}>{en ? "Refresh Steam accounts" : "刷新 Steam 账号"}</Button>
      <Input label={en ? "Nickname (optional)" : "昵称（选填）"} value={alias} placeholder={login} onChange={event => setAlias(event.target.value)} />
      <label className="block">{en ? "Game region" : "游戏区服"}
        <select value={region} onChange={event => setRegion(event.target.value)}>
          <option value="KR">{en ? "Asia" : "亚服"}</option><option value="NA">{en ? "Americas" : "美服"}</option><option value="EU">{en ? "Europe" : "欧服"}</option>
        </select>
      </label>
      {error && <p role="alert" className="text-error">{error}</p>}
    </div>
  </Modal>;
}
