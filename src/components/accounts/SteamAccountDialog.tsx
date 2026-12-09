import { useEffect, useRef, useState } from "react";
import { invokeCommand } from "../../platform/tauri";
import { useAccounts } from "../../store/accounts";
import { Button } from "../ui/Button";
import { Modal } from "../ui/Modal";
import type { ReactNode } from "react";
import { useGlobalConfig } from "../../store/globalConfig";
import { SteamPathField, type SteamInstallation } from "./SteamPathField";

import type { AccountMeta } from "../../store/types";

export function SteamAccountDialog({ existing, en, header, alias, region, language, voice, onBack, onClose, onDone }: {
  existing?: AccountMeta;
  header: ReactNode;
  alias: string;
  language: string;
  voice: string;
  region: string;
  en: boolean;
  onBack: () => void;
  onClose: () => void;
  onDone: (id: string) => void;
}) {
  const { config, patch } = useGlobalConfig();
  const [steamPath, setSteamPath] = useState(config?.steam_path ?? "");
  const [installation, setInstallation] = useState<SteamInstallation | null>(null);
  const [password, setPassword] = useState("");
  const [login, setLogin] = useState(existing?.steam_login ?? "");
  const [error, setError] = useState("");
  const [refresh, setRefresh] = useState(0);
  const [saving, setSaving] = useState(false);
  const savingRef = useRef(false);
  const { createAccount, loadAccounts } = useAccounts();

  useEffect(() => {
    let active = true;
    setError("");
    setInstallation(null);
    const timer = window.setTimeout(() => {
      void invokeCommand<SteamInstallation>("get_steam_installation", { steamPath: steamPath.trim() }).then(result => {
        if (!active) return;
        setInstallation(result);

      }).catch(reason => { if (active) setError(String(reason)); });
    }, 200);
    return () => { active = false; window.clearTimeout(timer); };
  }, [refresh, steamPath]);

  const sameLogin = !!existing && existing.steam_login?.toLowerCase() === login.trim().toLowerCase();
  const canSave = !!login.trim() && (!!password || sameLogin) && (!!existing || !!installation?.game_directory);
  const save = async () => {
    if (!canSave || savingRef.current) return;
    savingRef.current = true;
    setSaving(true);
    setError("");
    try {
      if (steamPath.trim() !== (config?.steam_path ?? "")) {
        await patch({ steam_path: steamPath.trim() });
      }
      if (existing) {
        await invokeCommand("save_steam_password", { accountId: existing.id, steamLogin: login.trim(), password });
        setPassword("");
        await loadAccounts();
        onDone(existing.id);
        onClose();
        return;
      }
      const id = await createAccount(alias, "steam", region, undefined, language, voice, false, login.trim(), password);
      setPassword("");
      onDone(id);
      onClose();
    } catch (reason) {
      setError(String(reason));
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  };

  return <Modal open width="max-w-xl" title={existing ? (en ? "Reconfigure Steam" : "重新配置 Steam 账号") : en ? "Add account" : "添加账号"} onClose={onClose} dismissible={!saving}
    footer={<><Button variant="ghost" disabled={saving} onClick={onBack}>{en ? "Back" : "返回"}</Button>
      <Button variant="primary" loading={saving} disabled={!canSave} onClick={() => void save()}>{existing ? (en ? "Save" : "保存") : en ? "Add account" : "添加账号"}</Button></>}>
    <div className="account-init space-y-3" data-i18n-skip="true">
      {header}
      <p>{en ? "The password is saved in Windows Credential Manager and passed to Steam at launch. Complete Steam Guard in Steam if prompted." : "密码保存在 Windows 凭据管理器，启动时通过命令行传给 Steam。如需 Steam Guard 验证，请在 Steam 窗口完成。"}</p>
      {!existing && <SteamPathField gameDirectory={installation?.game_directory} en={en} value={steamPath} disabled={saving} onChange={path => {
        if (path === steamPath) return;
        setInstallation(null);
        setLogin("");
        setSteamPath(path);
      }} />}
      <label className="block">{en ? "Steam login" : "Steam 登录名"}
        <input className="line-input w-full" list="steam-saved-logins" autoComplete="off" value={login} disabled={saving} onChange={event => setLogin(event.target.value)} />
        <datalist id="steam-saved-logins">{installation?.accounts.map(name => <option key={name} value={name} />)}</datalist>
      </label>
      <label className="block">{en ? "Steam password" : "Steam 密码"}
        <input placeholder={sameLogin ? (en ? "Leave blank to keep saved password" : "留空沿用已保存的密码") : undefined} className="line-input w-full" type="password" autoComplete="off" value={password} disabled={saving} onChange={event => setPassword(event.target.value)} />
      </label>
      {installation && !installation.game_directory && <p role="status">{en ? "Install Diablo II: Resurrected in your Steam library, then refresh." : "未在 Steam 游戏库中找到暗黑 II 重制版，请安装后刷新。"}</p>}
      <Button size="sm" disabled={saving} onClick={() => setRefresh(n => n + 1)}>{en ? "Refresh Steam accounts" : "刷新 Steam 账号"}</Button>
      {error && <p role="alert" className="text-error">{error}</p>}
    </div>
  </Modal>;
}
