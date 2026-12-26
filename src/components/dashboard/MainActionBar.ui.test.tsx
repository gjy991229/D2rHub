import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ComponentProps } from "react";
import { useGlobalConfig } from "../../store/globalConfig";
import { useAccounts } from "../../store/accounts";
import type { AccountMeta, GlobalConfig } from "../../store/types";
import type { LaunchGroupController } from "../../hooks/useLaunchGroupController";
import { MainActionBar } from "./MainActionBar";

beforeEach(() => {
  useGlobalConfig.setState({ config: null, saving: false });
  useAccounts.setState({ accounts: [] });
});
afterEach(cleanup);
const props: ComponentProps<typeof MainActionBar> = {
  launching: false, launchableAccountIds: ["a"],
  launchGroups: { draft: null, launch: vi.fn(), toggleFavorite: vi.fn() } as unknown as LaunchGroupController,
  onCancelLaunch: vi.fn(), onStartLaunch: vi.fn(), onAddAccount: vi.fn(), onRequestKillAll: vi.fn(),
  launchGroupPanelOpen: false, onToggleLaunchGroupPanel: vi.fn(), onOpenModManager: vi.fn(), onOpenRoomAutomation: vi.fn(),
};

describe("dashboard close action", () => {
  it("names the global action Close all and preserves the distinction from account-scoped closing", () => {
    const { rerender } = render(<MainActionBar {...props} />);
    expect(screen.getByRole("button", { name: "启动全部可用 1" })).toBeTruthy();
    const closeAll = screen.getByRole("button", { name: "关闭所有游戏" });
    expect(closeAll.title).toContain("包含未由 Hub 启动的游戏");
    fireEvent.click(closeAll);
    expect(props.onRequestKillAll).toHaveBeenCalledOnce();
    rerender(<MainActionBar {...props} batchSelection={{ mode: "close", ids: ["a", "b"] }} />);
    expect(screen.getByRole("button", { name: "关闭选中 (2)" }).title).toBe("仅关闭选中账号的游戏进程");
    expect(screen.queryByRole("button", { name: /启动全部/ })).toBeNull();
    rerender(<MainActionBar {...props} batchSelection={{ mode: "launch", ids: ["a"] }} />);
    expect(screen.queryByRole("button", { name: "关闭所有游戏" })).toBeNull();
  });

  it("previews hidden targets and dispatches exactly the global or selected scope", () => {
    const accounts = Array.from({ length: 21 }, (_, index) => ({
      id: String(index), display_name: `Player ${index}`, is_running: index < 2, initialized: index < 20,
    })) as AccountMeta[];
    useAccounts.setState({ accounts });
    const ready = accounts.slice(2, 20).map(a => a.id);
    const options = { ...props, launchableAccountIds: ready, hiddenAccountIds: new Set(ready), onStartLaunch: vi.fn() };
    const { rerender } = render(<MainActionBar {...options} />);
    fireEvent.click(screen.getByRole("button", { name: "18 个在筛选外" }));
    expect(screen.getAllByRole("listitem")).toHaveLength(18);
    expect(screen.getByText("Player 19")).toBeTruthy();
    fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
    fireEvent.click(screen.getByRole("button", { name: "启动全部可用 18" }));
    expect(options.onStartLaunch).toHaveBeenLastCalledWith(ready);
    rerender(<MainActionBar {...options} batchSelection={{ mode: "launch", ids: ["3"] }} />);
    expect(screen.getByRole("button", { name: "1 个在筛选外" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "启动选中 1" }));
    expect(options.onStartLaunch).toHaveBeenLastCalledWith(["3"]);
    rerender(<MainActionBar {...options} hiddenAccountIds={new Set(["0"])} batchSelection={{ mode: "close", ids: ["0", "1"] }} />);
    fireEvent.click(screen.getByRole("button", { name: "1 个在筛选外" }));
    expect(screen.getByRole("dialog", { name: "将关闭的筛选外账号" })).toBeTruthy();
    expect(screen.getByText("Player 0")).toBeTruthy();
    expect(screen.queryByText("Player 1")).toBeNull();
  });

  it("keeps the compact tool disclosure synchronized with the controlled group", () => {
    useGlobalConfig.setState({ config: { app_language: "en-US", launch_groups: [] } as unknown as GlobalConfig });
    render(<MainActionBar {...props} />);
    const toggle = screen.getByRole("button", { name: "More tools" });
    const group = document.getElementById(toggle.getAttribute("aria-controls")!);
    expect(group?.dataset.expanded).toBe("false");
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(group?.dataset.expanded).toBe("true");
    expect(screen.getByRole("button", { name: "Launch all ready 1" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Fewer tools" }));
    expect(group?.dataset.expanded).toBe("false");
  });

  it("renders English close actions directly and prevents dispatch during uncertainty or execution", () => {
    useGlobalConfig.setState({ config: { app_language: "en-US", launch_groups: [] } as unknown as GlobalConfig });
    const { rerender } = render(<MainActionBar {...props} />);
    expect(screen.getByRole("button", { name: "Close all games" })).toBeTruthy();
    rerender(<MainActionBar {...props} batchUncertain batchSelection={{ mode: "close", ids: ["a"] }} />);
    expect(screen.getByRole("button", { name: "Close selected (1)" })).toHaveProperty("disabled", true);
    rerender(<MainActionBar {...props} batchBusy />);
    expect(screen.getByRole("button", { name: "Working…" })).toHaveProperty("disabled", true);
  });
});
