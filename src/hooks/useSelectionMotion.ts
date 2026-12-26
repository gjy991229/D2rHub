import { useCallback, useLayoutEffect, useRef } from "react";
import { prefersReducedMotion } from "../store/motionPreference";

const selectedButton = 'button[aria-pressed="true"], button[aria-selected="true"]';

/** Move only the backing of a segmented control. Labels, focus and hit areas stay put. */
export function useSelectionMotion<T extends HTMLElement>(value: string) {
  const group = useRef<T>(null);
  const previous = useRef<HTMLElement | null>(null);
  // Conditional tab lists can mount after their owner (e.g. when account data arrives).
  const attach = useCallback((node: T | null) => {
    group.current = node;
    previous.current = node?.querySelector<HTMLElement>(selectedButton) ?? null;
  }, []);

  useLayoutEffect(() => {
    const target = group.current?.querySelector<HTMLElement>(selectedButton) ?? null;
    const source = previous.current;
    previous.current = target;
    if (!target?.animate || !source?.isConnected || source === target || prefersReducedMotion()) return;

    const from = source.getBoundingClientRect();
    const to = target.getBoundingClientRect();
    if (!to.width || !from.width || !to.height) return;
    const dx = from.left - to.left;
    const dy = from.top - to.top;
    // Long jumps across navigation groups should not sweep over unrelated labels.
    const distant = Math.abs(dy) > to.height * 2 || Math.abs(dx) > to.width * 3;
    const motion = target.animate(
      distant ? [{ opacity: 0 }, { opacity: 1 }] : [
        { transform: `translate(${dx}px, ${dy}px) scaleX(${from.width / to.width})` },
        { transform: "none" },
      ],
      { pseudoElement: "::before", duration: 170, easing: "cubic-bezier(.2,.76,.24,1)" },
    );
    return () => motion?.cancel();
  }, [value]);

  return attach;
}
