//! Scheme writes are explicit. Launch projects a copy into the working module
//! settings; those modules have no path back to the saved recipe.
use crate::application::multi_instance::{
    LaunchAccountEntry, LaunchAccountOverrides, LaunchBatchPlan,
};
use crate::{
    commands::{account::AccountManager, global_config::mutate_loaded_global_config},
    domain::{
        config::LaunchGroup,
        launch_scheme::{LaunchSession, SchemeEnvironment},
    },
    error::AppError,
    state::SharedState,
};
use tauri::Manager;

pub(super) enum PreparedScheme {
    Defaults {
        account_ids: Vec<String>,
        reason: String,
    },
    Saved {
        entries: Vec<LaunchAccountEntry>,
        session_id: String,
    },
}

#[tauri::command]
pub(crate) fn save_launch_scheme(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    mut scheme: LaunchGroup,
    expected_revision: Option<u64>,
) -> Result<LaunchGroup, AppError> {
    if scheme.id.trim().is_empty() || scheme.name.trim().is_empty() || scheme.members.is_empty() {
        return Err(AppError::ConfigWriteError(
            "请输入方案名称并选择账号".into(),
        ));
    }
    scheme.name = scheme.name.trim().into();
    scheme.account_ids = scheme
        .members
        .iter()
        .map(|member| member.account_id.clone())
        .collect();
    let config = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("配置尚未加载".into()))?;
    let environment = scheme
        .environment
        .as_ref()
        .ok_or_else(|| AppError::ConfigWriteError("请补全方案的跟房、识别和布局设置".into()))?;
    environment.validate(&scheme, &config)?;
    let mut ids = std::collections::HashSet::new();
    for member in &mut scheme.members {
        AccountManager::validate_account_id(&member.account_id)?;
        if !ids.insert(&member.account_id) {
            return Err(AppError::ConfigWriteError("方案账号重复".into()));
        }
        let account = AccountManager::load_meta(&config.accounts_dir, &member.account_id)?;
        let snapshot = member
            .snapshot
            .as_mut()
            .ok_or_else(|| AppError::ConfigWriteError("请等待账号设置加载完成".into()))?;
        // Installation/identity migration belongs to account management.
        let current_region =
            crate::launch_context::resolve_account_region(&config, account.region.as_deref())?;
        let saved_region = snapshot
            .region
            .as_deref()
            .map(crate::domain::account::GameRegion::parse)
            .transpose()?
            .unwrap_or(current_region);
        snapshot.region = Some(saved_region.canonical().into());
        if saved_region != current_region
            && crate::domain::account::AuthMode::parse(account.auth_mode.as_deref())?
                == crate::domain::account::AuthMode::BattleNet
        {
            return Err(AppError::ConfigWriteError(
                "只有 Token 和 Steam 账号支持在方案中独立选择国际服区服".into(),
            ));
        }
        if saved_region.edition() != current_region.edition() {
            return Err(AppError::ConfigWriteError(
                "方案不能改变账号的国服/国际服身份".into(),
            ));
        }
    }
    scheme.revision = expected_revision
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| AppError::ConfigWriteError("方案版本溢出".into()))?;
    mutate_loaded_global_config(state.inner(), &app, |config| {
        let existing = config
            .launch_groups
            .iter()
            .position(|group| group.id == scheme.id);
        if existing.map(|index| config.launch_groups[index].revision) != expected_revision {
            return Err(AppError::ConfigWriteError(
                "方案已被修改或删除，请重新打开编辑".into(),
            ));
        }
        if let Some(index) = existing {
            config.launch_groups[index] = scheme.clone();
        } else {
            config.launch_groups.push(scheme.clone());
        }
        Ok(true)
    })?;
    Ok(scheme)
}

#[tauri::command]
pub(crate) fn delete_launch_scheme(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    id: String,
    expected_revision: u64,
) -> Result<(), AppError> {
    mutate_loaded_global_config(state.inner(), &app, |config| {
        let index = config
            .launch_groups
            .iter()
            .position(|group| group.id == id)
            .ok_or_else(|| AppError::ConfigWriteError("方案已删除".into()))?;
        if config.launch_groups[index].revision != expected_revision {
            return Err(AppError::ConfigWriteError("方案已修改，请重新打开".into()));
        }
        config.launch_groups.remove(index);
        for binding in &mut config.launch_scheme_shortcuts {
            if binding.group_id == id {
                binding.group_id.clear();
                binding.shortcut.clear();
            }
        }
        config
            .favorite_launch_group_ids
            .retain(|candidate| candidate != &id);
        Ok(true)
    })?;
    Ok(())
}

pub(crate) fn room_manager(
    app: &tauri::AppHandle,
) -> Option<std::sync::Arc<crate::capabilities::room_automation_runtime::RoomAutomationManager>> {
    crate::capabilities::initialize_room_automation_if_installed(app);
    app.try_state::<crate::capabilities::room_automation_runtime::RoomAutomationCommandState>()
        .and_then(|slot| slot.manager().ok())
}

#[tauri::command]
pub(crate) fn get_launch_scheme_defaults(
    state: tauri::State<'_, SharedState>,
) -> Result<SchemeEnvironment, AppError> {
    let config = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("配置尚未加载".into()))?;
    let mut settings = crate::domain::launch_scheme::settings_snapshot(&config);
    settings.insert("rune_audio_target_account".into(), "".into());
    settings.insert("keep_battle_net_account_id".into(), serde_json::Value::Null);
    Ok(SchemeEnvironment {
        schema_version: crate::domain::launch_scheme::SCHEME_SCHEMA_VERSION,
        settings,
        room: Default::default(),
        layout_id: None,
    })
}

/// These entries are ephemeral. The session and the retry payload retain the recipe.
pub(super) fn apply_once_mods(
    entries: &mut [LaunchAccountEntry],
    choices: &std::collections::HashMap<String, String>,
) -> Result<(), AppError> {
    for (id, args) in choices {
        let member = entries
            .iter_mut()
            .find(|entry| &entry.account_id == id)
            .ok_or_else(|| {
                AppError::ConfigReadError("临时 Mod 只能用于本次选中的方案成员".into())
            })?;
        let values = member
            .overrides
            .get_or_insert_with(|| LaunchAccountOverrides {
                snapshot: None,
                mod_args: String::new(),
                position_preset_id: None,
                resolution: None,
                fps: None,
            });
        values.mod_args.clone_from(args);
    }
    Ok(())
}

/// Read-only preflight and the durable working-copy commit happen under one
/// launch admission lease. No frontend supplied entries are trusted here.
pub(super) fn prepare_scheme_launch(
    app: &tauri::AppHandle,
    state: &tauri::State<'_, SharedState>,
    id: &str,
    revision: u64,
    requested: Option<&[String]>,
    preflight: &mut super::launch::LaunchPreflight,
) -> Result<PreparedScheme, AppError> {
    let config = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("配置尚未加载".into()))?;
    let scheme = config
        .launch_groups
        .iter()
        .find(|scheme| scheme.id == id && scheme.revision == revision)
        .cloned()
        .ok_or_else(|| AppError::ConfigReadError("方案已修改，请刷新后再启动".into()))?;
    let account_ids = selected_members(&scheme, requested)?;
    if requested.is_none() && account_ids.len() != scheme.account_ids.len() {
        preflight.warn(
            &account_ids[0],
            "scheme",
            "已跳过无效或重复的方案成员，继续启动其余账号",
        );
    }
    let has_temporary_mods = !preflight.once_mods.is_empty();
    let defaults = |reason: String| {
        if has_temporary_mods {
            return Err(AppError::ConfigReadError(format!(
                "临时 Mod 未应用，已停止本次启动：{reason}"
            )));
        }
        Ok(PreparedScheme::Defaults {
            account_ids: account_ids.clone(),
            reason,
        })
    };
    let Some(_activation) = state.runtime_activation_lock.try_lock() else {
        return defaults("模块配置正在更新".into());
    };
    if state
        .scheme_recovery_pending
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return defaults("上次方案未完成恢复".into());
    }
    let Some(mut environment) = scheme.environment.clone() else {
        return defaults("旧方案未保存运行配置".into());
    };
    if let Some(id) = &environment.layout_id {
        if !config
            .window_layouts
            .iter()
            .any(|layout| &layout.id == id && layout.validate().is_ok())
        {
            preflight.warn(
                &account_ids[0],
                "layout",
                "方案布局不可用，已跳过布局并保留其他启动设置",
            );
            environment.layout_id = None;
        }
    }
    if let Err(error) = environment.validate(&scheme, &config) {
        return defaults(error.to_string());
    }
    let manager = room_manager(app);
    if manager.is_none()
        && config
            .optional_module_runtime_allowed(crate::domain::config::OPTIONAL_MODULE_ROOM_AUTOMATION)
        && (!environment.room.primary_account_id.is_empty()
            || !environment.room.follower_account_ids.is_empty())
    {
        return defaults("自动跟房模块暂不可用".into());
    }
    if manager
        .as_ref()
        .is_some_and(|manager| manager.get_status().running)
    {
        return defaults("当前跟房任务正在运行".into());
    }
    let previous_room = manager.as_ref().map(|manager| manager.get_config());
    let resolved_room = previous_room
        .as_ref()
        .filter(|_| {
            config.optional_module_runtime_allowed(
                crate::domain::config::OPTIONAL_MODULE_ROOM_AUTOMATION,
            )
        })
        .map(|snapshot| environment.room.project(&snapshot.config));
    if let Some(room) = &resolved_room {
        if let Err(error) = room.validate(std::iter::empty::<&str>()) {
            return defaults(error.to_string());
        }
    }
    let mut members = scheme.members.clone();
    members.retain(|member| account_ids.contains(&member.account_id));
    if members.len() != account_ids.len() {
        return defaults("方案的成员列表不完整".into());
    }
    for member in &mut members {
        if let Some(snapshot) = member.snapshot.as_mut() {
            if member.graphics_configured && snapshot.game_settings.is_empty() {
                if let Ok(settings) = crate::commands::settings::account_default_settings(
                    state.inner(),
                    &member.account_id,
                ) {
                    snapshot.game_settings = settings.into_iter().collect();
                }
            }
        }
    }
    let session = LaunchSession {
        id: uuid::Uuid::new_v4().to_string(),
        scheme: scheme.clone(),
        started_at: chrono::Utc::now().to_rfc3339(),
        processes: config
            .launch_session
            .as_ref()
            .filter(|previous| {
                previous.scheme.id == scheme.id && previous.scheme.revision == revision
            })
            .map(|previous| previous.processes.clone())
            .unwrap_or_default(),
        members: members.clone(),
    };
    let session_id = session.id.clone();
    let entries: Vec<_> = members
        .into_iter()
        .map(|member| {
            let overrides = member.snapshot.map(|snapshot| LaunchAccountOverrides {
                snapshot: Some(snapshot),
                mod_args: member.mod_args.unwrap_or_default(),
                position_preset_id: None,
                resolution: member.resolution,
                fps: member.fps,
            });
            if overrides.is_none() {
                preflight.warn(
                    &member.account_id,
                    "scheme",
                    "账号缺少方案快照，本账号使用默认设置启动",
                );
            }
            LaunchAccountEntry {
                account_id: member.account_id,
                overrides,
            }
        })
        .collect();
    let mut effective_entries = entries.clone();
    apply_once_mods(&mut effective_entries, &preflight.once_mods)?;
    let plan = LaunchBatchPlan::from_request(None, Some(effective_entries))?;
    let can_start = account_ids.iter().any(|id| {
        let Ok(original) = AccountManager::load_meta(&config.accounts_dir, id) else {
            return false;
        };
        let effective = match super::launch::resolve_launch_entry(&config, &plan, &original, false)
        {
            Ok((effective, _)) => effective,
            Err(_) if preflight.once_mods.contains_key(id) => return false,
            Err(_) => original,
        };
        super::launch::preflight_account_meta(
            &config,
            &effective,
            crate::launch_context::ContextPurpose::LaunchGame,
        )
        .is_ok()
    });
    if !can_start {
        return defaults("没有通过启动检查的成员，保留当前模块设置".into());
    }
    let room_change = manager
        .as_ref()
        .zip(previous_room.as_ref())
        .zip(resolved_room)
        .filter(|((_, previous), next)| &previous.config != next);
    let mut applied_room = None;
    let finish_transition = || {
        if let Err(error) = crate::commands::launch_scheme_recovery::write(state.inner(), None) {
            state
                .scheme_recovery_pending
                .store(true, std::sync::atomic::Ordering::Release);
            crate::logger::report_background_error(
                "Launch",
                &format!("无法清理方案恢复日志：{error}"),
            );
        }
    };
    if let Some(((manager, before), room)) = room_change {
        let pending = crate::commands::launch_scheme_recovery::PendingApply {
            session_id: session_id.clone(),
            previous_room: Some(before.config.clone()),
            previous_generation: Some(before.generation),
            projected_room: Some(environment.room.clone()),
        };
        if let Err(error) =
            crate::commands::launch_scheme_recovery::write(state.inner(), Some(pending))
        {
            return defaults(error.to_string());
        }
        match manager.save_scheme_config(before.generation, room) {
            Ok(outcome) => applied_room = Some((manager, before, outcome)),
            Err(error) => {
                finish_transition();
                return defaults(error);
            }
        }
    }
    let result = if let Some(error) = applied_room
        .as_ref()
        .and_then(|(_, _, outcome)| outcome.apply_warning.clone())
    {
        Err(AppError::ConfigWriteError(error))
    } else {
        mutate_loaded_global_config(state.inner(), app, |current| {
            if !current
                .launch_groups
                .iter()
                .any(|group| group.id == id && group.revision == revision)
            {
                return Err(AppError::ConfigReadError(
                    "启动期间方案已修改，请刷新后重试".into(),
                ));
            }
            let mut next = environment.project(current)?;
            next.launch_session = Some(session);
            *current = next;
            Ok(true)
        })
        .and_then(|mutation| match mutation {
            crate::application::configuration::ConfigurationMutation::Updated => Ok(()),
            _ => Err(AppError::ConfigReadError("无法提交当前方案".into())),
        })
    };
    if let Err(error) = result {
        if let Some((manager, before, outcome)) = applied_room {
            if let Err(rollback) =
                manager.save_scheme_config(outcome.snapshot.generation, before.config.clone())
            {
                state
                    .scheme_recovery_pending
                    .store(true, std::sync::atomic::Ordering::Release);
                return defaults(format!("{error}；跟房设置待恢复：{rollback}"));
            }
            finish_transition();
        }
        return defaults(error.to_string());
    }
    if applied_room.is_some() {
        finish_transition();
    }
    Ok(PreparedScheme::Saved {
        entries,
        session_id,
    })
}

fn selected_members(
    scheme: &LaunchGroup,
    requested: Option<&[String]>,
) -> Result<Vec<String>, AppError> {
    if let Some(subset) = requested {
        LaunchBatchPlan::from_request(Some(subset.to_vec()), None)?;
        if subset.iter().any(|id| !scheme.account_ids.contains(id)) {
            return Err(AppError::ConfigReadError("请选择方案内的账号".into()));
        }
    }
    let mut seen = std::collections::HashSet::new();
    let selected: Vec<_> = scheme
        .account_ids
        .iter()
        .filter(|id| requested.is_none_or(|subset| subset.contains(id)))
        .filter(|id| {
            AccountManager::is_valid_account_id(id) && seen.insert(id.to_ascii_lowercase())
        })
        .cloned()
        .collect();
    if selected.is_empty() {
        return Err(AppError::ConfigReadError("方案中没有可启动的账号".into()));
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn once_mods_are_scoped_to_requested_members_and_do_not_change_the_recipe() {
        let recipe = vec![LaunchAccountEntry {
            account_id: "one".into(),
            overrides: Some(LaunchAccountOverrides {
                snapshot: None,
                mod_args: "-mod saved -txt".into(),
                position_preset_id: None,
                resolution: None,
                fps: Some(60),
            }),
        }];
        for args in ["", "-mod temp -txt"] {
            let mut launch = recipe.clone();
            apply_once_mods(&mut launch, &[("one".into(), args.into())].into()).unwrap();
            assert_eq!(launch[0].overrides.as_ref().unwrap().mod_args, args);
            assert_eq!(launch[0].overrides.as_ref().unwrap().fps, Some(60));
            assert_eq!(
                recipe[0].overrides.as_ref().unwrap().mod_args,
                "-mod saved -txt"
            );
        }
        assert!(apply_once_mods(
            &mut recipe.clone(),
            &[("other".into(), String::new())].into()
        )
        .is_err());
    }

    #[test]
    fn fallback_launch_uses_only_selected_members_in_saved_order() {
        let scheme = LaunchGroup {
            account_ids: ["acount1", "acount2", "acount3"].map(String::from).to_vec(),
            ..Default::default()
        };
        assert_eq!(
            selected_members(&scheme, Some(&["acount3".into(), "acount1".into()])).unwrap(),
            ["acount1", "acount3"]
        );
        assert!(selected_members(&scheme, Some(&["acount4".into()])).is_err());
        assert!(selected_members(&scheme, Some(&["acount1".into(), "acount1".into()])).is_err());
        let mut damaged = scheme;
        damaged
            .account_ids
            .extend(["broken".into(), "acount1".into()]);
        assert_eq!(
            selected_members(&damaged, None).unwrap(),
            ["acount1", "acount2", "acount3"]
        );
    }
}
