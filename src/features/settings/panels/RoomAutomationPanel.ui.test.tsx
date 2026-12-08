import { readText } from "@tauri-apps/plugin-clipboard-manager";
import { copyRoomRule } from "../../roomAutomation/ruleShare";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { RoomAutomationGateway, RoomAutomationSyncHandlers } from "../../roomAutomation/gateway";
import type {
  RoomAutomationConfig,
  RoomAutomationConfigSnapshot,
  RoomAutomationSaveOutcome,
  RoomAutomationWorkflowStatus,
} from "../../roomAutomation/types";
import { RoomAutomationPanel } from "./RoomAutomationPanel";
import * as toast from "../../../components/ui/Toast";
import type { ModCapsulePool } from "../../../store/types";

const { invokeCommand } = vi.hoisted(() => ({
  invokeCommand: vi.fn(async () => undefined),
}));

vi.mock("../../../platform/tauri", async () => {
  const actual = await vi.importActual<typeof import("../../../platform/tauri")>("../../../platform/tauri");
  return { ...actual, invokeCommand };
});

const config: RoomAutomationConfig = {
  enabled: true,
  primary_account_id: "one",
  follower_account_ids: ["two"],
  auto_followers_enabled: false,
  auto_followers_delay_secs: 5,
  follower_join_mode: "simultaneous",
  follower_join_interval_secs: 3,
  shortcut: "Ctrl+Alt+R",
  join_shortcut: "Ctrl+Alt+J",
  name_prefix: "run-",
  password: "pw",
  next_sequence: 7,
  sequence_width: 3,
  background_text_strategy: "post_keys",
  strategy_version: 17,
  flow: { step_delay_ms: 80, character_delay_ms: 10 },
};

const snapshot: RoomAutomationConfigSnapshot = {
  schema_version: 1,
  generation: 4,
  config,
  normalization: {
    source_strategy_version: 17,
    target_strategy_version: 17,
    changed: false,
  },
};

const idleStatus: RoomAutomationWorkflowStatus = {
  revision: 3,
  task_id: null,
  running: false,
  phase: "idle",
  recovery_action: null,
  waiting_mode: null,
  room_name: null,
  room_sequence: null,
  attempt: 0,
  primary_account_id: null,
  follower_account_ids: [],
  completed_follower_account_ids: [],
  started_at: null,
  last_error: null,
};

function makeGateway(
  status: RoomAutomationWorkflowStatus = idleStatus,
) {
  let handlers: RoomAutomationSyncHandlers | null = null;
  const saveConfig = vi.fn(async (
    _generation: number,
    next: RoomAutomationConfig,
  ): Promise<RoomAutomationSaveOutcome> => ({
    snapshot: {
      ...snapshot,
      generation: 5,
      config: next,
    },
    apply_warning: null,
  }));
  const gateway: RoomAutomationGateway = {
    getConfig: vi.fn(async () => snapshot),
    saveConfig,
    getStatus: vi.fn(async () => status),
    startPrimary: vi.fn(async (): Promise<RoomAutomationWorkflowStatus> => ({ ...status, revision: status.revision + 1, phase: "primary", running: true })),
    startFollowers: vi.fn(async (): Promise<RoomAutomationWorkflowStatus> => ({ ...status, revision: status.revision + 1, phase: "followers", running: true })),
    retry: vi.fn(async (): Promise<RoomAutomationWorkflowStatus> => ({ ...status, revision: status.revision + 1, phase: "primary", running: true })),
    cancel: vi.fn(async (): Promise<RoomAutomationWorkflowStatus> => ({ ...status, revision: status.revision + 1, phase: "cancelled", running: false })),
    startSync: vi.fn(async (nextHandlers) => {
      handlers = nextHandlers;
      nextHandlers.onConfig(snapshot);
      nextHandlers.onStatus(status);
      return () => undefined;
    }),
  };
  return { gateway, saveConfig, getHandlers: () => handlers };
}

const accounts = [
  { id: "one", display_name: "Leader", initialized: true },
  { id: "two", display_name: "Follower", initialized: true },
] as never;

const capsulePool: ModCapsulePool = {
  generation: 1,
  scanned_at: "2026-09-02T00:00:00+08:00",
  capsules: [{
    id: "cn:rooms",
    edition: "CN",
    name: "Rooms",
    origin: "scanned",
    launch_arguments: "-mod Rooms -txt -assettestmode 1",
    default_launch_arguments: "-mod Rooms -txt -assettestmode 1",
    feature_groups: ["in_game_room_tools"],
    processed: true,
    source_eligible: true,
    update_required: false,
    ready: true,
    deletable: false,
    assigned_account_ids: ["one"],
  }],
  accounts: [
    { account_id: "one", account_name: "Leader", edition: "CN", selected_capsule_id: "cn:rooms", legacy_mod_arguments: "-mod Rooms -txt", issue: null },
    { account_id: "two", account_name: "Follower", edition: "CN", selected_capsule_id: null, legacy_mod_arguments: "", issue: null },
  ],
};

vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ readText: vi.fn(), writeText: vi.fn() }));

afterEach(cleanup);

describe("RoomAutomationPanel", () => {
  it("opens background tasks from the workflow error indicator", async () => {
    const { gateway } = makeGateway({ ...idleStatus, phase: "error", task_id: 9, last_error: "主号窗口已关闭" });
    const onOpenTasks = vi.fn();
    render(<RoomAutomationPanel accounts={accounts} gateway={gateway} onOpenTasks={onOpenTasks} />);
    fireEvent.click(await screen.findByRole("button", { name: "需要处理，查看后台任务" }));
    expect(onOpenTasks).toHaveBeenCalledOnce();
  });

  it("links to maintenance instead of repairing from the unavailable screen", async () => {
    const { gateway } = makeGateway();
    vi.mocked(gateway.startSync).mockRejectedValueOnce("invalid JSON");
    const onOpenMaintenance = vi.fn();
    render(<RoomAutomationPanel accounts={accounts} gateway={gateway} onOpenMaintenance={onOpenMaintenance} />);
    expect(await screen.findByText(/invalid JSON/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "检查并修复配置" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "前往维护与迁移" }));
    expect(onOpenMaintenance).toHaveBeenCalledOnce();
  });

  it("does not expose a join-only setting", async () => {
    const { gateway } = makeGateway();
    render(<RoomAutomationPanel accounts={accounts} gateway={gateway} />);
    await screen.findByText(/未创建房间时，也可用跟房快捷键/);
    expect(screen.queryByRole("switch", { name: "只跟房（不创建）" })).toBeNull();
  });

  it("allows enabling with missing room tools and defers compatibility to launch", async () => {
    const { gateway } = makeGateway();
    const disabledSnapshot = { ...snapshot, config: { ...config, enabled: false } };
    gateway.startSync = vi.fn(async (handlers) => {
      handlers.onConfig(disabledSnapshot);
      handlers.onStatus(idleStatus);
      return () => undefined;
    });
    const onRequireRoomTools = vi.fn();
    const user = userEvent.setup();
    render(
      <RoomAutomationPanel
        accounts={accounts}
        gateway={gateway}
        modCapsulePool={capsulePool}
        onRequireRoomTools={onRequireRoomTools}
      />,
    );

    expect(await screen.findByText("配置会保留，但快捷键和跟房任务均不会运行。")).toBeTruthy();
    expect(screen.queryByText("局内房间工具是必要条件")).toBeNull();
    await user.click(screen.getByRole("switch", { name: "启用自动跟房模块" }));
    expect(screen.queryByRole("heading", { name: "启用自动跟房" })).toBeNull();
    expect(onRequireRoomTools).not.toHaveBeenCalled();
  });

  it("keeps the room primary independent from the recognition target", async () => {
    const { gateway, saveConfig } = makeGateway();
    const disabledSnapshot = { ...snapshot, config: { ...config, enabled: false } };
    gateway.startSync = vi.fn(async (handlers) => {
      handlers.onConfig(disabledSnapshot);
      handlers.onStatus(idleStatus);
      return () => undefined;
    });
    const readyPool: ModCapsulePool = {
      ...capsulePool,
      capsules: [{ ...capsulePool.capsules[0], assigned_account_ids: ["one", "two"] }],
      accounts: capsulePool.accounts.map((entry) => ({ ...entry, selected_capsule_id: "cn:rooms" })),
    };
    const user = userEvent.setup();
    render(<RoomAutomationPanel accounts={accounts} gateway={gateway} modCapsulePool={readyPool}
      recognitionEnabled recognitionAccountId="two" />);

    await user.click(await screen.findByRole("switch", { name: "启用自动跟房模块" }));
    await waitFor(() => expect(saveConfig).toHaveBeenCalled());
    const saved = saveConfig.mock.calls[saveConfig.mock.calls.length - 1]?.[1];
    expect(saved.primary_account_id).toBe("one");
    expect(saved.follower_account_ids).toEqual(["two"]);
  });

  it("keeps module copy local, shows a room preview, and saves with generation CAS", async () => {
    const { gateway, saveConfig } = makeGateway();
    render(<RoomAutomationPanel accounts={accounts} language="en-US" gateway={gateway} />);

    expect(await screen.findByRole("heading", { name: "Room Automation" })).toBeTruthy();
    expect(screen.getByText("run-007")).toBeTruthy();

    fireEvent.change(screen.getByLabelText("Room prefix"), { target: { value: "chaos-" } });
    await waitFor(() => expect(saveConfig.mock.calls[saveConfig.mock.calls.length - 1]?.[1].name_prefix).toBe("chaos-"));
    expect(saveConfig.mock.calls[0][0]).toBe(4);
    expect(await screen.findByText("chaos-007")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Apply settings/ })).toBeNull();
  });

  it("removes the redundant manual room action bar", async () => {
    const { gateway } = makeGateway();
    render(<RoomAutomationPanel accounts={accounts} gateway={gateway} />);
    expect(await screen.findByRole("heading", { name: "自动跟房" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /主账号创建房间/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /让跟随账号加入/ })).toBeNull();
  });

  it("auto-saves valid edits without an apply or discard boundary", async () => {
    const { gateway, saveConfig } = makeGateway();
    const user = userEvent.setup();
    render(<RoomAutomationPanel accounts={accounts} language="en-US" gateway={gateway} />);

    const prefix = await screen.findByLabelText("Room prefix") as HTMLInputElement;
    await user.clear(prefix);
    await user.type(prefix, "instant-");

    await waitFor(() => expect(saveConfig.mock.calls[saveConfig.mock.calls.length - 1]?.[1].name_prefix).toBe("instant-"));
    expect(screen.queryByRole("button", { name: /Apply settings|Discard/ })).toBeNull();
    await waitFor(() => expect(screen.getByText("Settings applied")).toBeTruthy());
  });

  it("keeps a stale save conflict sticky until an explicit reload", async () => {
    const notify = vi.spyOn(toast, "showToast");
    const { gateway, saveConfig } = makeGateway();
    saveConfig.mockRejectedValueOnce(new Error("stale generation"));
    const user = userEvent.setup();
    render(<RoomAutomationPanel accounts={accounts} language="en-US" gateway={gateway} />);

    const prefix = await screen.findByLabelText("Room prefix") as HTMLInputElement;
    await user.clear(prefix);
    await user.type(prefix, "local-");

    expect(await screen.findByText(/Settings changed elsewhere/)).toBeTruthy();
    expect(notify).toHaveBeenCalledWith("error", expect.stringContaining("stale generation"));
    await user.type(prefix, "again");
    expect(screen.getByText(/Settings changed elsewhere/)).toBeTruthy();
    expect(notify).toHaveBeenCalledTimes(1);
    notify.mockRestore();

    await user.click(screen.getByRole("button", { name: "Reload" }));
    await waitFor(() => expect(screen.queryByText(/Settings changed elsewhere/)).toBeNull());
  });

  it("captures canonical shortcuts instead of accepting free-form text", async () => {
    const { gateway, saveConfig } = makeGateway();
    const user = userEvent.setup();
    render(<RoomAutomationPanel accounts={accounts} language="en-US" gateway={gateway} />);

    await user.click(await screen.findByText("Shortcuts & join behavior"));
    const shortcut = await screen.findByRole("button", { name: "Create-room shortcut" });
    await user.click(shortcut);
    expect(shortcut.textContent).toBe("Press a key combination…");
    fireEvent.keyDown(shortcut, { key: "F12", ctrlKey: true, shiftKey: true });
    await waitFor(() => expect(shortcut.textContent).toBe("Ctrl+Shift+F12"));

    await user.click(shortcut);
    fireEvent.keyDown(shortcut, { key: "+", code: "NumpadAdd", ctrlKey: true });
    await waitFor(() => expect(shortcut.textContent).toBe("Ctrl+Num+"));
    await waitFor(() => expect(saveConfig.mock.calls[saveConfig.mock.calls.length - 1]?.[1].shortcut).toBe("Ctrl+Num+"));
  });

  it("keeps settings editable without rendering the removed current-task controls", async () => {
    const { gateway, getHandlers, saveConfig } = makeGateway();
    const user = userEvent.setup();
    render(<RoomAutomationPanel accounts={accounts} language="en-US" gateway={gateway} />);

    const prefix = await screen.findByLabelText("Room prefix") as HTMLInputElement;
    await user.clear(prefix);
    await user.type(prefix, "local-");
    getHandlers()?.onStatus({
      ...idleStatus,
      revision: 9,
      task_id: 31,
      running: false,
      phase: "waiting",
      recovery_action: null,
      waiting_mode: { mode: "manual" },
      room_name: "run-007",
      room_sequence: 7,
      primary_account_id: "one",
      follower_account_ids: ["two"],
    });

    expect(screen.queryByRole("button", { name: "Cancel task" })).toBeNull();
    expect(screen.queryByText("Current task")).toBeNull();
    expect((screen.getByLabelText("Room prefix") as HTMLInputElement).disabled).toBe(false);
    await waitFor(() => expect(saveConfig.mock.calls[saveConfig.mock.calls.length - 1]?.[1].name_prefix).toBe("local-"));
  });

  it("accepts a durable save outcome while surfacing a later lifecycle warning", async () => {
    const { gateway, saveConfig } = makeGateway();
    const committed = {
      ...snapshot,
      generation: 5,
      config: { ...config, name_prefix: "saved-" },
    };
    saveConfig.mockResolvedValueOnce({
      snapshot: committed,
      apply_warning: "shortcut reload failed",
    });
    render(<RoomAutomationPanel accounts={accounts} language="en-US" gateway={gateway} />);

    const prefix = await screen.findByLabelText("Room prefix") as HTMLInputElement;
    fireEvent.change(prefix, { target: { value: "saved-" } });

    expect(await screen.findByText(/Settings were saved, but the module could not apply them immediately/)).toBeTruthy();
    expect((screen.getByLabelText("Room prefix") as HTMLInputElement).value).toBe("saved-");
    expect(screen.getByText("Settings applied")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Apply settings/ })).toBeNull();
  });

  it("restores the authored default input timing from the advanced section", async () => {
    const { gateway, saveConfig } = makeGateway();
    const user = userEvent.setup();
    render(<RoomAutomationPanel accounts={accounts} language="en-US" gateway={gateway} />);

    await user.click(await screen.findByRole("button", { name: "Advanced timing" }));
    const stepDelay = await screen.findByLabelText("Step delay (ms)") as HTMLInputElement;
    expect(stepDelay.value).toBe("80");
    const timeout = screen.getByLabelText("Synchronous key timeout (ms)") as HTMLInputElement;
    expect(timeout.value).toBe("2000");
    fireEvent.change(timeout, { target: { value: "3500" } });

    await user.click(screen.getByRole("button", { name: "Restore default timing" }));

    expect((screen.getByLabelText("Step delay (ms)") as HTMLInputElement).value).toBe("50");
    expect((screen.getByLabelText("A to V interval (ms)") as HTMLInputElement).value).toBe("100");
    expect((screen.getByLabelText("Wait after form opens (ms)") as HTMLInputElement).value).toBe("300");
    expect((screen.getByLabelText("Ctrl-to-A delay (ms)") as HTMLInputElement).value).toBe("50");
    expect((screen.getByLabelText("V to Ctrl release delay (ms)") as HTMLInputElement).value).toBe("50");
    expect((screen.getByLabelText("Key hold duration (ms)") as HTMLInputElement).value).toBe("50");
    expect(timeout.value).toBe("2000");

    const saved = () => saveConfig.mock.calls[saveConfig.mock.calls.length - 1]?.[1];
    await waitFor(() => expect(saved()?.flow).toEqual({
      step_delay_ms: 50,
      character_delay_ms: 50,
      key_hold_ms: 50,
      chord_hold_ms: 100,
      form_settle_ms: 300,
      physical_ctrl_settle_ms: 50,
      sync_message_timeout_ms: 2000,
    }));
  });

  it("persists a custom synchronous key timeout from advanced input timing", async () => {
    const { gateway, saveConfig } = makeGateway();
    render(<RoomAutomationPanel accounts={accounts} language="en-US" gateway={gateway} />);
    await userEvent.click(await screen.findByRole("button", { name: "Advanced timing" }));
    const timeout = await screen.findByLabelText("Synchronous key timeout (ms)") as HTMLInputElement;
    expect(timeout.min).toBe("250");
    expect(timeout.max).toBe("5000");
    expect(timeout.closest("details")?.querySelector("summary")?.textContent).toContain("Advanced input timing");
    fireEvent.change(timeout, { target: { value: "3500" } });
    await waitFor(() => expect(saveConfig.mock.calls[saveConfig.mock.calls.length - 1]?.[1].flow.sync_message_timeout_ms).toBe(3500));
  });

});

it("autosaves identical pasted rules with an explicit chat reset", async () => {
  const { gateway } = makeGateway();
  vi.mocked(readText).mockResolvedValue(copyRoomRule(config));
  const user = userEvent.setup();
  render(<RoomAutomationPanel accounts={accounts} gateway={gateway} />);
  await user.click(await screen.findByRole("button", { name: "粘贴" }));
  await waitFor(() => expect(gateway.saveConfig).toHaveBeenCalledWith(snapshot.generation, expect.objectContaining({ name_prefix: config.name_prefix }), true));
});

it("switches to shared follower with primary listening and join-only shortcut labels", async () => {
  const user = userEvent.setup();
  const { gateway, saveConfig } = makeGateway();
  render(<RoomAutomationPanel accounts={accounts} gateway={gateway} />);
  await user.click(await screen.findByRole("radio", { name: /拼房跟随/ }));
  expect(screen.getByText("加入下一局")).toBeTruthy();
  expect(screen.queryByText("建房后等待手动确认。")).toBeNull();
  expect(screen.getByText(/无需将主号重复勾选为小号/)).toBeTruthy();
  await waitFor(() => expect(saveConfig).toHaveBeenCalledWith(4, expect.objectContaining({ collaboration_mode: "follower", primary_account_id: "one", follower_account_ids: ["two"] })));
});

it("retains the room draft across sections while isolating account and timing controls", async () => {
  const { gateway, saveConfig } = makeGateway(); const user = userEvent.setup();
  render(<RoomAutomationPanel accounts={accounts} gateway={gateway} />);
  const prefix = await screen.findByLabelText("房名开头");
  fireEvent.change(prefix, { target: { value: "changed-" } });
  expect(screen.queryByRole("radio", { name: "Leader" })).toBeNull();
  await user.click(screen.getByRole("button", { name: /参与账号/ }));
  expect(screen.getByRole("radio", { name: "Leader" })).toBeTruthy();
  expect(prefix.closest("[hidden]")).toBeTruthy();
  await user.click(screen.getByRole("button", { name: "房间与操作" }));
  expect((screen.getByLabelText("房名开头") as HTMLInputElement).value).toBe("changed-");
  await waitFor(() => expect(saveConfig.mock.lastCall?.[1].name_prefix).toBe("changed-"));
});
