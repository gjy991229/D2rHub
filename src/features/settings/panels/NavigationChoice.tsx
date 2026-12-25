import { navigationModes, type NavMode } from "../../mods/featureContract";
import { ModFeatureChoice } from "./ModFeatureChoice";

export function NavigationChoice({ en, available, disabled, mode, onChange }: {
  en: boolean; available: boolean; disabled: boolean; mode?: NavMode; onChange: (mode: NavMode) => void;
}) {
  const enabled = !!mode && mode !== "Off";
  const labels = en ? ["Full screen", "Minimap", "Above character", "At feet"] : ["全屏", "小地图", "头顶", "脚下"];
  return <div className="mod-feature-with-options">
    <ModFeatureChoice title={en ? "D2RNav navigation and monster markers" : "D2RNav 导航与怪物标记"}
      detail={!available ? (en ? "Requires a newer processor." : "需使用支持导航的加工器。")
        : en ? "Downloads the Chinese preset on demand and replaces conflicting shaders."
          : "按需下载简中预设，覆盖同路径着色器。更新或切换模式会从原始 Mod 重做。"}
      checked={enabled} disabled={disabled || !available}
      onChange={checked => onChange(checked ? "Full" : "Off")} />
    {enabled && <div className="mod-feature-options">
      <label>{en ? "Navigation mode" : "导航模式"}
        <select className="settings-input" value={mode} disabled={disabled || !available} onChange={event => onChange(event.target.value as NavMode)}>
          {navigationModes.map((value, i) => <option key={value} value={value}>{labels[i]}</option>)}
        </select>
      </label>
    </div>}
  </div>;
}
