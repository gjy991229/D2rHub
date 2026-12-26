import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { showToast } from "../ui/Toast";
import { AlertCircle, ChevronDown, Copy, Trash2, X } from "lucide-react";
import { useState, useEffect, useId, useRef } from "react";
import { useLaunch, type LaunchLog, type RetryLaunch } from "../../store/launch";
import type { AccountMeta } from "../../store/types";
import "./launchProgress.css";

interface Props {
  accounts: AccountMeta[];
  logs: LaunchLog[];
  onClear: () => void;
  revealRevision?: number;
  language?: string;
}

// Subscribe at the leaf so incoming log messages do not rerender the dashboard.
interface ActivityProps extends Omit<Props, "logs" | "onClear"> {
  eligible: readonly string[];
  retryDisabled: boolean;
  onRetry: (ids: string[], dispatch: RetryLaunch) => Promise<void>;
}

export function LaunchActivity({ eligible, retryDisabled, onRetry, ...props }: ActivityProps) {
  const logs = useLaunch(state => state.logs);
  const clearLogs = useLaunch(state => state.clearLogs);
  const results = useLaunch(state => state.results);
  const retry = useLaunch(state => state.retryFailed);
  const dismiss = useLaunch(state => state.reset);
  const en = props.language === "en-US";
  const failed = results.filter(row => !row.success);
  const ids = failed.map(row => row.account_id).filter(id => eligible.includes(id));
  const names = failed.map(row => props.accounts.find(a => a.id === row.account_id)?.display_name || row.account_id);
  return <>
    {retry && <div className="launch-receipt" data-i18n-skip>
      <span role="status">
        <strong>{en ? `${results.length - failed.length} started · ${failed.length} failed`
          : `已启动 ${results.length - failed.length} · 失败 ${failed.length}`}</strong>
        <span title={names.join(", ")}>{names.join(en ? ", " : "、")}</span>
      </span>
      <button className="control-btn" type="button" disabled={retryDisabled || !ids.length}
        title={ids.length ? props.accounts.filter(a => ids.includes(a.id)).map(a => a.display_name || a.id).join(", ")
          : en ? "No stopped, ready accounts" : "暂无未运行且可启动的账号"}
        onClick={() => void onRetry(ids, retry)}>
        {en ? `Retry failed (${ids.length})` : `重试失败账号（${ids.length}）`}
      </button>
      <button type="button" className="icon-btn" aria-label={en ? "Dismiss launch result" : "收起启动结果"} onClick={dismiss}>
        <X size={15} />
      </button>
    </div>}
    <LaunchProgressView {...props} logs={logs} onClear={clearLogs} />
  </>;
}

export function LaunchProgressView({ accounts, logs, onClear, revealRevision = 0, language }: Props) {
  const english = language === "en-US";
  const [expanded, setExpanded] = useState(false);
  const [issuesOnly, setIssuesOnly] = useState(false);
  const [account, setAccount] = useState("");
  const [task, setTask] = useState("");
  const taskIds = Array.from(new Set(logs.flatMap(log => log.task_id == null ? [] : [log.task_id]))).sort((a, b) => b - a);
  const selectedTask = taskIds.some(id => String(id) === task) ? task : "";
  const taskLogs = selectedTask ? logs.filter(log => String(log.task_id) === selectedTask) : logs;
  const ids = Array.from(new Set(taskLogs.map(log => log.account_id)));
  const selectedAccount = ids.includes(account) ? account : "";
  const matching = selectedAccount ? taskLogs.filter(log => log.account_id === selectedAccount) : taskLogs;
  const issues = matching.filter(log => log.status === "error" || log.status === "warning");
  const filtered = issuesOnly && issues.length > 0;
  const visible = filtered ? issues : matching;
  const userCollapsed = useRef(false);
  const logId = useId();
  const panel = useRef<HTMLElement>(null);

  useEffect(() => {
    if (revealRevision > 0) {
      userCollapsed.current = false;
      setAccount("");
      setTask("");
      setIssuesOnly(false);
      setExpanded(true);
    }
  }, [revealRevision]);

  // Explicit navigation from mini mode must reach logs below the fold.
  useEffect(() => {
    if (expanded && revealRevision > 0) panel.current?.scrollIntoView?.({ block: "nearest" });
  }, [expanded, revealRevision]);

  // New output reveals the timeline; it stays readable until the user closes it.
  useEffect(() => {
    if (logs.length === 0) userCollapsed.current = false;
    if (logs.length > 0 && !userCollapsed.current) {
      setExpanded(true);
    }
  }, [logs.length]);

  useEffect(() => {
    if (!issues.length) setIssuesOnly(false);
  }, [issues.length]);

  useEffect(() => {
    if (account && !selectedAccount) setAccount("");
    if (task && !selectedTask) setTask("");
  }, [account, task, selectedAccount, selectedTask]);

  if (logs.length === 0) return null;

  const names = new Map(accounts.map(item => [item.id, item.display_name]));
  const getAccountName = (id: string) => names.get(id) || id;

  const copyIssues = async () => {
    const text = issues.map(log => [
      log.timestamp, log.task_id == null ? "" : "#" + log.task_id, getAccountName(log.account_id),
      log.status, log.message,
    ].filter(Boolean).join(" · ")).join("\n");
    try {
      await writeText(text);
      showToast("success", english ? "Issues copied" : "已复制异常记录");
    } catch {
      showToast("error", english ? "Could not copy issues" : "复制失败，请检查剪贴板权限");
    }
  };

  const statusColor = (status: string) => {
    switch (status) {
      case "ok": return "var(--success)";
      case "error": return "var(--error)";
      case "warning": return "var(--warning)";
      default: return "var(--text-muted)";
    }
  };

  return (
    <section ref={panel} className="launch-activity account-line overflow-hidden" aria-label={english ? "Activity log" : "运行日志"}>
      <div className="launch-activity-toolbar">
        <button
          type="button"
          aria-expanded={expanded}
          aria-controls={logId}
          onClick={() => setExpanded(prev => { userCollapsed.current = prev; return !prev; })}
          className="launch-activity-toggle flex-1 min-w-0 flex items-center gap-2 px-3.5 py-2 text-left hover:bg-surface-hover transition-colors"
        >
          <ChevronDown size={12}
            className={"text-text-muted transition-transform duration-200 " + (expanded ? "rotate-0" : "-rotate-90")} />
          <span className="text-xs font-semibold text-text-secondary flex-1">
            {english ? "Activity log" : "运行日志"}
            <span className="text-text-muted font-normal ml-1.5">({expanded && visible.length !== logs.length ? visible.length + "/" : ""}{logs.length})</span>
            {(expanded ? matching : logs).some(log => log.status === "error") && <span className="launch-activity-error"><AlertCircle size={12} aria-hidden="true" />{english ? "Errors recorded" : "有失败记录"}</span>}
          </span>
        </button>
        {expanded && <div className="launch-activity-tools">
          {(taskIds.length > 1 || (taskIds.length > 0 && logs.some(log => log.task_id == null))) && (
            <select aria-label={english ? "Launch task" : "启动任务"} value={selectedTask}
              onChange={event => { setTask(event.target.value); setAccount(""); }}>
              <option value="">{english ? "All tasks" : "全部任务"}</option>
              {taskIds.map(id => <option key={id} value={id}>{english ? "Launch" : "启动"} #{id}</option>)}
            </select>
          )}
          {ids.length > 1 && (
            <select aria-label={english ? "Account" : "筛选账号"} value={selectedAccount}
              onChange={event => setAccount(event.target.value)}>
              <option value="">{english ? "All accounts" : "全部账号"}</option>
              {ids.map(id => <option key={id} value={id}>{getAccountName(id)}</option>)}
            </select>
          )}
          {issues.length > 0 && <>
              <button type="button" className="launch-activity-filter" aria-pressed={filtered}
                aria-controls={logId} onClick={() => setIssuesOnly(!filtered)}>
                {english ? "Issues only" : "只看异常"} · {issues.length}
              </button>
              <button type="button" className="icon-btn w-8 h-8 shrink-0" onClick={copyIssues}
                title={english ? "Copy issues" : "复制异常记录"} aria-label={english ? "Copy issues" : "复制异常记录"}>
                <Copy size={13} aria-hidden="true" />
              </button>
          </>}
        </div>}
        <button type="button" onClick={onClear}
          className="icon-btn w-8 h-8 shrink-0" title={english ? "Clear all entries" : "清除全部日志"} aria-label={english ? "Clear log" : "清除日志"}>
          <Trash2 size={13} aria-hidden="true" />
        </button>
      </div>

      <div
        id={logId}
        aria-hidden={!expanded}
        inert={!expanded}
        className="launch-activity-content grid"
        style={{
          gridTemplateRows: expanded ? "1fr" : "0fr",
          opacity: expanded ? 1 : 0,
        }}
      >
        <div className="overflow-hidden">
          <div className="launch-activity-list" tabIndex={expanded ? 0 : -1} role="region" aria-label={english ? "Log entries" : "日志条目"}>
            {[...visible].reverse().map((log, i) => (
              <div key={i} className="launch-activity-entry">
                <time className="launch-activity-time" dateTime={log.timestamp}>
                  {new Date(log.timestamp).toLocaleTimeString(english ? "en-GB" : "zh-CN", { hour12: false })}
                </time>
                <span className="launch-activity-status" style={{ color: statusColor(log.status) }}>
                  {log.status === "error" ? (english ? "Error" : "失败")
                    : log.status === "warning" ? (english ? "Warning" : "警告")
                    : log.status === "ok" ? (english ? "OK" : "成功")
                    : (english ? "Info" : "信息")}
                </span>
                <span className="launch-activity-account" title={getAccountName(log.account_id)}>
                  {getAccountName(log.account_id)}
                </span>
                <span className="launch-activity-message" style={log.status === "error" ? { color: "var(--error)" } : undefined}>{log.message}</span>
              </div>
            ))}
          </div>
        </div>
      </div>
    </section>
  );
}
