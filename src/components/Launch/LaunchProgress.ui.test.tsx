import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { showToast } from "../ui/Toast";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { LaunchProgressView } from "./LaunchProgress";

vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn(async () => {}) }));
vi.mock("../ui/Toast", () => ({ showToast: vi.fn() }));

afterEach(() => { vi.clearAllMocks(); cleanup(); vi.useRealTimers(); });

it("keeps failure details readable and separates clearing from disclosure", () => {
  vi.useFakeTimers();
  const clear = vi.fn();
  render(<LaunchProgressView accounts={[]} onClear={clear} logs={[
    { timestamp: "2026-09-29T10:00:00Z", account_id: "a", step: "connect", status: "error", message: "连接失败" },
  ]} />);
  const disclosure = screen.getByRole("button", { name: /运行日志/ });
  act(() => vi.advanceTimersByTime(10_000));
  expect(disclosure.getAttribute("aria-expanded")).toBe("true");
  fireEvent.click(disclosure);
  expect(disclosure.getAttribute("aria-expanded")).toBe("false");
  expect(screen.queryByRole("region", { name: "日志条目" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "清除日志" }));
  expect(clear).toHaveBeenCalledOnce();
  expect(disclosure.getAttribute("aria-expanded")).toBe("false");
  expect(disclosure.querySelector("button")).toBeNull();
});

it("respects a manual collapse when new logs arrive, but honors an explicit reveal", () => {
  const first = { timestamp: "2026-09-29T10:00:00Z", account_id: "a", step: "connect", status: "ok", message: "已连接" };
  const { rerender } = render(<LaunchProgressView accounts={[]} onClear={vi.fn()} logs={[first]} />);
  const disclosure = screen.getByRole("button", { name: /运行日志/ });
  fireEvent.click(disclosure);
  rerender(<LaunchProgressView accounts={[]} onClear={vi.fn()} logs={[first, { ...first, status: "error", message: "发生错误" }]} />);
  expect(disclosure.getAttribute("aria-expanded")).toBe("false");
  expect(screen.getByText("有失败记录")).toBeTruthy();
  rerender(<LaunchProgressView accounts={[]} onClear={vi.fn()} logs={[first]} revealRevision={1} />);
  expect(disclosure.getAttribute("aria-expanded")).toBe("true");
});

it("filters warnings and errors independently of disclosure and resets when cleared", () => {
  const log = { timestamp: "2026-09-29T10:00:00Z", account_id: "a", step: "cleanup", status: "ok", message: "已同步" };
  const logs = [log, { ...log, status: "warning", message: "未回写" }, { ...log, status: "error", message: "登录超时" }];
  const view = (entries: typeof logs) => <LaunchProgressView accounts={[]} logs={entries} onClear={vi.fn()} />;
  const { rerender } = render(view(logs));
  const filter = screen.getByRole("button", { name: /只看异常/ });
  fireEvent.click(filter);
  expect(filter.getAttribute("aria-pressed")).toBe("true");
  expect(screen.queryByText("已同步")).toBeNull();
  expect(screen.getByText("未回写")).toBeTruthy();
  expect(screen.getByText("登录超时")).toBeTruthy();
  rerender(view([]));
  rerender(view(logs));
  expect(screen.getByText("已同步")).toBeTruthy();
});

it("copies only issues for the selected account and launch, then falls back when logs rotate", async () => {
  const base = { timestamp: "2026-09-29T10:00:00Z", task_id: 2, account_id: "one", step: "done", status: "error", message: "current error" };
  const entries = [base, { ...base, task_id: 1, message: "previous error" },
    { ...base, account_id: "two", message: "other account" }, { ...base, status: "ok", message: "completed" }];
  const view = (logs: typeof entries) => <LaunchProgressView accounts={[]} logs={logs} onClear={vi.fn()} />;
  const { rerender } = render(view(entries));
  fireEvent.change(screen.getByRole("combobox", { name: "启动任务" }), { target: { value: "2" } });
  fireEvent.change(screen.getByRole("combobox", { name: "筛选账号" }), { target: { value: "one" } });
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "复制异常记录" })); });
  expect(writeText).toHaveBeenCalledExactlyOnceWith(base.timestamp + " · #2 · one · error · current error");
  expect(screen.queryByText("other account")).toBeNull();
  expect(screen.getByText("completed")).toBeTruthy();
  rerender(view([{ ...base, task_id: 3, account_id: "two", message: "next task" }]));
  expect(screen.getByText("next task")).toBeTruthy();
  vi.mocked(writeText).mockRejectedValueOnce(new Error("permission denied"));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "复制异常记录" })); });
  expect(showToast).toHaveBeenCalledWith("error", expect.stringContaining("复制失败"));
});

it("keeps scheme fallback and direct launch failure details when filtering and copying a task", async () => {
  const base = { timestamp: "2026-12-19T10:00:00Z", task_id: 8, account_id: "one" };
  const reason = "方案设置未应用，按账号默认设置继续启动：旧方案未保存运行配置";
  render(<LaunchProgressView accounts={[]} onClear={vi.fn()} logs={[
    { ...base, task_id: 7, step: "scheme", status: "warning", message: "上次启动" },
    { ...base, step: "scheme", status: "warning", message: reason },
    { ...base, step: "game", status: "running", message: "正在启动" },
    { ...base, step: "done", status: "error", message: "启动进程失败" },
  ]} />);
  expect(screen.getByText(reason)).toBeTruthy();
  fireEvent.change(screen.getByRole("combobox", { name: "启动任务" }), { target: { value: "8" } });
  fireEvent.click(screen.getByRole("button", { name: /只看异常/ }));
  expect(screen.getByText(reason)).toBeTruthy();
  expect(screen.getByText("启动进程失败")).toBeTruthy();
  expect(screen.queryByText("上次启动")).toBeNull();
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "复制异常记录" })); });
  expect(writeText).toHaveBeenCalledExactlyOnceWith([
    `${base.timestamp} · #8 · one · warning · ${reason}`,
    `${base.timestamp} · #8 · one · error · 启动进程失败`,
  ].join("\n"));
});
