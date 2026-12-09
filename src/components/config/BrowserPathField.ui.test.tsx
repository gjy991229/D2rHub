import { useState } from "react";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { BrowserPathField } from "./BrowserPathField";
import { invokeCommand } from "../../platform/tauri";

vi.mock("../../platform/tauri", () => ({ invokeCommand: vi.fn() }));
afterEach(cleanup);

function Form() {
  const [config, setConfig] = useState({ type: "edge", path: "C:/Edge/msedge.exe" });
  return <BrowserPathField {...config} en={false} onChange={(type, path) => setConfig({ type, path })} />;
}

it("uses only the selected browser and discards a late result after switching again", async () => {
  let finish!: (path: string) => void;
  vi.mocked(invokeCommand).mockImplementation(async (_, args) => args && "browserType" in args && args.browserType === "chrome"
    ? new Promise<string>(resolve => { finish = resolve; }) : "D:/Edge/msedge.exe");
  render(<Form />);
  const select = screen.getByRole("combobox");
  const path = screen.getByRole("textbox") as HTMLInputElement;
  fireEvent.change(select, { target: { value: "chrome" } });
  expect(path.value).toBe("");
  expect(invokeCommand).toHaveBeenCalledWith("detect_browser_path_by_type", { browserType: "chrome" });
  fireEvent.change(select, { target: { value: "edge" } });
  finish("D:/Chrome/chrome.exe");
  await waitFor(() => expect(path.value).toBe("D:/Edge/msedge.exe"));
});
