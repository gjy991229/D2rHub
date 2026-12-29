use super::nav_catalog;
use super::{NavMode, TemporaryDirectory};
use crate::{application::task_runtime::TaskHandle, downloads, state::SharedState};
use std::path::{Path, PathBuf};

pub(super) fn needed(source: Option<&Path>, mode: NavMode) -> Result<bool, String> {
    if let Some(dir) = source {
        for name in ["d2rhub-mod-manifest.json", "audio-telemetry-manifest.json"] {
            let path = dir.join(name);
            if !path.is_file() {
                continue;
            }
            let doc: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            let groups = crate::domain::mod_processing::parse_feature_groups(&doc)?;
            if let Some(existing) = groups.iter().find_map(|g| NavMode::from_id(&g.id)) {
                if existing != mode {
                    return Err("切换导航模式需要使用原始 Mod 重做".into());
                }
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(super) async fn prepare(
    app: &tauri::AppHandle,
    state: &SharedState,
    task: &TaskHandle,
    mode: NavMode,
    ceiling: u8,
) -> Result<(TemporaryDirectory, PathBuf), String> {
    let mode = format!("{mode:?}");
    let asset = nav_catalog::payload(&mode);
    let stage = TemporaryDirectory::create(
        std::env::temp_dir().join(format!("d2rhub-nav-{}", uuid::Uuid::new_v4())),
    )?;
    let zip = stage.path().join("nav.zip");
    downloads::download(app, state, &asset, &zip, task, ceiling)
        .await
        .map_err(|e| format!("下载 D2RNav 失败：{e}"))?;
    unpack(stage, &zip, task, &mode, &asset.version)
}

fn unpack(
    stage: TemporaryDirectory,
    zip: &Path,
    task: &TaskHandle,
    mode: &str,
    version: &str,
) -> Result<(TemporaryDirectory, PathBuf), String> {
    // A release is data only. Never pass executables, nested archives or
    // files outside the expected MPQ tree on to the generator.
    {
        let archive = zip::ZipArchive::new(std::fs::File::open(zip).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        for name in archive.file_names() {
            if name.ends_with('/') || name == "D2RNav/D2RNav.mpq/modinfo.json" {
                continue;
            }
            let rel = name
                .strip_prefix("D2RNav/D2RNav.mpq/data/")
                .ok_or("导航包目录结构不兼容")?;
            let ext = rel
                .rsplit('.')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if !matches!(
                ext.as_str(),
                "bin" | "txt" | "json" | "sprite" | "dt1" | "particles"
            ) {
                return Err(format!("导航包包含不支持的资源 {rel}"));
            }
        }
    }
    crate::mod_resources::extract(zip, stage.path(), "D2RNav", task)?;
    let base = stage.path().join(format!("v{version}"));
    std::fs::create_dir(&base).map_err(|e| e.to_string())?;
    let dir = base.join(mode);
    std::fs::rename(stage.path().join("D2RNav/D2RNav.mpq"), &dir).map_err(|e| e.to_string())?;
    Ok((stage, dir))
}

// Only newly prepared minimap-only outputs must be free of the other modes' overlays.
// A legacy installation remains usable while awaiting a manual update.
pub(super) fn validate_map_output(dir: &Path, name: &str) -> Result<(), String> {
    let root = dir.join(format!("{name}.mpq/data"));
    for rel in [
        "global/ui/layouts/d2rnavoverlayhd.json",
        "hd/global/ui/panel/hud_02/navwatch_full.sprite",
        "hd/global/ui/panel/hud_02/navwatch_full.lowend.sprite",
    ] {
        if root.join(rel).try_exists().map_err(|e| e.to_string())? {
            return Err(format!("小地图模式仍有冲突资源 {rel}，请检查加工器"));
        }
    }
    Ok(())
}

pub(super) fn validate(
    dir: &Path,
    name: &str,
    groups: &[super::GeneratorFeatureGroup],
) -> Result<(), String> {
    let mut modes = groups.iter().filter_map(|g| NavMode::from_id(&g.id));
    let Some(mode) = modes.next() else {
        return Ok(());
    };
    if modes.next().is_some() {
        return Err("Mod 同时声明多个导航模式".into());
    }
    let root = dir.join(format!("{name}.mpq/data"));
    for file in [
        "cs_light_bin_c.bin",
        "cs_light_grid_c.bin",
        "ps_global_attenuation_p.bin",
        "vs_ui_v.bin",
        "ps_ui_p.bin",
    ] {
        if !root
            .join("hd/shaders")
            .join(file)
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() > 0)
        {
            return Err(format!("缺少导航着色器 {file}"));
        }
    }
    if !mode.minimap_only() {
        for file in [
            "global/ui/layouts/d2rnavoverlayhd.json",
            "global/ui/layouts/hudpanelhd.json",
            "global/ui/layouts/controller/hudpanelhd.json",
            "hd/global/ui/panel/hud_02/navwatch_full.sprite",
            "hd/global/ui/panel/hud_02/navwatch_full.lowend.sprite",
        ] {
            if !root.join(file).is_file() {
                return Err(format!("缺少导航资源 {file}"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_map_output_rejects_overlay_assets_but_allows_custom_hud() {
        let stage = TemporaryDirectory::create(
            std::env::temp_dir().join(format!("nav-map-output-{}", uuid::Uuid::new_v4())),
        )
        .unwrap();
        let dir = stage.path().join("Test");
        let data = dir.join("Test.mpq/data");
        let layouts = data.join("global/ui/layouts");
        std::fs::create_dir_all(&layouts).unwrap();
        std::fs::write(layouts.join("hudpanelhd.json"), b"custom hud").unwrap();
        let automap = data.join("hd/global/ui/automap");
        std::fs::create_dir_all(&automap).unwrap();
        for icon in ["units.sprite", "units.lowend.sprite"] {
            std::fs::write(automap.join(icon), b"unit icons").unwrap();
        }
        validate_map_output(&dir, "Test").unwrap();
        for rel in [
            "global/ui/layouts/d2rnavoverlayhd.json",
            "hd/global/ui/panel/hud_02/navwatch_full.sprite",
            "hd/global/ui/panel/hud_02/navwatch_full.lowend.sprite",
        ] {
            let path = data.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"old layer").unwrap();
            assert!(validate_map_output(&dir, "Test").unwrap_err().contains(rel));
            std::fs::remove_file(path).unwrap();
        }
    }
    #[test]
    fn unpack_ignores_missing_or_unreadable_game_build() {
        use crate::application::task_runtime::{TaskRequest, TaskRuntime};
        use std::io::Write;
        for marker in [None, Some(&b"99999"[..]), Some(&[0xff, 0xfe][..])] {
            let stage = TemporaryDirectory::create(
                std::env::temp_dir().join(format!("nav-build-test-{}", uuid::Uuid::new_v4())),
            )
            .unwrap();
            let zip = stage.path().join("nav.zip");
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
            let options = zip::write::SimpleFileOptions::default();
            writer
                .start_file("D2RNav/D2RNav.mpq/data/hd/shaders/ps_ui_p.bin", options)
                .unwrap();
            writer.write_all(b"fixture").unwrap();
            if let Some(bytes) = marker {
                writer
                    .start_file(
                        "D2RNav/D2RNav.mpq/data/global/dataversionbuild.txt",
                        options,
                    )
                    .unwrap();
                writer.write_all(bytes).unwrap();
            }
            drop(writer.finish().unwrap());
            let runtime = TaskRuntime::new(4);
            let task = runtime
                .begin(TaskRequest::new("mod-resource-install"))
                .unwrap();
            let (_stage, dir) = unpack(stage, &zip, &task, "Map", "4.2.0").unwrap();
            assert!(dir.join("data/hd/shaders/ps_ui_p.bin").is_file());
        }
    }
    #[test]
    fn existing_navigation_is_reusable_regardless_of_version() {
        let stage = TemporaryDirectory::create(
            std::env::temp_dir().join(format!("nav-reuse-test-{}", uuid::Uuid::new_v4())),
        )
        .unwrap();
        for version in ["3.0.0", "99.0.0", "custom"] {
            let doc = serde_json::json!({"feature_groups":[{"id":"d2rnav_full","recipe_version":1,"fingerprint":format!("{version}-zhCN-Full")}]});
            std::fs::write(
                stage.path().join("d2rhub-mod-manifest.json"),
                doc.to_string(),
            )
            .unwrap();
            assert!(!needed(Some(stage.path()), NavMode::Full).unwrap());
            assert!(needed(Some(stage.path()), NavMode::Map).is_err());
        }
    }
    #[test]
    fn only_pinned_navigation_mirrors_are_accepted() {
        use nav_catalog::pinned;
        for mode in [
            NavMode::Full,
            NavMode::Map,
            NavMode::MapWalk,
            NavMode::Head,
            NavMode::Feet,
        ] {
            let mut p = nav_catalog::payload(&format!("{mode:?}"));
            assert!(pinned(&p));
            p.mirrors[0].url.push_str(".other");
            assert!(!pinned(&p));
        }
    }
    #[test]
    fn switching_or_removing_navigation_preserves_other_features() {
        use crate::domain::mod_processing::RequestedFeatureGroups;
        let doc = serde_json::json!({"feature_groups":[
            {"id":"d2rnav_full","recipe_version":1,"fingerprint":"4.0.0-zhCN-Full"},
            {"id":"party_loot","recipe_version":4,"fingerprint":crate::domain::mod_processing::PARTY_LOOT_FINGERPRINT}
        ]});
        for mode in [
            NavMode::Off,
            NavMode::Map,
            NavMode::MapWalk,
            NavMode::Head,
            NavMode::Feet,
        ] {
            let requested = RequestedFeatureGroups::with_navigation(
                Some(false),
                None,
                None,
                None,
                Some(true),
                None,
                None,
                None,
                Some(mode),
            )
            .unwrap();
            let (recipe, _) = super::super::rebuild::recipe(&doc, requested).unwrap();
            assert_eq!(recipe.nav_mode, Some(mode));
            assert!(recipe.party_loot);
            assert_eq!(
                recipe.generator_value().contains("d2rnav"),
                mode != NavMode::Off
            );
        }
    }
    #[test]
    #[ignore = "Requires D2RNAV_PACKAGES, D2RHUB_MOD_PROCESSOR and D2RHUB_LIGHTWEIGHT_GAME_ROOT"]
    fn release_navigation_matrix() {
        use crate::application::task_runtime::{TaskRequest, TaskRuntime};
        use crate::domain::mod_processing::{GeneratorReport, RequestedFeatureGroups};
        let packages = PathBuf::from(std::env::var("D2RNAV_PACKAGES").unwrap());
        let game = PathBuf::from(std::env::var("D2RHUB_LIGHTWEIGHT_GAME_ROOT").unwrap());
        let exe = std::env::var("D2RHUB_MOD_PROCESSOR").unwrap();
        for (mode, source) in [
            (NavMode::Full, "BoHub"),
            (NavMode::Head, "LiteHub"),
            (NavMode::Feet, "jcy"),
            (NavMode::Map, "NullHub"),
            (NavMode::MapWalk, "NullHub"),
        ] {
            let label = format!("{mode:?}");
            let asset = nav_catalog::payload(&label);
            let zip = packages.join(format!("D2RNav-{}-zhCN-{label}.zip", asset.version));
            downloads::verify(&zip, &asset).unwrap();
            let runtime = TaskRuntime::new(4);
            let task = runtime
                .begin(TaskRequest::new("mod-resource-install"))
                .unwrap();
            let stage = TemporaryDirectory::create(
                std::env::temp_dir().join(format!("nav-test-{}", uuid::Uuid::new_v4())),
            )
            .unwrap();
            let (stage, dir) = unpack(stage, &zip, &task, &label, &asset.version).unwrap();
            let inventory = std::env::var_os("D2RHUB_NAV_INVENTORY");
            let all = inventory.is_some();
            let features = RequestedFeatureGroups::with_navigation(
                Some(all),
                Some(all || mode == NavMode::Head),
                Some(all),
                Some(all),
                Some(all),
                Some(all),
                Some(all),
                Some(all),
                Some(mode),
            )
            .unwrap();
            let mut command = std::process::Command::new(&exe);
            command.args(["augment", "--game"]).arg(&game);
            if let Some(preset) = inventory {
                command
                    .arg("--inventory-preset")
                    .arg(preset)
                    .args(["--areas", "all"]);
            }
            let output = command
                .arg("--source")
                .arg(game.join("mods").join(source))
                .arg("--output")
                .arg(stage.path())
                .args([
                    "--name",
                    "NavTest",
                    "--features",
                    &features.generator_value(),
                    "--nav-dir",
                ])
                .arg(&dir)
                .arg("--events")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{source} {label}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let report: GeneratorReport = String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find_map(|v| serde_json::from_value(v["report"].clone()).ok())
                .unwrap();
            super::super::validate_generator_output(
                stage.path(),
                "NavTest",
                &report,
                features,
                &[],
            )
            .unwrap();
            assert_eq!(
                nav_catalog::installed(&report.feature_groups),
                Some(asset.version.clone())
            );
            if all {
                assert_eq!(report.feature_groups.len(), 9);
            }
            let data = stage.path().join("NavTest/NavTest.mpq/data");
            if mode.minimap_only() {
                let original = game
                    .join("mods")
                    .join(source)
                    .join(format!("{source}.mpq/data"));
                for icon in ["units.sprite", "units.lowend.sprite"] {
                    let rel = Path::new("hd/global/ui/automap").join(icon);
                    let mut expected = original.join(&rel);
                    if !expected.is_file() {
                        expected = dir.join("data").join(&rel);
                    }
                    assert_eq!(
                        downloads::digest(&data.join(&rel)).unwrap(),
                        downloads::digest(&expected).unwrap(),
                        "{source} {label} {icon}"
                    );
                }
            }
            for layout in ["hudpanelhd.json", "controller/hudpanelhd.json"] {
                let path = data.join("global/ui/layouts").join(layout);
                if mode.minimap_only() && !path.exists() {
                    continue;
                }
                let hud = std::fs::read_to_string(path).unwrap();
                assert_eq!(
                    hud.matches("NavWatchFullLayer").count(),
                    usize::from(!mode.minimap_only()),
                    "{source} {label} {layout}"
                );
            }
            // Navigation consumes the packaged town tiles even when the
            // source Mod has intentionally blanked environment resources.
            for rel in [
                "hd/shaders/cs_light_bin_c.bin",
                "hd/shaders/cs_light_grid_c.bin",
                "hd/shaders/ps_global_attenuation_p.bin",
                "hd/shaders/vs_ui_v.bin",
                "hd/shaders/ps_ui_p.bin",
                "global/tiles/act2/town/ground.dt1",
                "global/tiles/act3/docktown/ruinflr.dt1",
                "global/tiles/act4/mesa/floor.dt1",
            ] {
                assert_eq!(
                    downloads::digest(&data.join(rel)).unwrap(),
                    downloads::digest(&dir.join("data").join(rel)).unwrap(),
                    "{source} {label} {rel}"
                );
            }
            eprintln!("{source} {label} OK");
        }
    }
}
