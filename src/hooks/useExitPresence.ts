import { useLayoutEffect, useState, type RefObject } from "react";
import { prefersReducedMotion } from "../store/motionPreference";

/** Keep a closing surface only for its own CSS exit, never for animations in its children. */
export function useExitPresence(open: boolean, surface: RefObject<HTMLElement | null>) {
  const [present, setPresent] = useState(open);
  useLayoutEffect(() => {
    if (open) {
      setPresent(true);
      return;
    }
    if (!present) return;
    const animations = prefersReducedMotion() ? [] : surface.current?.getAnimations?.() ?? [];
    if (!animations.length) {
      setPresent(false);
      return;
    }
    let disposed = false;
    void Promise.allSettled(animations.map(animation => animation.finished)).then(() => {
      if (!disposed) setPresent(false);
    });
    return () => { disposed = true; };
  }, [open, present, surface]);
  return open || present;
}
