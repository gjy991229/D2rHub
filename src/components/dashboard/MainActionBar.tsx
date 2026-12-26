import { RecognitionQuickEdit } from "./RecognitionQuickEdit";
import { useId, useRef, useState } from "react";
import { ChevronDown, ChevronUp, PackageOpen, Square, UserPlus } from "lucide-react";

import type { LaunchGroupController } from "../../hooks/useLaunchGroupController";
import { useAccounts } from "../../store/accounts";
import { useGlobalConfig } from "../../store/globalConfig";
import { ActionBar } from "./ActionBar";
import { FavoriteLaunchGroups } from "./FavoriteLaunchGroups";
import { LaunchButton } from "./LaunchButton";
import { LaunchGroupMenu } from "./LaunchGroupMenu";
import { RoomAutomationQuickEdit } from "./RoomAutomationQuickEdit";
import type { ModCapsulePool } from "../../store/types";
import type { BatchSelection } from "../../hooks/useAccountBatch";
import { useI18n } from "../../i18n";
import { AccountSelectionMenu } from "./AccountSelectionMenu";
import type { BatchMode } from "../../hooks/useAccountBatch";
import { WindowLayoutQuickControls } from "../../features/windowLayouts/WindowLayoutQuickControls";
import { AnchoredPanel } from "../ui/AnchoredPanel";
import "./accountScope.css";

interface MainActionBarProps {
  modNotice?: boolean;
  onReadModNotice?: () => void;
  batchSelection?: BatchSelection;
  batchSelectableIds?: Record<Exclude<BatchMode, null>, string[]>;
  onSelectAllBatch?: (mode: Exclude<BatchMode, null>) => void;
  onClearBatch?: () => void;
  batchBusy?: boolean;
  batchUncertain?: boolean;
  launching: boolean;
  launchableAccountIds: string[];
  hiddenAccountIds?: ReadonlySet<string>;
  launchGroups: LaunchGroupController;
  onCancelLaunch: () => void;
  onStartLaunch: (accountIds: string[]) => void;
  onAddAccount: () => void;
  onRequestKillAll: () => void;
  launchGroupPanelOpen: boolean;
  onToggleLaunchGroupPanel: () => void;
  onOpenModManager: () => void;
  onOpenRoomAutomation: () => void;
  onOpenWindowLayouts?: () => void;
  showOptionalFeatures?: boolean;
  modCapsulePool?: ModCapsulePool | null;
}

function HiddenTargets({ names, closing, en }: { names: string[]; closing: boolean; en: boolean }) {
  const trigger = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const title = closing ? (en ? "Hidden accounts to close" : "将关闭的筛选外账号")
    : (en ? "Hidden accounts to launch" : "将启动的筛选外账号");
  return <>
    <button ref={trigger} type="button" className="control-btn dashboard-hidden-targets" title={title}
      aria-expanded={open} aria-haspopup="dialog" data-i18n-skip onClick={() => setOpen(value => !value)}>
      {en ? `${names.length} outside filter` : `${names.length} 个在筛选外`}
      <ChevronDown size={12} aria-hidden="true" />
    </button>
    <AnchoredPanel open={open} anchor={trigger} title={title} width={300} closeLabel={en ? "Close" : "关闭"} onClose={() => setOpen(false)}>
      <ul className="dashboard-target-list" data-i18n-skip>
        {names.map((name, index) => <li key={index}>{name}</li>)}
      </ul>
    </AnchoredPanel>
  </>;
}

export function MainActionBar({
  modNotice, onReadModNotice, batchSelection, batchBusy, batchUncertain,
  batchSelectableIds, onSelectAllBatch, onClearBatch,
  launching,
  launchableAccountIds, hiddenAccountIds,
  launchGroups,
  onCancelLaunch,
  onStartLaunch,
  onAddAccount,
  onRequestKillAll,
  launchGroupPanelOpen,
  onToggleLaunchGroupPanel,
  onOpenModManager,
  onOpenRoomAutomation,
  onOpenWindowLayouts,
  showOptionalFeatures = true,
  modCapsulePool,
}: MainActionBarProps) {
  const { config, saving } = useGlobalConfig();
  const { accounts } = useAccounts();
  const { t, language } = useI18n();
  const en = language === "en-US";
  const toolsId = useId();
  const [toolsExpanded, setToolsExpanded] = useState(false);
  const draft = launchGroups.draft;
  const closingSelection = batchSelection?.mode === "close";
  const targetIds = batchSelection?.mode ? batchSelection.ids : launchableAccountIds;
  const namesById = hiddenAccountIds && new Map(accounts.map(a => [a.id, a.display_name || a.id]));
  const hiddenNames = hiddenAccountIds && namesById
    ? targetIds.filter(id => hiddenAccountIds.has(id)).map(id => namesById.get(id) ?? id) : [];
  const closeAction = <button type="button" onClick={onRequestKillAll}
    disabled={!!batchBusy || (closingSelection && batchUncertain)}
    title={t(closingSelection ? "account.close.selectedHint" : "account.close.allHint")}
    data-i18n-skip className={closingSelection ? "danger-cta" : "control-btn danger-control ml-1 min-w-[72px]"}>
    {closingSelection && <Square size={13} aria-hidden="true" />}
    {batchBusy ? t("account.close.busy") : closingSelection
      ? t("account.close.selected", { count: batchSelection.ids.length }) : t("account.close.all")}
  </button>;

  const updateHint = config?.app_language === "en-US" ? "Update available" : "可更新";
  return (
    <ActionBar disabled={!!draft}>
      {launching ? (
        <button onClick={onCancelLaunch} className="danger-cta">
          取消操作
        </button>
      ) : (
        <>
        <div className="dashboard-launch-controls" role="group" aria-label={config?.app_language === "en-US" ? "Launch and close accounts" : "账号启动与关闭"}>
          {closingSelection && closeAction}
          {batchSelection?.mode !== "close" && <LaunchButton
            count={targetIds.length}
            selected={batchSelection?.mode === "launch"}
            loading={launching || !!batchBusy || !!batchUncertain || saving}
            onClick={() => onStartLaunch(targetIds)}
          />}
          {hiddenNames.length > 0 && <HiddenTargets names={hiddenNames} closing={closingSelection} en={en} />}
          {batchSelectableIds && onSelectAllBatch && onClearBatch && <AccountSelectionMenu
            selection={batchSelection ?? { mode: null, ids: [] }}
            selectableIds={batchSelectableIds}
            disabled={!!batchBusy || saving || !!draft}
            uncertain={batchUncertain}
            onSelectAll={onSelectAllBatch}
            onClear={onClearBatch}
          />}
          {!batchSelection?.mode && <FavoriteLaunchGroups
            groups={config?.launch_groups ?? []}
            favoriteGroupIds={config?.favorite_launch_group_ids}
            accounts={accounts}
            config={config}
            modCapsulePool={modCapsulePool}
            disabled={launching || saving || !!batchSelection?.mode || !!batchBusy}
            onLaunch={launchGroups.launch}
            onToggleFavorite={group => void launchGroups.toggleFavorite(group)}
          />}
          <div className="dashboard-close-action">{!batchSelection?.mode && closeAction}</div>
          <button className="control-btn dashboard-tools-toggle" type="button" aria-expanded={toolsExpanded}
            aria-controls={toolsId} onClick={() => setToolsExpanded(value => !value)} data-i18n-skip>
            {toolsExpanded ? (en ? "Fewer tools" : "收起工具") : (en ? "More tools" : "更多工具")}
            {toolsExpanded ? <ChevronUp size={13} aria-hidden="true" /> : <ChevronDown size={13} aria-hidden="true" />}
          </button>
        </div>
        <div id={toolsId} className="dashboard-tool-controls" data-expanded={toolsExpanded}>
        <div className="dashboard-quick-controls" role="group" aria-label={config?.app_language === "en-US" ? "Quick settings" : "功能快捷设置"}>
          {showOptionalFeatures && !batchSelection?.mode && (
            <RoomAutomationQuickEdit
              active={config?.installed_optional_modules?.includes("room-automation") === true}
              language={config?.app_language}
              onOpenSettings={onOpenRoomAutomation}
            />
          )}
          {showOptionalFeatures && !batchSelection?.mode && <RecognitionQuickEdit />}
          {onOpenWindowLayouts && <WindowLayoutQuickControls onOpenSettings={onOpenWindowLayouts} disabled={launching || !!batchBusy || !!draft} />}
        </div>
        <div className="dashboard-manage-controls" role="group" aria-label={config?.app_language === "en-US" ? "Management" : "管理工具"}>
        <button type="button" className="control-btn mod-management-action" title={modNotice ? updateHint : undefined} onClick={() => { onReadModNotice?.(); onOpenModManager(); }}>
          <PackageOpen size={13} strokeWidth={1.9} aria-hidden="true" />
          {config?.app_language === "en-US" ? "Manage Mods" : "Mod 管理"}
          {modNotice && <small className="mod-update-hint">{updateHint}</small>}
        </button>
        <LaunchGroupMenu
          count={config?.launch_groups.length ?? 0}
          open={launchGroupPanelOpen}
          disabled={launching || saving || !!batchBusy}
          onToggle={onToggleLaunchGroupPanel}
        />
          <button onClick={onAddAccount} className="control-btn add-account-cta">
            <UserPlus size={13} strokeWidth={1.9} />
            {config?.app_language === "en-US" ? "Add account" : "添加账号"}
          </button>
        </div>
        </div>
        </>
      )}
    </ActionBar>
  );
}
