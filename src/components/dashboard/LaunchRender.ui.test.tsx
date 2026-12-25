import { act, cleanup, render } from "@testing-library/react";
import { Profiler } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { useLaunch } from "../../store/launch";
import type { AccountMeta } from "../../store/types";
import { SortableAccountCard } from "./SortableAccountCard";

vi.mock("./AccountCard", () => ({ AccountGridItem: () => null }));

afterEach(() => {
  cleanup();
  useLaunch.setState({ progress: {}, logs: [] });
});

it("only rerenders the affected account on launch progress", () => {
  const renders = Array<number>(24).fill(0);
  const action = vi.fn();
  render(<>{renders.map((_, i) => (
    <Profiler key={i} id={String(i)} onRender={(_, phase) => { if (phase !== "mount") renders[i]++; }}>
      <SortableAccountCard account={{ id: String(i) } as AccountMeta} onRename={action}
        onDelete={action} onConfigure={action} onLaunch={action} onBattleNetOnly={action} />
    </Profiler>
  ))}</>);
  renders.fill(0);
  for (let i = 0; i < 10; i++) {
    act(() => useLaunch.getState().addProgressAndLog({
      task_id: 1, account_id: "0", step: "game", status: "running", message: String(i),
    }));
  }
  expect(renders[0]).toBe(10);
  expect(renders.slice(1).reduce((sum, n) => sum + n, 0)).toBe(0);
});
