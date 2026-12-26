import { BrowserPathField } from "../components/config/BrowserPathField";
import { DetectedPathButton } from "../components/config/DetectedPathButton";
import React, { useEffect, useRef, useState } from "react";
import { SteamPathField, useSteamGameDirectory } from "../components/accounts/SteamPathField";
import { FolderOpen, HardDrive, Save, ArrowRight, Wrench, AlertTriangle, Globe } from "lucide-react";
import { open } from "@tauri-apps/plugin-dialog";
import { invokeCommand } from "../platform/tauri";
import { useGlobalConfig } from "../store/globalConfig";
import { showToast } from "../components/ui/Toast";
import type { GlobalConfig } from "../store/types";
import { installationPathFields, validatePathSelection } from "../utils/pathSelection";
import { resolveLegacyPathMigration, type LegacyPathResolution } from "../utils/legacyConfigMigration";
import "./setupWizard.css";

interface Props { onComplete: () => void; initialConfig?: GlobalConfig; }

const defaultConfig: GlobalConfig = {
  version: 11, cn_battle_net_path: "",
  cn_game_path: "", cn_saved_games_path: "",
  global_game_path: "", global_saved_games_path: "",
  program_data_agent_path: "", app_data_roaming_bnet_path: "",
  accounts_dir: "", first_run_complete: false,
  feature_profile: "normal", feature_profile_prompt_revision: 0,
  installed_optional_modules: [],
  browser_path: "", browser_type: "", enable_overlay: false,
  enable_tz_overlay: false, enable_stats_overlay: false,
  theme: "light", theme_overlay: "light", auto_close_browser: true,
  enable_auto_update: true, first_launch: true,
  rune_audio_enabled: false, rune_audio_target_account: "",
  rune_audio_detection_threshold: 0.56,
  rune_audio_tracked_categories: ["runes", "gems", "charms", "jewels", "keys", "organs", "essences"],
  rune_audio_min_rune_number: 1,
  rune_audio_min_gem_level: 1,
  rune_audio_tracked_charm_codes: ["cm1", "cm2", "cm3"],
  shortcut_bindings_json: "",
  show_main_window_shortcut: "", hide_main_window_shortcut: "",
  overlay_opacity: 95, main_opacity: 95, font_scale: "default",
  enable_bongo_cat: false, bongo_cat_chatterbox: true,
  bongo_cat_scale: 1.0, bongo_cat_skin: "original",
  bongo_cat_unlocked_skins: ["original"],
  launch_groups: [],
  favorite_launch_group_ids: [],
};

function isSavedGamesPath(field: string) {
  return field === "cn_saved_games_path" || field === "global_saved_games_path";
}

export function SetupWizard({ onComplete, initialConfig }: Props) {
  const { save, detectSavedGamesPath, detectGlobalSavedGamesPath, detectProgramDataAgentPath, detectAppDataRoamingBnetPath, detectBrowserPath } = useGlobalConfig();
  const en = initialConfig?.app_language === "en-US";
  const [config, setConfig] = useState<GlobalConfig>(initialConfig || defaultConfig);
  const [detected, setDetected] = useState<Record<string, string | null>>({});
  const [saving, setSaving] = useState(false);
  const [currentStep, setCurrentStep] = useState(0);
  const [showError, setShowError] = useState(false);
  const stepContent = useRef<HTMLDivElement>(null);
  const [isCurrentStepValid, setIsCurrentStepValid] = useState(false);
  const [pathError, setPathError] = useState<string | null>(null);
  const [settingsJsonAvailable, setSettingsJsonAvailable] = useState<Record<"CN" | "Global", boolean | null>>({ CN: null, Global: null });
  const pendingLegacyPaths = config.legacy_path_migration;

  const applyLegacyPaths = (edition: LegacyPathResolution) => {
    setConfig(current => resolveLegacyPathMigration(current, edition));
    setCurrentStep(edition === "Global" ? 3 : 0);
  };

  useEffect(() => {
    (async () => {
      const [cnSavedGames, globalSavedGames, agent, roaming, browser, blizzard] = await Promise.all([
        detectSavedGamesPath(), detectGlobalSavedGamesPath(), detectProgramDataAgentPath(),
        detectAppDataRoamingBnetPath(), detectBrowserPath(),
        invokeCommand<(string | null)[]>("detect_blizzard_paths").catch(() => null),
      ]);
      setDetected({
        battleNet: blizzard?.[0] ?? null, battleGame: blizzard?.[1] ?? null,
        cnSavedGames, globalSavedGames, agent, roaming,
        browser: browser ? browser[0] : null,
      });
      setConfig(p => ({
        ...p,
        cn_saved_games_path: p.cn_saved_games_path || cnSavedGames || "",
        global_saved_games_path: p.global_saved_games_path || globalSavedGames || "",
        program_data_agent_path: p.program_data_agent_path || agent || "",
        app_data_roaming_bnet_path: p.app_data_roaming_bnet_path || roaming || "",
        browser_path: p.browser_path || (!p.browser_type && browser ? browser[0] : ""),
        browser_type: p.browser_type || (browser ? browser[1] : ""),
      }));
    })();
  }, []);

  const steamGame = useSteamGameDirectory(config.steam_path ?? "");
  const allStepsFilled = () => {
    return Boolean(config.cn_game_path.trim() || config.global_game_path.trim() || steamGame);
  };

  const getMissingSteps = () => {
    const missing: string[] = [];
    if (!config.cn_game_path.trim() && !config.global_game_path.trim() && !steamGame) {
      missing.push(en ? "Select a China, Global, or Steam game installation." : "请配置国服、国际服或 Steam 的游戏安装目录");
    }
    return missing;
  };

  const handleComplete = async () => {
    if (!allStepsFilled()) {
      setShowError(true);
      requestAnimationFrame(() => {
        const viewport = stepContent.current;
        if (viewport) viewport.scrollTop = viewport.scrollHeight;
      });
      return;
    }
    setSaving(true);
    try {
      const candidate = { ...config };
      if (!candidate.steam_path?.trim() && steamGame) {
        candidate.steam_path = await invokeCommand<string | null>("detect_steam_path") ?? "";
      }
      for (const field of installationPathFields) {
        try {
          await validatePathSelection(field, candidate[field]);
        } catch (error) {
          if (!isSavedGamesPath(field)) throw error;
          candidate[field] = "";
          showToast("warning", en
            ? "Skipped the unavailable settings directory. You can set it later in Settings."
            : "已跳过无效的游戏配置目录，可稍后在设置中补填。");
        }
      }
      for (const path of [config.cn_game_path, config.global_game_path].filter(path => path.trim())) {
        if (!await invokeCommand<boolean>("check_path_exists", { path, isFile: false })) {
          showToast("error", `游戏目录不存在或不可访问：${path}`);
          return;
        }
      }
      await save({ ...candidate, first_run_complete: true, first_launch: false });
      onComplete();
    } catch (e) {
      showToast("error", `保存配置失败: ${e}`);
    } finally {
      setSaving(false);
    }
  };

  const gameDirectoryHint = en ? "Select the Diablo II Resurrected folder containing D2R.exe." : "选择包含 D2R.exe 的 Diablo II Resurrected 文件夹。";
  const steps = [
    { key: "cn_battle_net_path" as const, title: en ? "CN Battle.net client" : "国服战网客户端",
      desc: en ? "Select Battle.net.exe for China accounts." : "使用国服账号时，选择国服战网的 Battle.net.exe。",
      icon: <HardDrive size={20} />,
      placeholder: en ? "Select Battle.net.exe" : "浏览选择国服 Battle.net.exe", isFile: true, required: false,
      value: config.cn_battle_net_path, setValue: (v:string)=>setConfig(c=>({...c,cn_battle_net_path:v})), detected: detected.battleNet },
    { key: "cn_game_path" as const, title: en ? "CN game directory" : "国服游戏安装目录", desc: gameDirectoryHint,
      icon: <FolderOpen size={20} />,
      placeholder: en ? "Select the CN game folder" : "浏览选择国服游戏安装目录", isFile: false, required: false,
      value: config.cn_game_path, setValue: (v:string)=>setConfig(c=>({...c,cn_game_path:v})), detected: detected.battleGame },
    { key: "cn_saved_games_path" as const, title: en ? "CN settings folder (optional)" : "国服配置目录（可选）",
      desc: en ? "Select the Diablo II Resurrected (CN) folder, even if it has no Settings.json yet." : "选择 Diablo II Resurrected (CN) 文件夹，无需预先创建 Settings.json。",
      icon: <Save size={20} />,
      placeholder: en ? "Select the CN settings folder" : "浏览选择国服配置目录", isFile: false, required: false,
      value: config.cn_saved_games_path, setValue: (v:string)=>setConfig(c=>({...c,cn_saved_games_path:v})), detected: detected.cnSavedGames },
    { key: "global_game_path" as const, title: en ? "Global game directory" : "国际服游戏安装目录", desc: gameDirectoryHint,
      icon: <FolderOpen size={20} />,
      placeholder: en ? "Select the Global game folder" : "浏览选择国际服游戏安装目录", isFile: false, required: false,
      value: config.global_game_path, setValue: (v:string)=>setConfig(c=>({...c,global_game_path:v})), detected: detected.battleGame },
    { key: "global_saved_games_path" as const, title: en ? "Global settings folder (optional)" : "国际服配置目录（可选）",
      desc: en ? "Select the Diablo II Resurrected folder, even if it has no Settings.json yet." : "选择 Diablo II Resurrected 文件夹，无需预先创建 Settings.json。",
      icon: <Save size={20} />,
      placeholder: en ? "Select the Global settings folder" : "浏览选择国际服配置目录", isFile: false, required: false,
      value: config.global_saved_games_path, setValue: (v:string)=>setConfig(c=>({...c,global_saved_games_path:v})), detected: detected.globalSavedGames },
    { key: "browser_path" as const, title: en ? "Browser" : "浏览器",
      desc: en ? "Optional browser isolation for multiple accounts. Chrome and Edge are supported." : "用于多账号浏览器隔离（可选，仅支持 Chrome/Edge）",
      icon: <Globe size={20} />,
      placeholder: "浏览选择浏览器路径（可选）", isFile: true, required: false,
      value: config.browser_path,
      setValue: (v:string)=>{
        setConfig(c=>{
          // Auto-detect browser type from path
          const lower = v.toLowerCase();
          let btype = c.browser_type;
          if (lower.includes("msedge") || lower.includes("edge")) btype = "edge";
          else if (lower.includes("chrome")) btype = "chrome";
          return {...c, browser_path: v, browser_type: btype};
        });
      },
      detected: detected.browser },
  ];

  useEffect(() => {
    let active = true;
    const check = async (edition: "CN" | "Global", path: string) => {
      if (!path) {
        if (active) setSettingsJsonAvailable(previous => ({ ...previous, [edition]: null }));
        return;
      }
      try {
        const exists = await invokeCommand<boolean>("check_saved_games_settings", { path });
        if (active) setSettingsJsonAvailable(previous => ({ ...previous, [edition]: exists }));
      } catch {
        if (active) setSettingsJsonAvailable(previous => ({ ...previous, [edition]: false }));
      }
    };
    void check("CN", config.cn_saved_games_path);
    void check("Global", config.global_saved_games_path);
    return () => {
      active = false;
    };
  }, [config.cn_saved_games_path, config.global_saved_games_path]);

  useEffect(() => {
    let active = true;
    const checkStepValidity = async () => {
      const step = steps[currentStep];
      if (!step) return;
      if (active) setPathError(null);

      if (!step.required && !step.value) {
        if (active) setIsCurrentStepValid(true);
        return;
      }

      if (!step.value) {
        if (active) setIsCurrentStepValid(false);
        return;
      }

      try {
        await validatePathSelection(step.key, step.value);
        const exists = await invokeCommand<boolean>("check_path_exists", {
          path: step.value,
          isFile: step.isFile,
        });
        if (active) {
          setIsCurrentStepValid(exists || isSavedGamesPath(step.key));
          setPathError(exists ? null : en ? "This path does not exist or cannot be accessed." : "路径不存在或无法访问。");
        }
      } catch (e) {
        if (active) {
          setIsCurrentStepValid(isSavedGamesPath(step.key));
          setPathError(String(e));
        }
      }
    };

    checkStepValidity();
    return () => {
      active = false;
    };
  }, [en, currentStep, config.cn_battle_net_path, config.cn_game_path, config.cn_saved_games_path, config.global_game_path, config.global_saved_games_path, config.browser_path]);

  const current = steps[currentStep];

  if (pendingLegacyPaths) {
    const candidates = [
      ["游戏目录", pendingLegacyPaths.game_path],
      ["配置目录", pendingLegacyPaths.saved_games_path],
      ["Battle.net", pendingLegacyPaths.battle_net_path],
    ].filter((entry): entry is [string, string] => Boolean(entry[1]));

    return (
      <div className="setup-stage">
        <div className="setup-sheet w-[560px] px-6 py-5 overflow-y-auto">
          <div className="flex items-start gap-3 mb-5">
            <div className="swiss-mark shrink-0">
              <AlertTriangle size={16} className="text-warning" strokeWidth={1.8} />
            </div>
            <div className="min-w-0">
              <p className="text-sm font-semibold text-text-primary">确认旧版配置归属</p>
              <p className="micro-meta mt-1 leading-relaxed">
                旧版只保存了一套客户端路径，无法自动判断是国服还是国际服。确认前原配置文件不会被覆盖。
              </p>
            </div>
          </div>

          <div className="space-y-2 mb-5">
            {candidates.map(([label, value]) => (
              <div key={label} className="rounded-card px-3.5 py-3"
                style={{ background: "var(--surface-tile-soft, var(--surface-card))", border: "1px solid var(--border-default)" }}>
                <p className="micro-meta mb-1">{label}</p>
                <p className="text-xs font-mono text-text-secondary break-all leading-relaxed">{value}</p>
              </div>
            ))}
          </div>

          <div className="grid grid-cols-2 gap-3 mb-3">
            <button type="button" onClick={() => applyLegacyPaths("CN")}
              className="primary-cta h-10 justify-center">归为国服配置</button>
            <button type="button" onClick={() => applyLegacyPaths("Global")}
              className="control-btn h-10 justify-center">归为国际服配置</button>
          </div>
          <button type="button" onClick={() => applyLegacyPaths("keep")}
            className="control-btn h-9 w-full justify-center">
            保留当前新版路径，稍后手动检查
          </button>
          <p className="text-xs text-text-muted mt-3 leading-relaxed">
            国际服支持 Token 直启和 Steam；迁移到国际服时会跳过旧 Battle.net 路径。其它主题、快捷键、悬浮窗和音频设置均保持不变。
          </p>
        </div>
      </div>
    );
  }

  const setupTitle = initialConfig?.legacy_path_migration
    ? "完成旧配置迁移"
    : initialConfig?.first_run_complete
      ? "重新配置"
      : "初始设置";
  const setupDescription = initialConfig?.legacy_path_migration
    ? "确认路径后保存，其它设置不会改变"
    : initialConfig?.first_run_complete
      ? "修改路径后保存即可生效"
      : "配置游戏路径，只需一次";

  return (
    <div className="setup-stage">
      <div className="setup-sheet setup-flow w-[520px]">
        <div className="setup-heading flex items-center gap-3">
          <div className="swiss-mark shrink-0">
            <Wrench size={16} className="text-text-secondary" strokeWidth={1.8} />
          </div>
          <div className="min-w-0">
            <h1>{setupTitle}</h1>
            <p className="micro-meta mt-1">{setupDescription}</p>
          </div>
        </div>

        <div className="setup-steps flex items-center justify-center gap-2">
          {steps.map((s, i) => (
            <React.Fragment key={i}>
              <button disabled={saving} onClick={()=>setCurrentStep(i)} aria-label={`${i + 1}. ${s.title}`} title={s.title}
                aria-current={i === currentStep ? "step" : undefined}
                className="setup-step-index">{i + 1}</button>
              {i<steps.length-1 && (
                <div className="w-5 h-px" style={{ background: "var(--border-default)" }}/>
              )}
            </React.Fragment>
          ))}
        </div>

        <div ref={stepContent} className="setup-step-content" key={current.key}>
        <div className="rounded-card p-4"
          style={{ background: "var(--surface-tile-soft, var(--surface-card))", border: "1px solid var(--border-default)" }}>
          <div className="flex items-center gap-3 mb-4">
            <div className="w-9 h-9 shrink-0 rounded-[14px] flex items-center justify-center"
              style={{ background: "var(--surface-hover)", border: "1px solid var(--border-default)" }}>
              <span className="text-text-secondary">{current.icon}</span>
            </div>
            <div className="min-w-0">
              <p className="text-sm font-semibold text-text-primary">{current.title}</p>
              <p className="micro-meta mt-1">{current.desc}</p>
            </div>
          </div>

          {current.key === "browser_path" ? (
            <BrowserPathField type={config.browser_type} path={config.browser_path} en={en} disabled={saving}
              onChange={(type, path) => setConfig(c => ({ ...c, browser_type: type, browser_path: path }))} />
          ) : (
            <div className="setup-path-row flex items-center gap-2">
              <input
                className="line-input min-w-0 flex-1 h-9 px-3.5 text-md font-mono placeholder:text-text-muted/40"
                aria-label={current.title}
                disabled={saving} aria-invalid={pathError ? true : undefined} aria-describedby={pathError ? "setup-path-error" : undefined}
                value={current.value} onChange={e=>current.setValue(e.target.value)}
                placeholder={current.placeholder}
              />
              <DetectedPathButton path={current.detected} current={current.value} en={en} disabled={saving} onSelect={current.setValue} />
              <button disabled={saving} aria-label={en ? "Browse" : "浏览"} onClick={async ()=>{
                try {
                  if(current.isFile){ const sel=await open({multiple:false,filters:[{name:"可执行文件",extensions:["exe"]}]}); if(sel)current.setValue(sel as string); }
                  else { const sel=await open({directory:true,multiple:false}); if(sel)current.setValue(sel as string); }
                }catch(e){showToast("error",`选择失败:${e}`);}
              }}
                className="h-9 px-3 rounded-lg shrink-0"
                style={{ border: "1px solid var(--border-default)" }}>
                {en ? "Browse" : "浏览"}
              </button>
            </div>
          )}

          {current.key === "global_game_path" && <div className="mt-3">
            <SteamPathField gameDirectory={steamGame} en={en} value={config.steam_path ?? ""} disabled={saving}
              onChange={steam_path => setConfig(previous => ({ ...previous, steam_path }))} />
          </div>}


          {(current.key === "cn_saved_games_path" || current.key === "global_saved_games_path")
            && settingsJsonAvailable[current.key === "cn_saved_games_path" ? "CN" : "Global"] === false && (
            <div className="flex items-start gap-2 px-3 py-2.5 rounded-card mt-3"
              style={{ background: "var(--toast-warning-bg)", border: "1px solid var(--toast-warning-border)" }}>
              <AlertTriangle size={14} className="text-warning shrink-0 mt-0.5" />
              <p className="text-xs text-text-secondary leading-relaxed">
                {en ? "Settings.json was not found. Hub will create a default template when you save this new folder." : "当前目录中未找到 Settings.json。保存新的配置目录时，Hub 会创建默认模板。"}
              </p>
            </div>
          )}

          {current.key.startsWith("cn_") && (
            <button type="button" className="setup-skip mt-3 text-xs" disabled={saving} onClick={() => setCurrentStep(3)}>
              {en ? "Go to Global or Steam" : "直接配置国际服或 Steam"}
            </button>
          )}
          {current.key === "global_game_path" && (
            <p className="text-xs text-text-muted mt-3">
              {en ? "For Steam only, leave the Global game directory blank. Hub detects the game in your Steam library." : "国际服支持 Token 直启和 Steam。仅使用 Steam 时可留空上方的国际服游戏目录，Hub 会从 Steam 库自动识别。"}
            </p>
          )}

          {current.key === "browser_path" && (
            <p className="text-xs text-text-muted mt-3">
              不配置浏览器不影响核心功能，仅影响多账号浏览器隔离
            </p>
          )}
        </div>

        {pathError && <p id="setup-path-error" role="alert" className="text-xs text-error mt-3 break-all">{pathError}</p>}

        {/* Validation error */}
        {showError && !allStepsFilled() && (
          <div role="alert" className="flex items-start gap-2 px-4 py-3 rounded-card mt-3 animate-slide-up"
            style={{ background: "rgba(255,59,48,0.10)", border: "1px solid rgba(255,59,48,0.12)" }}>
            <AlertTriangle size={14} className="text-error shrink-0 mt-0.5" />
            <div className="text-sm">
              <span className="text-error font-medium">请完成以下步骤：</span>
              <span className="text-text-secondary"> {getMissingSteps().join("、")}</span>
            </div>
          </div>
        )}
        </div>

        {/* Navigation */}
        <div className="setup-navigation flex items-center justify-between">
          <button onClick={()=>setCurrentStep(i=>Math.max(0,i-1))} disabled={currentStep===0 || saving}
            className="control-btn disabled:opacity-30">上一步</button>
          {currentStep<steps.length-1 ? (
            <button onClick={()=>setCurrentStep(i=>Math.min(steps.length-1,i+1))}
              disabled={!isCurrentStepValid || saving}
              className="primary-cta h-9">下一步 <ArrowRight size={13}/></button>
          ) : (
            <button onClick={handleComplete} disabled={saving || !isCurrentStepValid}
              className="primary-cta h-9">{saving?"保存中...":"完成设置"}</button>
          )}
        </div>
      </div>
    </div>
  );
}
