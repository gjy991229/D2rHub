import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { invokeCommand } from "../platform/tauri";
import { useAccounts } from "../store/accounts";
import { useGlobalConfig } from "../store/globalConfig";
import { useLaunch } from "../store/launch";
import type { AccountMeta } from "../store/types";
import { useDashboardActions } from "./useDashboardActions";

const batch = vi.hoisted(() => ({
  selection: { mode: "close", ids: ["one", "two"] },
  setSelection: vi.fn(), clear: vi.fn(), refresh: vi.fn(),
}));
vi.mock("./useAccountBatch", () => ({
  useAccountBatch: () => batch,
  refreshBatchRunning: async () => new Set(["two"]),
}));
vi.mock("./useLaunchSchemeShortcut", () => ({ useLaunchSchemeShortcut: vi.fn() }));
vi.mock("../platform/tauri", () => ({ invokeCommand: vi.fn(), emitEvent: vi.fn() }));
vi.mock("../components/ui/Toast", () => ({ showToast: vi.fn() }));

function dashboard() {
  return renderHook(() => useDashboardActions({ active: true, mini: false, suspended: false, schemeBusy: false }));
}

beforeEach(() => {
  vi.clearAllMocks();
  useGlobalConfig.setState({ saving: false });
  useLaunch.setState({ launching: false });
  useAccounts.setState({ accounts: [{ id: "one", order: 1 }, { id: "two", order: 2 }] as AccountMeta[] });
});
afterEach(cleanup);

it("requires confirmation and never promotes a selected close to close-all", async () => {
  const { result } = dashboard();
  await act(async () => result.current.handleKillAllD2R());
  expect(invokeCommand).not.toHaveBeenCalled();
  act(() => result.current.requestDashboardClose());
  vi.mocked(invokeCommand).mockResolvedValueOnce([{ account_id: "two", error: "busy" }]);
  await act(async () => result.current.handleKillAllD2R());
  expect(invokeCommand).toHaveBeenCalledExactlyOnceWith("close_selected_accounts", { accountIds: ["two"] });
  expect(batch.setSelection).toHaveBeenCalledWith({ mode: "close", ids: ["two"] });
  expect(result.current.showKillConfirm).toBe(false);
  expect(result.current.killing).toBe(false);
});

it("refreshes running accounts before launch and suppresses duplicate submissions", async () => {
  const { result } = dashboard();
  vi.mocked(invokeCommand).mockResolvedValueOnce([]);
  await act(async () => {
    await Promise.all([result.current.startDashboardLaunch(["one", "two", "removed"]),
      result.current.startDashboardLaunch(["one"])]);
  });
  expect(invokeCommand).toHaveBeenCalledExactlyOnceWith("launch_accounts", { accountIds: ["one"] });
  expect(result.current.dispatchingBatch).toBe(false);
  expect(batch.refresh).toHaveBeenCalledOnce();
});
