import { Download, FileArchive, FolderOpen, Layers3, Minimize2, Settings, ShieldAlert, Upload, Wrench } from "lucide-react";
import { useState, type Dispatch, type SetStateAction } from "react";
import { Button } from "../../../components/ui/Button";
import { Modal } from "../../../components/ui/Modal";
import { useGlobalConfig } from "../../../store/globalConfig";
import type { FeatureProfile } from "../../profile/featureProfile";
import type { AccountMeta } from "../../../store/types";
import type { ConfigRepairReport } from "../useMaintenanceController";
import "./corePanels.css";

interface MaintenancePanelProps {
  featureProfile: FeatureProfile;
  profileChanging: boolean;
  installedOptionalModuleCount: number;
  onChangeFeatureProfile: (profile: FeatureProfile) => Promise<boolean>;
  accounts: AccountMeta[];
  transferBusy: "export" | "import" | null;
  exportPickerOpen: boolean;
  setExportPickerOpen: Dispatch<SetStateAction<boolean>>;
  exportAccountIds: string[];
  setExportAccountIds: Dispatch<SetStateAction<string[]>>;
  plaintextRiskAcknowledged: boolean;
  setPlaintextRiskAcknowledged: Dispatch<SetStateAction<boolean>>;
  onToggleExportAccount: (accountId: string) => void;
  onExport: () => void | Promise<void>;
  onImport: () => void | Promise<void>;
  onOpenLogs: () => void | Promise<void>;
  diagnosticBusy: boolean;
  onExportDiagnostics: () => void | Promise<void>;
  repairBusy: boolean;
  repairResult: ConfigRepairReport | string | null;
  onRepairConfigs: () => void | Promise<void>;
  onRunSetup: () => void;
}
export function MaintenancePanel({
  featureProfile,
  profileChanging,
  installedOptionalModuleCount,
  onChangeFeatureProfile,
  accounts,
  transferBusy,
  exportPickerOpen,
  setExportPickerOpen,
  exportAccountIds,
  setExportAccountIds,
  plaintextRiskAcknowledged,
  setPlaintextRiskAcknowledged,
  onToggleExportAccount,
  onExport,
  onImport,
  onOpenLogs,
  diagnosticBusy,
  onExportDiagnostics,
  repairBusy,
  repairResult,
  onRepairConfigs,
  onRunSetup,
}: MaintenancePanelProps) {
  const [pendingProfile, setPendingProfile] = useState<FeatureProfile | null>(null);
  const en = useGlobalConfig(state => state.config?.app_language === "en-US");
  const switchingToMinimal = pendingProfile === "minimal";

  return (
    <>
    <div className="settings-content-grid maintenance-settings-panel">
      <section className="spatial-panel maintenance-tools settings-span-full" aria-labelledby="maintenance-title">
        <h2 id="maintenance-title" className="text-xs font-bold text-text-primary">应用维护</h2>
        <div className="maintenance-action-row maintenance-primary">
          <div>
            <span className="text-sm font-semibold text-text-primary">{en ? "Account configuration repair" : "配置检查与修复"}</span>
            <p className="text-2xs text-text-muted">{en
              ? "Check account configuration files and restore valid backups. Damaged originals are kept."
              : "检查账号配置文件。自动恢复有效备份，保留损坏原件。"}</p>
          </div>
          <Button size="sm" variant="primary" loading={repairBusy} onClick={onRepairConfigs}>
            <Wrench size={14} aria-hidden="true" />
            {repairBusy ? (en ? "Checking…" : "正在检查配置…") : (en ? "Check and repair" : "检查并修复配置")}
          </Button>
        </div>
        {typeof repairResult === "string" ? (
          <p className="text-xs break-all text-text-secondary" role="alert">{en ? "Check failed. " : "检查失败："}{repairResult}</p>
        ) : repairResult && (
          <div className="maintenance-report" data-attention={repairResult.issues.length > 0} role="status">
            <header>
              <strong>{repairResult.issues.length ? (en ? "Issues found" : "检查需要关注") : (en ? "Check complete" : "检查完成")}</strong>
              <span>{en ? `Checked ${repairResult.checked} accounts` : `已检查 ${repairResult.checked} 个账号`}</span>
            </header>
            {repairResult.repaired.length > 0 && (
              <div>
                <p>{en ? `Repaired ${repairResult.repaired.length} files. The originals were saved here.` : `已修复 ${repairResult.repaired.length} 个文件，原件保留在：`}</p>
                <ul className="list-disc pl-4">{repairResult.repaired.map(path => <li key={path}>{path}</li>)}</ul>
              </div>
            )}
            {repairResult.issues.length > 0 && (
              <div>
                <p>{en ? `Remaining issues (${repairResult.issues.length})` : `仍需处理 ${repairResult.issues.length} 项：`}</p>
                <ul className="list-disc pl-4">{repairResult.issues.map(issue => <li key={issue}>{issue}</li>)}</ul>
              </div>
            )}
            {repairResult.repaired.length === 0 && repairResult.issues.length === 0 && <p>{repairResult.checked
              ? (en ? "All account configuration files passed." : "配置正常。")
              : (en ? "No account configuration files found." : "目录中没有账号配置。")}</p>}
          </div>
        )}
        <div className="maintenance-utilities">
        <div className="maintenance-action-row border-t border-border-default/50">
          <div>
            <span className="text-sm font-semibold text-text-secondary">打开系统运行日志</span>
            <p className="text-2xs text-text-muted">查看当前多开工具的底层系统日志以供排查故障</p>
          </div>
          <Button size="sm" onClick={onOpenLogs}>
            <FolderOpen size={14} aria-hidden="true" />
            打开日志
          </Button>
        </div>

        <div className="maintenance-action-row border-t border-border-default/50">
          <div>
            <span className="text-sm font-semibold text-text-secondary">导出隐私脱敏诊断包</span>
            <p className="text-2xs text-text-muted">包含模块健康、任务时间线、配置摘要与脱敏日志，不导出 Token、账号名或用户目录</p>
          </div>
          <Button size="sm" loading={diagnosticBusy} onClick={onExportDiagnostics}>
            <FileArchive size={14} aria-hidden="true" />
            {diagnosticBusy ? "正在导出" : "导出诊断包"}
          </Button>
        </div>

        <div className="maintenance-action-row border-t border-border-default/50">
          <div>
            <span className="text-sm font-semibold text-text-secondary">重新配置游戏路径</span>
            <p className="text-2xs text-text-muted">重新运行首次引导向导以修改基础路径配置</p>
          </div>
          <Button size="sm" onClick={onRunSetup}>
            <Settings size={14} aria-hidden="true" />
            运行向导
          </Button>
        </div>
        </div>
      </section>

      <section className="spatial-panel p-3 space-y-3 settings-span-full" aria-labelledby="feature-profile-title">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="max-w-[68ch]">
            <h2 id="feature-profile-title" className="text-xs font-bold text-text-primary">使用模式</h2>
            <p className="text-2xs text-text-muted mt-1 leading-relaxed">
              纯净模式只启动基础服务，保留多开与 Mod 管理。切换会重新启动 D2RHub，模块配置与数据完整保留。
            </p>
          </div>
          <span className="settings-navigation-badge" data-state="configured">
            当前：{featureProfile === "minimal" ? "纯净模式" : "正常模式"}
          </span>
        </div>
        <div className="grid grid-cols-2 gap-2 max-[620px]:grid-cols-1" role="radiogroup" aria-label="D2RHub 使用模式">
          {([
            ["minimal", "纯净模式", "基础服务按需运行，不启动扩展实例", Minimize2],
            ["normal", "正常模式", "显示完整功能并恢复原模块状态", Layers3],
          ] as const).map(([value, label, detail, Icon]) => {
            const selected = featureProfile === value;
            return (
              <button
                key={value}
                type="button"
                role="radio"
                aria-checked={selected}
                disabled={selected || profileChanging}
                onClick={() => setPendingProfile(value)}
                className="flex min-h-[64px] items-center gap-3 rounded-card px-3.5 py-3 text-left transition-all focus-visible:outline focus-visible:outline-2 focus-visible:outline-accent focus-visible:outline-offset-2 disabled:cursor-default"
                style={{
                  background: selected ? "rgb(var(--accent-rgb) / 0.08)" : "var(--surface-hover)",
                  border: selected ? "1px solid rgb(var(--accent-rgb) / 0.3)" : "1px solid var(--border-default)",
                }}
              >
                <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-[11px] border border-border-default bg-surface-card text-text-secondary">
                  <Icon size={15} aria-hidden="true" />
                </span>
                <span className="min-w-0">
                  <strong className="block text-xs text-text-primary">{label}</strong>
                  <small className="mt-0.5 block text-2xs leading-relaxed text-text-muted">{detail}</small>
                </span>
              </button>
            );
          })}
        </div>
      </section>

      <section className="spatial-panel p-3 space-y-3 settings-span-full" aria-labelledby="account-transfer-title">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="max-w-[68ch]">
            <h2 id="account-transfer-title" className="text-xs font-bold text-text-primary">账号迁移</h2>
            <p className="text-2xs text-text-muted mt-1 leading-relaxed">
              导出账号元数据、独立画质配置与认证快照，不包含浏览器缓存。Steam 密码与解密后的 Token 会以明文写入 JSON，导入时 Token 用目标设备的 Windows DPAPI 加密，Steam 密码写入 Windows 凭据管理器。
            </p>
          </div>
          <div className="flex min-w-0 flex-wrap gap-2">
            <Button
              size="sm"
              disabled={accounts.length === 0 || transferBusy !== null}
              onClick={() => {
                setExportAccountIds(accounts.map(account => account.id));
                setPlaintextRiskAcknowledged(false);
                setExportPickerOpen(current => !current);
              }}
            >
              <Download size={14} aria-hidden="true" />
              导出账号
            </Button>
            <Button size="sm" loading={transferBusy === "import"} disabled={transferBusy !== null} onClick={onImport}>
              <Upload size={14} aria-hidden="true" />
              {transferBusy === "import" ? "导入中" : "导入账号"}
            </Button>
          </div>
        </div>
        {accounts.length === 0 && <p className="maintenance-export-status">添加账号后即可导出；已有迁移文件可直接导入。</p>}

        {exportPickerOpen && (
          <fieldset disabled={transferBusy !== null} className="min-w-0 border-t border-border-default/50 pt-3 space-y-3">
            <div
              role="alert"
              className="flex items-start gap-2 rounded-lg px-3 py-2.5"
              style={{ background: "var(--toast-warning-bg)", border: "1px solid var(--toast-warning-border)" }}
            >
              <ShieldAlert size={14} className="text-warning shrink-0 mt-0.5" />
              <div className="min-w-0">
                <p className="text-xs font-semibold text-text-primary">导出文件包含明文登录凭据</p>
                <p className="text-2xs text-text-secondary mt-1 leading-relaxed max-w-[72ch]">
                  任何获得这份 JSON 的人都可以使用其中的 Steam 密码或 Token 登录你的账号。请只保存到可信位置，不要发送给其他人；迁移完成后应立即安全删除。
                </p>
              </div>
            </div>
            <div className="flex items-center justify-between gap-3">
              <p className="text-xs font-semibold text-text-secondary">
                选择要写入导出文件的账号 · 已选 {exportAccountIds.length}/{accounts.length}
              </p>
              <button
                type="button"
                className="text-xs text-accent hover:underline"
                onClick={() => setExportAccountIds(
                  exportAccountIds.length === accounts.length ? [] : accounts.map(account => account.id),
                )}
              >
                {exportAccountIds.length === accounts.length ? "取消全选" : "全选"}
              </button>
            </div>
            <div className="grid grid-cols-2 gap-2 max-[720px]:grid-cols-1">
              {accounts.map(account => {
                const selected = exportAccountIds.includes(account.id);
                return (
                  <label
                    key={account.id}
                    className="option-line min-w-0 cursor-pointer rounded-lg px-2.5 py-2"
                    style={{ background: selected ? "var(--surface-hover)" : "transparent" }}
                  >
                    <input
                      type="checkbox"
                      className="sr-only"
                      checked={selected}
                      onChange={() => onToggleExportAccount(account.id)}
                    />
                    <span className={selected ? "check-box checked" : "check-box"} />
                    <span className="truncate text-xs text-text-secondary">
                      {account.display_name || account.id}
                    </span>
                  </label>
                );
              })}
            </div>
            <label className="option-line min-h-7 h-auto cursor-pointer rounded-lg px-2.5 py-2 bg-surface-hover">
              <input
                type="checkbox"
                className="sr-only"
                checked={plaintextRiskAcknowledged}
                onChange={(event) => setPlaintextRiskAcknowledged(event.target.checked)}
              />
              <span className={plaintextRiskAcknowledged ? "check-box checked" : "check-box"} />
              <span className="text-xs text-text-secondary leading-relaxed">
                我已理解导出文件包含可直接使用的登录凭据，并会妥善保管
              </span>
            </label>
            <div className="maintenance-export-actions">
              <Button
                size="sm"
                onClick={() => {
                  setExportPickerOpen(false);
                  setPlaintextRiskAcknowledged(false);
                }}
              >
                取消
              </Button>
              <Button
                variant="primary"
                size="sm"
                loading={transferBusy === "export"}
                disabled={exportAccountIds.length === 0 || !plaintextRiskAcknowledged || transferBusy !== null}
                onClick={onExport}
              >
                {transferBusy === "export" ? "导出中" : `导出 ${exportAccountIds.length} 个账号（含明文）`}
              </Button>
            </div>
          </fieldset>
        )}
      </section>
    </div>
    <Modal
      open={pendingProfile !== null}
      onClose={() => { if (!profileChanging) setPendingProfile(null); }}
      title={switchingToMinimal ? "重启并进入纯净模式？" : "重启并进入正常模式？"}
      width="max-w-sm"
      dismissible={!profileChanging}
      footer={(
        <div className="flex justify-end gap-2">
          <Button size="sm" disabled={profileChanging} onClick={() => setPendingProfile(null)}>取消</Button>
          <Button
            size="sm"
            variant="primary"
            loading={profileChanging}
            onClick={() => {
              if (!pendingProfile) return;
              void onChangeFeatureProfile(pendingProfile).then((changed) => {
                if (changed) setPendingProfile(null);
              });
            }}
          >
            保存模式并重启
          </Button>
        </div>
      )}
    >
      <div className="space-y-2 text-sm leading-relaxed text-text-secondary">
        <p>{switchingToMinimal
          ? `重启后不创建扩展运行实例${installedOptionalModuleCount > 0 ? `，现有 ${installedOptionalModuleCount} 个模块配置会完整保留` : ""}。多开与 Mod 管理仍可使用。`
          : `将恢复完整界面${installedOptionalModuleCount > 0 ? `，并按原设置恢复 ${installedOptionalModuleCount} 个已安装模块` : ""}。单个模块如启动失败，不会影响多开与 Mod 管理。`}</p>
        <p className="text-xs text-text-muted">只重启 D2RHub，不关闭正在运行的游戏。请先完成或取消启动、导入与 Mod 加工等任务。</p>
        <p className="text-xs text-text-muted">会先停止附加任务并确认新进程就绪，再保存模式。准备失败会保留原模式；已取消的自动跟房任务不会自动重跑。</p>
      </div>
    </Modal>
    </>
  );
}
