use super::window_layout::WindowLayout;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadSource {
    #[default]
    Auto,
    Gitee,
    Github,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountRosterView {
    Cards,
    List,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiMotion {
    #[default]
    #[serde(alias = "system")]
    Full,
    Reduced,
}

use serde_json::Value;
use std::collections::BTreeMap;

/// Current on-disk configuration schema version.
///
/// The command/application layer owns migrations, while this domain module owns
/// the stable serialized shape and defaults.
pub(crate) const CURRENT_CONFIG_VERSION: u32 = 12;

pub(crate) const FEATURE_PROFILE_NORMAL: &str = "normal";
pub(crate) const FEATURE_PROFILE_MINIMAL: &str = "minimal";
pub(crate) const CURRENT_FEATURE_PROFILE_PROMPT_REVISION: u32 = 1;

pub(crate) const OPTIONAL_MODULE_OVERLAYS: &str = "overlays";
pub(crate) const OPTIONAL_MODULE_PET: &str = "pet";
pub(crate) const OPTIONAL_MODULE_AUTOMATION: &str = "automation";
pub(crate) const OPTIONAL_MODULE_ROOM_AUTOMATION: &str = "room-automation";
const OPTIONAL_MODULE_ORDER: [&str; 4] = [
    OPTIONAL_MODULE_OVERLAYS,
    OPTIONAL_MODULE_PET,
    OPTIONAL_MODULE_AUTOMATION,
    OPTIONAL_MODULE_ROOM_AUTOMATION,
];

/// These values are persistence defaults, not runtime feature registration.
/// Keeping them in the schema layer prevents the core configuration model from
/// depending on the optional audio telemetry implementation.
pub(crate) const DEFAULT_RUNE_AUDIO_TRACKED_CATEGORIES: [&str; 7] = [
    "runes", "gems", "charms", "jewels", "keys", "organs", "essences",
];
pub(crate) const DEFAULT_RUNE_AUDIO_TRACKED_CHARM_CODES: [&str; 3] = ["cm1", "cm2", "cm3"];

/// 无法自动判断归属的旧版单客户端路径。仅用于把迁移候选交给设置向导；
/// 用户明确选择国服或国际服之前，不得写回并覆盖旧配置文件。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyPathMigration {
    #[serde(default)]
    pub game_path: String,
    #[serde(default)]
    pub saved_games_path: String,
    #[serde(default)]
    pub battle_net_path: String,
}

/// Optional account-free recognition target. Missing means the legacy account target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalAudioTarget {
    pub edition: String,
    #[serde(default)]
    pub mod_name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchGroupMember {
    #[serde(default)]
    pub snapshot: Option<super::launch_scheme::AccountLaunchSnapshot>,
    pub account_id: String,
    /// None 表示由旧版启动组迁移而来，继续继承账号默认 Mod；Some("") 表示明确不使用 Mod。
    #[serde(default)]
    pub mod_args: Option<String>,
    /// 位置胶囊引用；None 可表示“不指定位置”。
    #[serde(default)]
    pub position_preset_id: Option<String>,
    /// 区分旧版缺失位置配置与新版明确选择“不指定位置”。
    #[serde(default)]
    pub position_configured: bool,
    /// 区分 v7 及更早方案的“继承账号画质”与 v8 明确保存的独立画质。
    #[serde(default)]
    pub graphics_configured: bool,
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub fps: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LaunchGroup {
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub environment: Option<super::launch_scheme::SchemeEnvironment>,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub account_ids: Vec<String>,
    /// 新版启动方案成员配置。account_ids 作为旧版本兼容镜像继续保留。
    #[serde(default)]
    pub members: Vec<LaunchGroupMember>,
}

/// Stable global configuration schema.
///
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchSchemeShortcut {
    pub group_id: String,
    pub shortcut: String,
}

/// Fields intentionally remain flat for on-disk compatibility. Optional
/// features may interpret their own fields, but the core can deserialize an old
/// configuration without loading those feature implementations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalConfig {
    #[serde(default)]
    pub launch_session: Option<super::launch_scheme::LaunchSession>,
    pub version: u32,
    #[serde(default)]
    pub cn_battle_net_path: String,
    /// 国服游戏安装目录。
    #[serde(default)]
    pub cn_game_path: String,
    /// 国服存档目录（通常以 Diablo II Resurrected (CN) 结尾）。
    #[serde(default)]
    pub cn_saved_games_path: String,
    /// 国际服游戏安装目录（亚服、美服、欧服共用）。
    #[serde(default)]
    pub global_game_path: String,
    /// 国际服存档目录（亚服、美服、欧服共用）。
    #[serde(default)]
    pub global_saved_games_path: String,
    /// 待用户确认归属的旧版路径。该状态存在时禁止持久化配置。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_path_migration: Option<LegacyPathMigration>,
    pub program_data_agent_path: String,
    pub app_data_roaming_bnet_path: String,
    pub accounts_dir: String,
    pub first_run_complete: bool,
    /// Product-level feature profile. Minimal mode keeps optional configuration
    /// intact while suppressing its UI and runtime projection.
    #[serde(default = "default_feature_profile")]
    pub feature_profile: String,
    /// Independent prompt revision so ordinary application releases do not ask
    /// users to choose a profile again.
    #[serde(default)]
    pub feature_profile_prompt_revision: u32,
    /// Explicitly installed optional modules. Runtime capability flags are
    /// always gated by this list so hidden settings cannot start background work.
    #[serde(default)]
    pub installed_optional_modules: Vec<String>,
    /// 浏览器可执行文件路径（Edge 或 Chrome）
    #[serde(default)]
    pub browser_path: String,
    /// 浏览器类型: "edge" | "chrome" | "" (未配置)
    #[serde(default)]
    pub browser_type: String,
    #[serde(default = "default_enable_bongo_cat")]
    pub enable_bongo_cat: bool,
    #[serde(default = "default_bongo_cat_chatterbox")]
    pub bongo_cat_chatterbox: bool,
    #[serde(default = "default_bongo_cat_scale")]
    pub bongo_cat_scale: f32,
    #[serde(default = "default_bongo_cat_skin")]
    pub bongo_cat_skin: String,
    #[serde(default = "default_bongo_cat_unlocked_skins")]
    pub bongo_cat_unlocked_skins: Vec<String>,
    /// 旧版合并开关，仅作为向后兼容字段保存；运行时读取下方两个独立开关。
    #[serde(default = "default_enable_overlay")]
    pub enable_overlay: bool,
    /// 邪恶区域播报悬浮窗。旧配置从 enable_overlay 迁移。
    #[serde(default = "default_enable_overlay")]
    pub enable_tz_overlay: bool,
    /// 音频遥测场景计时与掉落统计悬浮窗。旧配置从 enable_overlay 迁移。
    #[serde(default = "default_enable_overlay")]
    pub enable_stats_overlay: bool,
    /// 主题选择: "onyx" | "light" | "midnight" | "forest" | "sand" | "pink"
    #[serde(default = "default_theme")]
    pub theme: String,
    /// 悬浮窗主题选择: "onyx" | "light" | "midnight" | "forest" | "sand" | "pink"
    #[serde(default = "default_theme")]
    pub theme_overlay: String,
    /// 是否在登录后/流程结束后自动关闭浏览器，以及在启动前做清理
    #[serde(default = "default_auto_close_browser")]
    pub auto_close_browser: bool,
    /// 在批次启动过半和结束时整理已成功启动窗口的工作集。
    #[serde(
        default = "default_launch_trim_memory",
        alias = "stilllite_trim_memory"
    )]
    pub launch_trim_memory: bool,
    /// 多开完成后重新打开并保留的战网模式账号；None 表示关闭。
    #[serde(default)]
    pub keep_battle_net_account_id: Option<String>,
    /// 是否在每天启动时自动检查更新
    #[serde(default = "default_enable_auto_update")]
    pub enable_auto_update: bool,
    #[serde(default)]
    pub download_source: DownloadSource,
    /// 是否首次启动（自动弹出帮助文档）
    #[serde(default = "default_first_launch")]
    pub first_launch: bool,
    /// Timer display preference; missing values retain the seconds display.
    #[serde(default)]
    pub combat_time_format: String,
    /// 是否启用按 D2R 进程捕获的符文声纹识别。
    #[serde(default)]
    pub rune_audio_enabled: bool,
    #[serde(default)]
    pub hostile_auto_restart_enabled: bool,
    #[serde(default = "default_hostile_restart_all_windows")]
    pub hostile_auto_restart_all_windows: bool,
    /// 被监控的账号 ID（对应 account.json 中的 id）。
    #[serde(default)]
    pub rune_audio_target_account: String,
    /// Separate from the saved account target so changing modes never edits an account.
    #[serde(default)]
    pub rune_audio_external_target: Option<ExternalAudioTarget>,
    /// Gold 码相关识别阈值。
    #[serde(default = "default_rune_audio_detection_threshold")]
    pub rune_audio_detection_threshold: f32,
    /// Drop categories decoded and persisted by the audio monitor.
    #[serde(default = "default_rune_audio_tracked_categories")]
    pub rune_audio_tracked_categories: Vec<String>,
    /// 最低记录符文编号（含）；低于该编号的有效声纹只诊断、不入库。
    #[serde(default = "default_rune_audio_min_rune_number")]
    pub rune_audio_min_rune_number: u32,
    /// 最低记录宝石等级（1=碎裂，5=完美）。
    #[serde(default = "default_rune_audio_min_gem_level")]
    pub rune_audio_min_gem_level: u32,
    /// 独立记录的护身符基础代码；旧配置默认三种全部记录。
    #[serde(default = "default_rune_audio_tracked_charm_codes")]
    pub rune_audio_tracked_charm_codes: Vec<String>,
    /// 快捷键绑定 JSON: {"1": "Ctrl+1", "2": "Ctrl+2", ...} ，key 为账号位置序号（1-based）
    /// 空字符串表示从未配置过（首次启动时自动迁移为默认值）
    #[serde(default)]
    pub shortcut_bindings_json: String,
    #[serde(default)]
    pub launch_scheme_shortcuts: Vec<LaunchSchemeShortcut>,
    /// Main-window toggle shortcut. Keep the persisted name for compatibility.
    #[serde(default)]
    pub show_main_window_shortcut: String,
    /// Legacy hide-only shortcut, migrated only when the show shortcut is empty.
    #[serde(default)]
    pub hide_main_window_shortcut: String,
    /// 悬浮窗透明度 (10-100, 默认 95)
    #[serde(default = "default_opacity")]
    pub overlay_opacity: u8,
    /// 主界面透明度 (10-100, 默认 95)
    #[serde(default = "default_opacity")]
    pub main_opacity: u8,
    /// 界面字体缩放 ("small" / "default" / "large")
    #[serde(default = "default_font_scale")]
    pub font_scale: String,
    #[serde(default)]
    pub ui_motion: UiMotion,
    /// 是否为每个游戏账号窗口设置独立的任务栏 AppUserModelID。
    #[serde(default)]
    pub separate_game_taskbar_icons: bool,
    /// 应用界面语言 ("zh-CN" / "en-US")
    #[serde(default = "default_app_language")]
    pub app_language: String,
    /// Missing on older installations that stored their selection in the WebView.
    #[serde(default)]
    pub account_roster_view: Option<AccountRosterView>,
    /// Agent 处理策略: 1=延时终止, 2=按旧进程数阈值终止, 3=不主动终止。
    /// 适用于发出 Battle.net 游戏启动指令前的会话清理，以及关锁连续失败后的兜底。
    #[serde(default = "default_agent_mode")]
    pub agent_mode: u8,
    /// 模式1: 首次终止 Agent 前等待秒数 (秒), 0-30, 默认 1.0；也用于关锁失败后的延迟兜底。
    #[serde(default = "default_agent_delay_secs")]
    pub agent_delay_secs: f64,
    /// 兼容旧配置字段：模式2在发出游戏启动指令前，战网进程数达到此阈值时终止 Agent。
    #[serde(default = "default_agent_threshold")]
    pub agent_threshold: u32,
    /// 可复用的账号启动组合。账号启动顺序由账号卡片当前排序决定。
    #[serde(default)]
    pub launch_groups: Vec<LaunchGroup>,
    /// 固定在主界面操作栏上的常用启动方案，顺序即展示顺序。
    #[serde(default)]
    pub favorite_launch_group_ids: Vec<String>,
    #[serde(default)]
    pub window_layout_enabled: bool,
    #[serde(default)]
    pub active_window_layout_id: Option<String>,
    #[serde(default)]
    pub window_layouts: Vec<WindowLayout>,
    #[serde(default)]
    pub window_frame_profiles: Vec<super::window_layout::WindowFrameProfile>,
    /// Same-version fields owned by a branch or optional module that this build
    /// does not understand yet. Flattening keeps unrelated saves lossless until
    /// the owning module can import them into its versioned sidecar.
    #[serde(default, flatten)]
    pub(crate) preserved_unknown_fields: BTreeMap<String, Value>,
}

fn default_font_scale() -> String {
    "default".to_string()
}

fn default_app_language() -> String {
    "zh-CN".to_string()
}

fn default_feature_profile() -> String {
    FEATURE_PROFILE_NORMAL.to_string()
}

fn default_opacity() -> u8 {
    95
}

fn default_rune_audio_detection_threshold() -> f32 {
    0.56
}

fn default_rune_audio_tracked_categories() -> Vec<String> {
    DEFAULT_RUNE_AUDIO_TRACKED_CATEGORIES
        .into_iter()
        .map(str::to_string)
        .collect()
}

fn default_rune_audio_min_rune_number() -> u32 {
    1
}

fn default_rune_audio_min_gem_level() -> u32 {
    1
}

fn default_rune_audio_tracked_charm_codes() -> Vec<String> {
    DEFAULT_RUNE_AUDIO_TRACKED_CHARM_CODES
        .into_iter()
        .map(str::to_string)
        .collect()
}

fn default_agent_mode() -> u8 {
    1
}

fn default_agent_delay_secs() -> f64 {
    1.0
}

fn default_agent_threshold() -> u32 {
    5
}

fn default_theme() -> String {
    "light".to_string()
}

pub(crate) fn default_enable_overlay() -> bool {
    // This function is a serde fallback for configurations written before
    // the overlay switches were persisted. Fresh installations use the
    // explicit values in `GlobalConfig::default()` below.
    true
}

fn default_hostile_restart_all_windows() -> bool {
    true
}

fn default_auto_close_browser() -> bool {
    true
}

fn default_launch_trim_memory() -> bool {
    true
}

fn default_enable_auto_update() -> bool {
    true
}

fn default_first_launch() -> bool {
    true
}

pub(crate) fn default_enable_bongo_cat() -> bool {
    // Preserve the historical value when an old configuration omitted the
    // field. Fresh installations still start with the optional module off.
    true
}

fn default_bongo_cat_chatterbox() -> bool {
    true
}

fn default_bongo_cat_scale() -> f32 {
    1.0
}

fn default_bongo_cat_skin() -> String {
    "original".to_string()
}

fn default_bongo_cat_unlocked_skins() -> Vec<String> {
    vec!["original".to_string()]
}

impl GlobalConfig {
    pub(crate) fn main_window_shortcut(&self) -> &str {
        if self.show_main_window_shortcut.trim().is_empty() {
            self.hide_main_window_shortcut.trim()
        } else {
            self.show_main_window_shortcut.trim()
        }
    }

    pub(crate) fn normalize_main_window_shortcut(&mut self) -> bool {
        let shortcut = self.main_window_shortcut().to_string();
        let changed = self.show_main_window_shortcut != shortcut
            || !self.hide_main_window_shortcut.is_empty();
        self.show_main_window_shortcut = shortcut;
        self.hide_main_window_shortcut.clear();
        changed
    }

    pub(crate) fn optional_module_installed(&self, module_id: &str) -> bool {
        self.installed_optional_modules
            .iter()
            .any(|installed| installed == module_id)
    }

    pub(crate) fn feature_profile_decided(&self) -> bool {
        self.feature_profile_prompt_revision >= CURRENT_FEATURE_PROFILE_PROMPT_REVISION
            && matches!(
                self.feature_profile.as_str(),
                FEATURE_PROFILE_NORMAL | FEATURE_PROFILE_MINIMAL
            )
    }

    /// Runtime projection of optional-module intent. Raw installation and
    /// enablement fields stay untouched so returning to normal mode restores
    /// the user's previous configuration exactly.
    pub(crate) fn optional_features_runtime_allowed(&self) -> bool {
        self.feature_profile_decided() && self.feature_profile == FEATURE_PROFILE_NORMAL
    }

    pub(crate) fn optional_module_runtime_allowed(&self, module_id: &str) -> bool {
        self.optional_features_runtime_allowed() && self.optional_module_installed(module_id)
    }

    pub(crate) fn normalize_feature_profile(&mut self) -> bool {
        if self.feature_profile == FEATURE_PROFILE_NORMAL
            || self.feature_profile == FEATURE_PROFILE_MINIMAL
        {
            return false;
        }
        self.feature_profile = FEATURE_PROFILE_NORMAL.to_string();
        self.feature_profile_prompt_revision = 0;
        true
    }

    /// Canonicalizes module identities and closes every legacy path that could
    /// request an optional runtime without its owning settings module.
    pub(crate) fn normalize_optional_module_configuration(&mut self) -> bool {
        let mut normalized = OPTIONAL_MODULE_ORDER
            .into_iter()
            .filter(|module_id| self.optional_module_installed(module_id))
            .map(str::to_string)
            .collect::<Vec<_>>();
        if normalized
            .iter()
            .any(|module_id| module_id == OPTIONAL_MODULE_AUTOMATION)
            && !normalized
                .iter()
                .any(|module_id| module_id == OPTIONAL_MODULE_OVERLAYS)
        {
            normalized.insert(0, OPTIONAL_MODULE_OVERLAYS.to_string());
        }

        let mut changed = normalized != self.installed_optional_modules;
        self.installed_optional_modules = normalized;

        let overlays_installed = self.optional_module_installed(OPTIONAL_MODULE_OVERLAYS);
        let automation_installed = self.optional_module_installed(OPTIONAL_MODULE_AUTOMATION);
        let pet_installed = self.optional_module_installed(OPTIONAL_MODULE_PET);

        if !overlays_installed && self.enable_tz_overlay {
            self.enable_tz_overlay = false;
            changed = true;
        }
        if (!overlays_installed || !automation_installed) && self.enable_stats_overlay {
            self.enable_stats_overlay = false;
            changed = true;
        }
        if !automation_installed && self.hostile_auto_restart_enabled {
            self.hostile_auto_restart_enabled = false;
            changed = true;
        }
        if !automation_installed && self.rune_audio_enabled {
            self.rune_audio_enabled = false;
            changed = true;
        }
        if !pet_installed && self.enable_bongo_cat {
            self.enable_bongo_cat = false;
            changed = true;
        }

        let combined_overlay_enabled = self.enable_tz_overlay || self.enable_stats_overlay;
        if self.enable_overlay != combined_overlay_enabled {
            self.enable_overlay = combined_overlay_enabled;
            changed = true;
        }
        changed
    }
}

impl Default for GlobalConfig {
    fn default() -> Self {
        Self {
            launch_session: None,
            version: CURRENT_CONFIG_VERSION,
            cn_battle_net_path: String::new(),
            cn_game_path: String::new(),
            cn_saved_games_path: String::new(),
            global_game_path: String::new(),
            global_saved_games_path: String::new(),
            legacy_path_migration: None,
            program_data_agent_path: String::new(),
            app_data_roaming_bnet_path: String::new(),
            accounts_dir: String::new(),
            first_run_complete: false,
            feature_profile: FEATURE_PROFILE_NORMAL.to_string(),
            feature_profile_prompt_revision: 0,
            installed_optional_modules: Vec::new(),
            browser_path: String::new(),
            browser_type: String::new(),
            enable_bongo_cat: false,
            bongo_cat_chatterbox: true,
            bongo_cat_scale: 1.0,
            bongo_cat_skin: "original".to_string(),
            bongo_cat_unlocked_skins: vec!["original".to_string()],
            enable_overlay: false,
            enable_tz_overlay: false,
            enable_stats_overlay: false,
            theme: "light".to_string(),
            theme_overlay: "light".to_string(),
            auto_close_browser: true,
            launch_trim_memory: true,
            keep_battle_net_account_id: None,
            enable_auto_update: true,
            download_source: DownloadSource::Auto,
            first_launch: true,
            combat_time_format: "seconds".into(),
            rune_audio_enabled: false,
            hostile_auto_restart_enabled: false,
            hostile_auto_restart_all_windows: true,
            rune_audio_target_account: String::new(),
            rune_audio_external_target: None,
            rune_audio_detection_threshold: default_rune_audio_detection_threshold(),
            rune_audio_tracked_categories: default_rune_audio_tracked_categories(),
            rune_audio_min_rune_number: default_rune_audio_min_rune_number(),
            rune_audio_min_gem_level: default_rune_audio_min_gem_level(),
            rune_audio_tracked_charm_codes: default_rune_audio_tracked_charm_codes(),
            shortcut_bindings_json: r#"{"1":"Ctrl+1","2":"Ctrl+2","3":"Ctrl+3"}"#.to_string(),
            launch_scheme_shortcuts: Vec::new(),
            show_main_window_shortcut: String::new(),
            hide_main_window_shortcut: String::new(),
            overlay_opacity: 95,
            main_opacity: 95,
            font_scale: "default".to_string(),
            ui_motion: UiMotion::Full,
            separate_game_taskbar_icons: false,
            app_language: "zh-CN".to_string(),
            account_roster_view: None,
            agent_mode: 1,
            agent_delay_secs: 1.0,
            agent_threshold: 5,
            launch_groups: Vec::new(),
            favorite_launch_group_ids: Vec::new(),
            window_layout_enabled: false,
            active_window_layout_id: None,
            window_layouts: Vec::new(),
            window_frame_profiles: Vec::new(),
            preserved_unknown_fields: BTreeMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{GlobalConfig, CURRENT_CONFIG_VERSION};

    #[test]
    fn legacy_minimal_shape_accepts_missing_optional_fields_and_unknown_fields() {
        let legacy = serde_json::json!({
            "version": 1,
            "program_data_agent_path": "C:\\ProgramData\\Battle.net\\Agent",
            "app_data_roaming_bnet_path": "C:\\Users\\tester\\AppData\\Roaming\\Battle.net",
            "accounts_dir": "C:\\D2RHub\\accounts",
            "first_run_complete": true,
            "game_path": "D:\\Games\\Diablo II Resurrected",
            "future_optional_module": { "enabled": true }
        });

        let config: GlobalConfig = serde_json::from_value(legacy)
            .expect("old config with unknown fields must remain readable");

        assert_eq!(config.version, 1);
        assert!(config.browser_path.is_empty());
        assert!(config.enable_overlay);
        assert!(config.enable_tz_overlay);
        assert!(config.enable_stats_overlay);
        assert_eq!(config.theme, "light");
        assert!(config.hostile_auto_restart_all_windows);
        assert!(GlobalConfig::default().hostile_auto_restart_all_windows);
        assert_eq!(
            config.rune_audio_tracked_categories,
            ["runes", "gems", "charms", "jewels", "keys", "organs", "essences"]
        );
        assert_eq!(config.rune_audio_tracked_charm_codes, ["cm1", "cm2", "cm3"]);
        assert_eq!(
            config.preserved_unknown_fields["future_optional_module"],
            serde_json::json!({ "enabled": true })
        );
    }

    #[test]
    fn schema_round_trip_is_idempotent_after_defaults_are_materialized() {
        let legacy = serde_json::json!({
            "version": CURRENT_CONFIG_VERSION,
            "program_data_agent_path": "agent",
            "app_data_roaming_bnet_path": "roaming",
            "accounts_dir": "accounts",
            "first_run_complete": false,
            "enable_overlay": false,
            "hostile_auto_restart_all_windows": false,
            "unknown_legacy_marker": "ignored"
        });

        let first: GlobalConfig = serde_json::from_value(legacy).unwrap();
        assert!(!first.hostile_auto_restart_all_windows);
        let first_serialized = serde_json::to_value(&first).unwrap();
        let second: GlobalConfig = serde_json::from_value(first_serialized.clone()).unwrap();
        let second_serialized = serde_json::to_value(&second).unwrap();

        assert_eq!(first_serialized, second_serialized);
        assert_eq!(first_serialized["unknown_legacy_marker"], "ignored");
        assert!(first_serialized.get("legacy_path_migration").is_none());
    }
}
