import { beforeEach, describe, expect, it, vi } from "vitest";
import { useLaunch } from "./launch";
import type { LaunchResult } from "./types";

const mocks = vi.hoisted(() => ({
  invokeCommand: vi.fn(),
  emitEvent: vi.fn(),
  showToast: vi.fn(),
  flushAccountQuickSettings: vi.fn(),
}));
vi.mock("../hooks/useAccountQuickSettings", () => ({ flushAccountQuickSettings: mocks.flushAccountQuickSettings }));
vi.mock("../platform/tauri", () => ({
  invokeCommand: mocks.invokeCommand,
  emitEvent: mocks.emitEvent,
}));
vi.mock("../components/ui/Toast", () => ({ showToast: mocks.showToast }));

const confirmed: LaunchResult = {
  account_id: "one", success: true,
  d2r_pid: 123, error: null, mutex_killed: true,
};
const failed: LaunchResult = {
  ...confirmed, account_id: "two", success: false, d2r_pid: null,
  mutex_killed: false, error: "游戏进程已退出",
};

beforeEach(() => {
  vi.clearAllMocks();
  useLaunch.setState({ launching: false, results: [], retryFailed: null, error: null, progress: {}, logs: [] });
});

it("retries only eligible failures and preserves the original scheme and temporary choices", async () => {
  mocks.invokeCommand.mockResolvedValueOnce([confirmed, failed, { ...failed, account_id: "removed" }])
    .mockResolvedValueOnce([{ ...confirmed, account_id: "two" }]);
  await useLaunch.getState().startSavedScheme("daily", 7, ["one", "two", "removed"], { one: "A", two: null });
  const retry = useLaunch.getState().retryFailed!;
  await retry(["one"]);
  expect(mocks.invokeCommand).toHaveBeenCalledTimes(1);
  await retry(["one", "two"]);
  expect(mocks.invokeCommand).toHaveBeenLastCalledWith("launch_saved_scheme", {
    id: "daily", revision: 7, accountIds: ["two"], modChoices: { two: null },
  });
  expect(useLaunch.getState().retryFailed).toBeNull();
  await retry(["two"]);
  expect(mocks.invokeCommand).toHaveBeenCalledTimes(2);
});

it("never turns a failed Battle.net-only request into a game launch", async () => {
  mocks.invokeCommand.mockResolvedValueOnce([failed]);
  await useLaunch.getState().startBattleNetOnly(["two"]);
  expect(useLaunch.getState().retryFailed).toBeNull();
});

for (const mode of ["accounts", "scheme"] as const) {
  describe(`${mode} launch outcome`, () => {
    const start = () => mode === "accounts"
      ? useLaunch.getState().startLaunch(["one", "two"])
      : useLaunch.getState().startSchemeLaunch([]);

    it("reports a failed login as failure even with a surviving game process", async () => {
      const timeout = { ...confirmed, success: false, error: "登录等待超时" };
      mocks.invokeCommand.mockResolvedValue([confirmed, timeout]);
      await start();
      expect(useLaunch.getState().launching).toBe(false);
      expect(mocks.emitEvent).toHaveBeenCalledWith("launch-ended", { success: false });
      expect(mocks.showToast).not.toHaveBeenCalled();
    });

    it("reports a process failure", async () => {
      mocks.invokeCommand.mockResolvedValue([failed]);
      await start();
      expect(mocks.emitEvent).toHaveBeenCalledWith("launch-ended", { success: false });
    });

    it("still reports confirmed launches as successful", async () => {
      mocks.invokeCommand.mockResolvedValue([confirmed]);
      await start();
      expect(mocks.emitEvent).toHaveBeenCalledWith("launch-ended", {
        success: true,
      });
      expect(mocks.showToast).not.toHaveBeenCalled();
    });

    it("preserves the game's result and warns if reopening Battle.net fails", async () => {
      const warning = "游戏启动已完成，但保留战网失败: 战网配置快照不可用";
      const result = { ...confirmed, error: warning };
      mocks.invokeCommand.mockResolvedValue([result]);
      await start();
      expect(useLaunch.getState().results).toEqual([result]);
      expect(mocks.emitEvent).toHaveBeenCalledWith("launch-ended", { success: true });
      expect(mocks.showToast).toHaveBeenCalledWith("warning", warning);
    });
  });
}

it("only cancels a backend task after an explicit cancellation", async () => {
  useLaunch.setState({ results: [confirmed] });
  useLaunch.getState().reset();
  expect(useLaunch.getState().results).toEqual([]);
  expect(mocks.invokeCommand).not.toHaveBeenCalled();
  await useLaunch.getState().cancelLaunch();
  expect(mocks.invokeCommand).toHaveBeenCalledExactlyOnceWith("cancel_launch");
});

it.each(["accounts", "saved", "scheme"])("cancels a %s launch while quick settings are saving", async mode => {
  let finishSave!: () => void;
  mocks.flushAccountQuickSettings.mockReturnValueOnce(new Promise<void>(resolve => { finishSave = resolve; }));
  const state = useLaunch.getState();
  const launch = mode === "accounts" ? state.startLaunch(["one"])
    : mode === "saved" ? state.startSavedScheme("group", 1, ["one"])
    : state.startSchemeLaunch([{ account_id: "one", overrides: { mod_args: "", position_preset_id: null } }]);
  expect(mocks.flushAccountQuickSettings).toHaveBeenCalledWith(["one"]);
  expect(useLaunch.getState().launching).toBe(true);
  await state.cancelLaunch();
  finishSave();
  await launch;
  expect(mocks.invokeCommand).not.toHaveBeenCalled();
  expect(useLaunch.getState().launching).toBe(false);
  expect(mocks.emitEvent).toHaveBeenCalledExactlyOnceWith("launch-ended", { success: false });
  expect(mocks.showToast).not.toHaveBeenCalled();

  mocks.invokeCommand.mockResolvedValueOnce([confirmed]);
  await state.startLaunch(["one"]);
  expect(mocks.invokeCommand).toHaveBeenCalledExactlyOnceWith("launch_accounts", { accountIds: ["one"] });
  expect(mocks.emitEvent).toHaveBeenLastCalledWith("launch-ended", { success: true });
});

it("delegates cancellation after dispatch and waits for the backend result", async () => {
  let finishLaunch!: (results: LaunchResult[]) => void;
  mocks.invokeCommand.mockReturnValueOnce(new Promise<LaunchResult[]>(resolve => { finishLaunch = resolve; }))
    .mockResolvedValueOnce(undefined);
  const state = useLaunch.getState();
  const launch = state.startLaunch(["one"]);
  await Promise.resolve();
  expect(mocks.invokeCommand).toHaveBeenCalledExactlyOnceWith("launch_accounts", { accountIds: ["one"] });
  await state.cancelLaunch();
  expect(mocks.invokeCommand).toHaveBeenLastCalledWith("cancel_launch");
  expect(useLaunch.getState().launching).toBe(true);
  finishLaunch([{ ...failed, account_id: "one", error: "已取消" }]);
  await launch;
  expect(useLaunch.getState().launching).toBe(false);
  expect(mocks.emitEvent).toHaveBeenCalledExactlyOnceWith("launch-ended", { success: false });
});

it("surfaces cancellation errors without claiming the launch stopped", async () => {
  useLaunch.setState({ launching: true });
  mocks.invokeCommand.mockRejectedValueOnce(new Error("offline"));
  await useLaunch.getState().cancelLaunch();
  expect(mocks.showToast).toHaveBeenCalledWith("error", expect.stringContaining("offline"));
  expect(useLaunch.getState().launching).toBe(true);
});

it("keeps a terminal error when a late window warning or queue notice arrives", () => {
  const emit = useLaunch.getState().addProgressAndLog;
  const failure = { task_id: 2, account_id: "one", step: "done", status: "error", message: "timeout" };
  emit(failure);
  emit({ ...failure, step: "queue", status: "warning" });
  emit({ ...failure, step: "window", status: "warning", task_id: 1 });
  expect(useLaunch.getState().progress.one).toEqual(failure);
  expect(useLaunch.getState().logs.map(log => log.task_id)).toEqual([2, 2, 1]);
  emit({ ...failure, step: "clean", status: "running", task_id: 3 });
  emit(failure);
  expect(useLaunch.getState().progress.one.task_id).toBe(3);
});

it("allows the keep-client phase and does not regress from cleanup to login", () => {
  const send = (step: string, status: string) => useLaunch.getState().updateProgress({
    task_id: 7, account_id: "one", step, status, message: step,
  });
  send("connect", "running");
  send("mutex", "ok");
  send("cleanup", "running");
  send("connect", "running");
  expect(useLaunch.getState().progress.one.step).toBe("cleanup");
  send("done", "ok");
  send("clean", "running");
  expect(useLaunch.getState().progress.one.step).toBe("clean");
});

it("does not dispatch a second launch while the first is in flight", async () => {
  mocks.invokeCommand.mockResolvedValueOnce([confirmed]);
  const state = useLaunch.getState();
  await Promise.all([state.startLaunch(["one"]), state.startBattleNetOnly(["two"])]);
  expect(mocks.invokeCommand).toHaveBeenCalledExactlyOnceWith("launch_accounts", { accountIds: ["one"] });
  expect(mocks.emitEvent).toHaveBeenCalledTimes(1);
});
