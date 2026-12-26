import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { invokeCommand } from "../../platform/tauri";
import { MiniDashboard } from "./MiniDashboard";
import { useAccounts } from "../../store/accounts";
import { useGlobalConfig } from "../../store/globalConfig";
import { useLaunch } from "../../store/launch";
import type { AccountMeta, GlobalConfig, ModCapsulePool } from "../../store/types";

vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ isVisible: async () => false }) }));
vi.mock("../../platform/tauri", () => ({ invokeCommand: vi.fn().mockResolvedValue([]), emitEvent: vi.fn(), listenEvent: vi.fn() }));

beforeEach(() => {
  vi.mocked(invokeCommand).mockResolvedValue([]);
  useAccounts.setState({ accounts: [], readIssue: null, loading: false });
  useGlobalConfig.setState({ config: { app_language: "en-US", launch_groups: [] } as unknown as GlobalConfig, saving: false });
  useLaunch.setState({ launching: false, progress: {}, results: [], error: null, logs: [] });
});
afterEach(() => { cleanup(); localStorage.removeItem("d2rhub-mini-launch-group"); });

function renderMini(extra: Partial<React.ComponentProps<typeof MiniDashboard>> = {}) {
  render(<MiniDashboard busy={false} pinned={false} onPin={vi.fn()} onExpand={vi.fn()}
    onConfigure={vi.fn()} onManageGroups={vi.fn()} onTasks={vi.fn()} onKillAll={vi.fn()}
    onAddAccount={vi.fn()} onRoomAutomation={vi.fn()} {...extra} />);
}

it("offers a retry instead of inviting users to create an account when loading failed", async () => {
  useAccounts.setState({ readIssue: "unavailable" });
  vi.mocked(invokeCommand).mockResolvedValue({ accounts: [], skipped: 0 });
  renderMini();
  expect(screen.queryByRole("button", { name: "Add account" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: /Accounts unavailable/ }));
  await waitFor(() => expect(screen.getByRole("button", { name: "Add account" })).toBeTruthy());
});

it("navigates the mini action menu with arrows and restores its trigger on Escape", () => {
  renderMini();
  const trigger = screen.getByRole("button", { name: "More actions" });
  fireEvent.keyDown(trigger, { key: "ArrowDown" });
  expect(document.activeElement).toBe(screen.getByRole("menuitem", { name: "Settings" }));
  fireEvent.keyDown(document.activeElement!, { key: "End" });
  expect(document.activeElement).toBe(screen.getByRole("menuitem", { name: "Close all…" }));
  fireEvent.keyDown(document.activeElement!, { key: "ArrowDown" });
  expect(document.activeElement).toBe(screen.getByRole("menuitem", { name: "Settings" }));
  fireEvent.keyDown(document.activeElement!, { key: "Escape" });
  expect(screen.queryByRole("menu")).toBeNull();
  expect(document.activeElement).toBe(trigger);
});

it("starts a mini row with its saved scheme and only the requested account", async () => {
  const accounts = ["one", "two"].map(id => ({ id, initialized: true, auth_mode: "token" } as AccountMeta));
  useAccounts.setState({ accounts });
  useGlobalConfig.setState({ config: {
    ...useGlobalConfig.getState().config!,
    launch_groups: [{ id: "daily", name: "Daily", account_ids: ["one", "two"], revision: 4 }],
  } });
  try {
    renderMini();
    fireEvent.change(screen.getByRole("combobox", { name: /Account scope/ }), { target: { value: "daily" } });
    fireEvent.click(screen.getByRole("button", { name: "Start two" }));
    await waitFor(() => expect(invokeCommand).toHaveBeenCalledWith("launch_saved_scheme", { id: "daily", revision: 4, accountIds: ["two"] }));
  } finally {
    localStorage.removeItem("d2rhub-mini-launch-group");
  }
});

it("retains a launch failure when a delayed window warning arrives", () => {
  const failure = { timestamp: new Date().toISOString(), account_id: "one", task_id: 7, step: "done", status: "error", message: "timeout" };
  useLaunch.setState({ logs: [failure, { ...failure, step: "window", status: "warning" }] });
  renderMini();
  expect(screen.getByText(/1 launches failed/)).toBeTruthy();
});

function modFixture() {
  const accounts = ["one", "two"].map(id => ({ id, display_name: id, initialized: true, auth_mode: "token", mod_args: "-mod Default -txt" } as AccountMeta));
  const group = { id: "party", name: "Party", revision: 17, account_ids: ["one", "two"],
    members: [{ account_id: "one", mod_args: "-mod Team -txt" }, { account_id: "two", mod_args: "" }] };
  useAccounts.setState({ accounts });
  useGlobalConfig.setState({ config: { ...useGlobalConfig.getState().config!, launch_groups: [group] } });
  const pool = {
    accounts: accounts.map(a => ({ account_id: a.id, edition: "CN" })),
    capsules: ["Default", "Team", "Temp"].map(id => ({ id, name: id, edition: "CN", ready: true, launch_arguments: "-mod " + id + " -txt" })),
  } as unknown as ModCapsulePool;
  const onAssign = vi.fn().mockResolvedValue(pool);
  renderMini({ modCapsulePool: pool, onAssign });
  return { accounts, group, onAssign };
}

it("shows the same preset labels in mini mode and when restoring a temporary choice", () => {
  const mod = { id: "installed", name: "Team", edition: "CN", origin: "scanned", ready: true, launch_arguments: "-mod Team -txt" };
  const preset = { ...mod, id: "custom", origin: "custom", launch_arguments: "-mod Team -txt -w" };
  const pool = {
    accounts: [{ account_id: "one", edition: "CN" }],
    capsules: [mod, { ...preset, id: "global", edition: "Global" }, preset],
  } as unknown as ModCapsulePool;
  useAccounts.setState({ accounts: [{ id: "one", display_name: "Leader", auth_mode: "token", initialized: true, mod_args: preset.launch_arguments } as AccountMeta] });
  useGlobalConfig.setState({ config: { ...useGlobalConfig.getState().config!, launch_groups: [
    { id: "team", name: "Team", account_ids: ["one"], members: [{ account_id: "one", mod_args: mod.launch_arguments }] },
  ] } });
  renderMini({ modCapsulePool: pool });
  const saved = screen.getByRole("combobox", { name: "Leader Default Mod" }) as HTMLSelectElement;
  expect(saved.selectedOptions[0].textContent).toBe("Preset 1 · Team");
  expect(saved.title).toContain("Preset 1 · Team");
  fireEvent.change(screen.getByRole("combobox", { name: /Account scope/ }), { target: { value: "team" } });
  const temporary = screen.getByRole("combobox", { name: "Leader Mod for this launch" }) as HTMLSelectElement;
  expect(temporary.selectedOptions[0].textContent).toBe("Installed · Team");
  fireEvent.change(temporary, { target: { value: "custom" } });
  expect(screen.getByRole("option", { name: "Restore scheme · Installed · Team" })).toBeTruthy();
});

it("uses a one-shot Mod per target and restores the scheme after dispatch", async () => {
  const { accounts, group, onAssign } = modFixture();
  const before = JSON.stringify({ accounts, group });
  const choose = (name: string, value: string) => fireEvent.change(screen.getByRole("combobox", { name }), { target: { value } });
  const selected = (name: string) => (screen.getByRole("combobox", { name }) as HTMLSelectElement).value;
  choose("Account scope and launch scheme", "party");
  expect(selected("one Mod for this launch")).toBe("Team");
  expect(selected("two Mod for this launch")).toBe("");
  choose("one Mod for this launch", "");
  choose("two Mod for this launch", "Temp");
  fireEvent.click(screen.getByRole("button", { name: "Start one" }));
  await waitFor(() => expect(invokeCommand).toHaveBeenCalledWith("launch_saved_scheme", { id: "party", revision: 17, accountIds: ["one"], modChoices: { one: null } }));
  expect(selected("one Mod for this launch")).toBe("Team");
  expect(selected("two Mod for this launch")).toBe("Temp");
  await waitFor(() => expect((screen.getByRole("button", { name: "Start 2" }) as HTMLButtonElement).disabled).toBe(false));
  fireEvent.click(screen.getByRole("button", { name: "Start 2" }));
  await waitFor(() => expect(invokeCommand).toHaveBeenCalledWith("launch_saved_scheme", { id: "party", revision: 17, accountIds: ["one", "two"], modChoices: { two: "Temp" } }));
  expect(selected("two Mod for this launch")).toBe("");
  expect(JSON.stringify({ accounts, group })).toBe(before);
  expect(onAssign).not.toHaveBeenCalled();
});
it("uses normal persistent assignment only in All accounts", async () => {
  const { onAssign } = modFixture();
  fireEvent.change(screen.getByRole("combobox", { name: "one Default Mod" }), { target: { value: "Temp" } });
  await waitFor(() => expect(onAssign).toHaveBeenCalledWith("one", "Temp"));
});
