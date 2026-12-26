import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { invokeCommand } from "../platform/tauri";
import { useGlobalConfig } from "../store/globalConfig";
import { SetupWizard } from "./SetupWizard";

vi.mock("../platform/tauri", () => ({ invokeCommand: vi.fn() }));
vi.mock("../components/ui/Toast", () => ({ showToast: vi.fn() }));

afterEach(() => {
  cleanup();
  useGlobalConfig.setState({ config: null });
  vi.resetAllMocks();
});

it("keeps the missing-installation explanation visible on a short last step", async () => {
  vi.mocked(invokeCommand).mockResolvedValue(null);
  const complete = vi.fn();
  render(<SetupWizard onComplete={complete} />);
  fireEvent.click(screen.getByRole("button", { name: "6. 浏览器" }));
  const content = document.querySelector<HTMLDivElement>(".setup-step-content")!;
  Object.defineProperty(content, "scrollHeight", { value: 300 });
  fireEvent.click(screen.getByRole("button", { name: "完成设置" }));
  expect((await screen.findByRole("alert")).textContent).toContain("国服、国际服或 Steam");
  await waitFor(() => expect(content.scrollTop).toBe(300));
  expect(complete).not.toHaveBeenCalled();
});

it("can skip CN setup and save just the detected Steam installation", async () => {
  vi.mocked(invokeCommand).mockImplementation(async (cmd, args) => {
    if (cmd === "detect_steam_path") return "D:\\Steam";
    if (cmd === "get_steam_game_directory") return "E:\\Games\\Diablo II Resurrected";
    if (cmd === "save_global_config" && args && "config" in args) return args.config;
    return null;
  });
  const complete = vi.fn();
  render(<SetupWizard onComplete={complete} />);
  fireEvent.click(screen.getByRole("button", { name: "直接配置国际服或 Steam" }));
  expect(screen.getByRole("button", { name: "4. 国际服游戏安装目录" }).getAttribute("aria-current")).toBe("step");
  await screen.findByDisplayValue("E:\\Games\\Diablo II Resurrected");
  fireEvent.click(screen.getByRole("button", { name: "下一步" }));
  fireEvent.click(screen.getByRole("button", { name: "下一步" }));
  fireEvent.click(screen.getByRole("button", { name: "完成设置" }));
  await waitFor(() => expect(complete).toHaveBeenCalledOnce());
  expect(invokeCommand).toHaveBeenCalledWith("save_global_config", {
    config: expect.objectContaining({
      first_run_complete: true, steam_path: "D:\\Steam", cn_game_path: "", global_game_path: "",
    }),
  });
});
