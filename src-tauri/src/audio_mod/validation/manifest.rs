//! Reads processor manifest identity and recovers compatible historical metadata.
use crate::domain::mod_arguments::plain_mod_name;
use std::path::{Path, PathBuf};

pub(in crate::audio_mod) const MANIFEST_FILE_NAME: &str = "d2rhub-mod-manifest.json";
pub(in crate::audio_mod) const LEGACY_MANIFEST_FILE_NAME: &str = "audio-telemetry-manifest.json";
pub(in crate::audio_mod) const MANIFEST_FORMAT: &str = "d2r-audio-telemetry-mod";
pub(in crate::audio_mod) const PRODUCER_NAME: &str = "d2r-audio-mod";
pub(in crate::audio_mod) const REQUIRED_AUDIO_MOD_RECIPE_VERSION: u32 = 26;
pub(in crate::audio_mod) const LATEST_AUDIO_MOD_RECIPE_VERSION: u32 = 27;
pub(in crate::audio_mod) const FEATURE_GROUP_PROTOCOL_RECIPE_VERSION: u32 = 22;
#[derive(Debug)]
pub(super) struct OfficialUpdateMetadata {
    pub(super) recipe_version: Option<u32>,
    pub(super) build_mode: Option<String>,
    pub(super) source_mod_name: Option<String>,
    pub(super) feature_groups: Vec<String>,
}

pub(super) fn read_protocol_version(path: &Path) -> Result<u8, String> {
    let document: serde_json::Value = serde_json::from_slice(
        &std::fs::read(path).map_err(|error| format!("读取 {} 失败: {error}", path.display()))?,
    )
    .map_err(|error| format!("解析 {} 失败: {error}", path.display()))?;
    document
        .get("protocol_version")
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u8::try_from(value).ok())
        .ok_or_else(|| format!("{} 缺少协议版本", path.display()))
}

/// The source for a rebuild is the original base, not the last directory copied.
/// r26/r27 augmentations of vanilla Mods recorded an explicit null and the
/// copied Mod's own Excel path. Only older, absent fields need path inference.
pub(in crate::audio_mod) fn build_source(
    manifest: &serde_json::Value,
    mods_directory: &Path,
    mod_name: &str,
) -> Result<(Option<String>, Option<String>), String> {
    let mode = match manifest.get("build_mode") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(value))
            if matches!(value.as_str(), "minimal" | "augment") =>
        {
            Some(value.clone())
        }
        _ => return Err("加工清单的来源模式无效".into()),
    };
    let source = match manifest.get("source_mod_name") {
        Some(serde_json::Value::Null)
            if mode.as_deref() == Some("augment")
                && manifest["source_mod_copied"] == true
                && manifest["producer"] == PRODUCER_NAME
                && manifest["manifest_format"] == MANIFEST_FORMAT
                && manifest["mod_name"] == mod_name
                && matches!(manifest["recipe_version"].as_u64(), Some(26 | 27)) =>
        {
            return Ok((Some("minimal".into()), None));
        }
        Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(value)) => Some(plain_mod_name(value)?.to_string()),
        None if mode.as_deref() != Some("minimal") => infer_legacy_source(manifest, mods_directory)
            .filter(|name| !name.eq_ignore_ascii_case(mod_name)),
        None => None,
        _ => return Err("加工清单的来源 Mod 名称无效".into()),
    };
    Ok((mode, source))
}

fn infer_legacy_source(manifest: &serde_json::Value, mods_directory: &Path) -> Option<String> {
    if manifest["recipe_version"]
        .as_u64()
        .is_some_and(|v| v >= u64::from(FEATURE_GROUP_PROTOCOL_RECIPE_VERSION))
    {
        return None;
    }

    // 0.1.1–0.1.3 only recorded the copied Excel directory. Match that path against
    // direct installed Mod roots so old official releases can recover their source safely.
    let legacy_source = manifest
        .get("source_excel_directory")
        .and_then(serde_json::Value::as_str)?
        .replace('/', "\\");
    std::fs::read_dir(mods_directory)
        .ok()?
        .filter_map(Result::ok)
        .find_map(|entry| {
            if !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            plain_mod_name(&name).ok()?;
            let source_root = entry
                .path()
                .join(format!("{name}.mpq"))
                .to_string_lossy()
                .replace('/', "\\");
            let prefix = format!("{source_root}\\");
            legacy_source
                .get(..prefix.len())
                .is_some_and(|actual| actual.eq_ignore_ascii_case(&prefix))
                .then_some(name)
        })
}

pub(in crate::audio_mod) fn processing_manifest_path(mod_directory: &Path) -> Option<PathBuf> {
    [MANIFEST_FILE_NAME, LEGACY_MANIFEST_FILE_NAME]
        .iter()
        .map(|name| mod_directory.join(name))
        .find(|path| path.is_file())
}

pub(super) fn official_update_metadata(
    mods_directory: &Path,
    mod_name: &str,
) -> Option<OfficialUpdateMetadata> {
    let mod_name = plain_mod_name(mod_name).ok()?;
    let mod_directory = mods_directory.join(mod_name);
    if !mod_directory.is_dir() || !mod_directory.join(format!("{mod_name}.mpq")).is_dir() {
        return None;
    }
    let manifest_path = processing_manifest_path(&mod_directory)?;
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(manifest_path).ok()?).ok()?;
    update_metadata(&manifest, mods_directory, mod_name)
}

/// Legacy update eligibility never grants access to Hub product settings.
pub(in crate::audio_mod) fn legacy_update_without_settings(
    manifest: &serde_json::Value,
    mods_directory: &Path,
    mod_name: &str,
) -> bool {
    manifest["protocol_version"]
        .as_u64()
        .is_some_and(|protocol| {
            protocol > 0 && protocol <= u64::from(crate::rune_audio::protocol::PROTOCOL_VERSION)
        })
        && update_metadata(manifest, mods_directory, mod_name).is_some()
}

fn update_metadata(
    manifest: &serde_json::Value,
    mods_directory: &Path,
    mod_name: &str,
) -> Option<OfficialUpdateMetadata> {
    if manifest
        .get("protocol_version")
        .is_none_or(|value| value.as_u64().is_none())
    {
        return None;
    }
    match manifest.get("manifest_format") {
        None | Some(serde_json::Value::Null) => {}
        Some(serde_json::Value::String(format)) if format == MANIFEST_FORMAT => {}
        _ => return None,
    }
    match manifest.get("producer") {
        None | Some(serde_json::Value::Null) => {}
        Some(serde_json::Value::String(producer)) if producer == PRODUCER_NAME => {}
        _ => return None,
    }
    match manifest.get("mod_name") {
        None | Some(serde_json::Value::Null) => {}
        Some(serde_json::Value::String(recorded)) if recorded == mod_name => {}
        _ => return None,
    }
    let recipe_version = match manifest.get("recipe_version") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(u32::try_from(value.as_u64()?).ok()?),
    };
    let (build_mode, source_mod_name) = build_source(manifest, mods_directory, mod_name).ok()?;
    let groups = crate::domain::mod_processing::parse_feature_groups(manifest).ok()?;
    let feature_groups = groups.iter().map(|group| group.id.clone()).collect();
    Some(OfficialUpdateMetadata {
        recipe_version,
        build_mode,
        source_mod_name,
        feature_groups,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_mod::{self, TemporaryDirectory};
    use crate::rune_audio::{
        catalog::AREA_CATALOG_FILE_NAME, item_catalog::ITEM_CATALOG_FILE_NAME,
        protocol::PROTOCOL_VERSION,
    };
    use serde_json::{json, Value};
    use std::fs;

    fn temporary_mods() -> TemporaryDirectory {
        TemporaryDirectory::create(
            std::env::temp_dir().join(format!("hub-lineage-{}", uuid::Uuid::new_v4())),
        )
        .unwrap()
    }

    fn vanilla() -> Value {
        json!({
            "manifest_format": MANIFEST_FORMAT, "producer": PRODUCER_NAME,
            "mod_name": "Demo", "protocol_version": PROTOCOL_VERSION,
            "recipe_version": LATEST_AUDIO_MOD_RECIPE_VERSION,
            "build_mode":"minimal", "source_mod_name":null, "source_mod_copied":false,
            "feature_groups": [{"id":"audio_telemetry", "recipe_version":10,
                "fingerprint":"audio-v10;protocol=7;areas=none;track=runes;gain_mdb=-30000"}],
        })
    }

    fn write_mod(mods: &Path, doc: &Value) -> PathBuf {
        let dir = mods.join("Demo");
        fs::create_dir_all(dir.join("Demo.mpq/data/global")).unwrap();
        fs::write(
            dir.join(MANIFEST_FILE_NAME),
            serde_json::to_vec(doc).unwrap(),
        )
        .unwrap();
        for file in [AREA_CATALOG_FILE_NAME, ITEM_CATALOG_FILE_NAME] {
            fs::write(
                dir.join(file),
                json!({"protocol_version":PROTOCOL_VERSION}).to_string(),
            )
            .unwrap();
        }
        dir
    }

    #[test]
    fn explicit_null_keeps_vanilla_ancestry_and_never_infers_the_last_copy() {
        let mods = temporary_mods();
        let mut doc = vanilla();
        doc["build_mode"] = json!("augment");
        doc["source_mod_copied"] = json!(true);
        doc["source_excel_directory"] = json!(mods.path().join("Demo/Demo.mpq/data/global/excel"));
        for recipe in [26, 27] {
            doc["recipe_version"] = json!(recipe);
            let old = write_mod(mods.path(), &doc);
            let full = audio_mod::validate_audio_mod(mods.path(), "Demo").unwrap();
            let fast = audio_mod::validate_audio_mod_credential(mods.path(), "Demo").unwrap();
            for checked in [full, fast] {
                assert_eq!(checked.build_mode.as_deref(), Some("minimal"));
                assert!(checked.source_mod_name.is_none());
            }
            let metadata = official_update_metadata(mods.path(), "Demo").unwrap();
            assert_eq!(metadata.build_mode.as_deref(), Some("minimal"));
            assert!(metadata.source_mod_name.is_none());
            let stage = temporary_mods();
            let next = write_mod(stage.path(), &vanilla());
            crate::hub_mod_settings::inherit_preferences(&old, &next, "Demo").unwrap();
        }
        doc["source_mod_name"] = json!("Demo");
        // A named self-reference may be a lost third-party source.
        assert_eq!(
            build_source(&doc, mods.path(), "Demo")
                .unwrap()
                .0
                .as_deref(),
            Some("augment")
        );
        doc["source_mod_name"] = json!("../Other");
        assert!(build_source(&doc, mods.path(), "Demo").is_err());
        doc.as_object_mut().unwrap().remove("source_mod_name");
        doc.as_object_mut().unwrap().remove("recipe_version");
        assert_eq!(
            build_source(&doc, mods.path(), "Demo").unwrap(),
            (Some("augment".into()), None)
        );
    }

    #[test]
    fn legacy_updates_commit_without_inheriting_product_permissions() {
        for legacy in [
            json!({"protocol_version":PROTOCOL_VERSION - 1, "mod_name":"Demo"}),
            json!({"protocol_version":PROTOCOL_VERSION,"build_mode":"minimal"}),
            json!({"protocol_version":PROTOCOL_VERSION,"manifest_format":MANIFEST_FORMAT,"mod_name":"Demo"}),
        ] {
            let mods = temporary_mods();
            let old = write_mod(mods.path(), &legacy);
            let id = uuid::Uuid::new_v4().simple().to_string();
            let stage = mods.path().join(format!(".d2rhub-upgrade-stage-{id}"));
            let next = write_mod(&stage, &vanilla());
            let backup = mods.path().join(format!(".d2rhub-upgrade-backup-{id}"));
            assert!(audio_mod::compatibility(mods.path(), "-mod Demo -txt").update_required);
            crate::hub_mod_settings::inherit_preferences(&old, &next, "Demo").unwrap();
            assert!(!next.join("d2rhub-base-mod.json").exists());
            audio_mod::replace_audio_mod_directory(mods.path(), "Demo", &next, &backup, &[])
                .unwrap();
            assert!(audio_mod::compatibility(mods.path(), "-mod Demo -txt").ready);
            assert!(!backup.exists());
        }
        let mods = temporary_mods();
        let foreign = write_mod(
            mods.path(),
            &json!({"protocol_version":6, "producer":"foreign"}),
        );
        assert!(audio_mod::settings_source(mods.path(), "Demo").is_err());
        assert!(super::super::validate_recoverable_audio_mod_directory(
            mods.path(),
            "Demo",
            &foreign
        )
        .is_err());
    }
}
