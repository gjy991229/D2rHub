import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { useGlobalConfig } from "../store/globalConfig";
import { prefersReducedMotion, syncMotionPreference } from "../store/motionPreference";
import { useSelectionMotion } from "./useSelectionMotion";
import { Modal } from "../components/ui/Modal";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  delete document.documentElement.dataset.motion;
});

it("tracks live system and application motion preferences and disposes both listeners", () => {
  const system = Object.assign(new EventTarget(), { matches: false });
  vi.stubGlobal("matchMedia", () => system);
  const config = useGlobalConfig.getState().config;
  const dispose = syncMotionPreference();
  try {
    system.matches = true;
    system.dispatchEvent(new Event("change"));
    expect(prefersReducedMotion()).toBe(true);
    useGlobalConfig.setState({ config: { ...config!, ui_motion: "reduced" } });
    system.matches = false;
    system.dispatchEvent(new Event("change"));
    expect(prefersReducedMotion()).toBe(true);
    useGlobalConfig.setState({ config: { ...config!, ui_motion: "full" } });
    expect(prefersReducedMotion()).toBe(false);
    dispose();
    system.matches = true;
    system.dispatchEvent(new Event("change"));
    expect(prefersReducedMotion()).toBe(false);
  } finally {
    dispose();
    useGlobalConfig.setState({ config });
  }
});

it("moves only the selection backing and cancels it when motion is off", () => {
  function Filters({ active, ready = true }: { active: string; ready?: boolean }) {
    const ref = useSelectionMotion<HTMLDivElement>(active);
    if (!ready) return null;
    return <div ref={ref}>{["A", "B"].map(id =>
      <button key={id} aria-pressed={active === id}>{id}</button>)}</div>;
  }
  const { rerender } = render(<Filters active="A" ready={false} />);
  rerender(<Filters active="A" />);
  const [a, b] = screen.getAllByRole("button");
  const cancel = vi.fn();
  const animate = vi.fn(() => ({ cancel }) as unknown as Animation);
  a.animate = b.animate = animate;
  a.getBoundingClientRect = () => new DOMRect(0, 0, 50, 26);
  b.getBoundingClientRect = () => new DOMRect(50, 0, 70, 26);
  rerender(<Filters active="B" />);
  expect(animate).toHaveBeenCalledWith(expect.any(Array), expect.objectContaining({ pseudoElement: "::before" }));
  document.documentElement.dataset.motion = "reduced";
  rerender(<Filters active="A" />);
  expect(cancel).toHaveBeenCalledOnce();
  expect(animate).toHaveBeenCalledOnce();
});

it("a closing dialog is inert and stale exit completion cannot remove a reopened dialog", async () => {
  const draw = (open: boolean) => <Modal open={open} title="Test" onClose={() => {}}>Body</Modal>;
  const { rerender } = render(draw(true));
  const dialog = screen.getByRole("dialog");
  let finish!: () => void;
  const finished = new Promise<void>(resolve => { finish = resolve; });
  dialog.getAnimations = () => [{ finished } as unknown as Animation];
  rerender(draw(false));
  expect(dialog.hasAttribute("inert")).toBe(true);
  rerender(draw(true));
  await act(async () => { finish(); await finished; });
  expect(screen.getByRole("dialog")).toBe(dialog);
  document.documentElement.dataset.motion = "reduced";
  rerender(draw(false));
  expect(dialog.isConnected).toBe(false);
});
