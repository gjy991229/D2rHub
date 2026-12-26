import { act, renderHook } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { AccountMeta } from "../store/types";
import { useDashboardDialogs } from "./useDashboardDialogs";

vi.mock("../platform/tauri", () => ({ listenEvent: vi.fn() }));

it("never reuses a previous account while switching dialog modes", () => {
  const { result } = renderHook(() => useDashboardDialogs(false));
  const first = { id: "one" } as AccountMeta;
  const second = { id: "two" } as AccountMeta;
  act(() => result.current.openToken(first));
  expect(result.current.tokenUpdateAccount).toBe(first);
  act(() => result.current.openReinitialize(second));
  expect(result.current.tokenUpdateAccount).toBeNull();
  expect(result.current.reinitializeAccount).toBe(second);
  act(() => result.current.openCreate());
  expect(result.current.reinitializeAccount).toBeNull();
  expect(result.current.showInit).toBe(true);
  act(() => result.current.closeAccount());
  expect(result.current.showInit).toBe(false);
});

it("clears account targeting when opening settings from another entry point", () => {
  const { result } = renderHook(() => useDashboardDialogs(false));
  act(() => result.current.openSettings("accounts", "one"));
  act(() => result.current.openModManager("add", "CN"));
  expect(result.current.settings).toEqual({
    open: true, tab: "mod-processing:add:CN", accountId: null, revision: 2,
  });
  act(() => result.current.openModManager(undefined, "Steam"));
  expect(result.current.settings.tab).toBe("mod-processing:library:Steam");
  act(() => result.current.openModManager());
  expect(result.current.settings.tab).toBe("mod-processing");
});
