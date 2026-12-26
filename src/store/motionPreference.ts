import { useGlobalConfig } from "./globalConfig";

export function prefersReducedMotion(): boolean {
  return document.documentElement.dataset.motion === "reduced";
}

export function syncMotionPreference() {
  const system = window.matchMedia?.("(prefers-reduced-motion: reduce)");
  const apply = () => {
    document.documentElement.dataset.motion =
      system?.matches || useGlobalConfig.getState().config?.ui_motion === "reduced" ? "reduced" : "full";
  };
  apply();
  system?.addEventListener?.("change", apply);
  const unsubscribe = useGlobalConfig.subscribe((state, previous) => {
    if (state.config?.ui_motion !== previous.config?.ui_motion) apply();
  });
  const dispose = () => {
    unsubscribe();
    system?.removeEventListener?.("change", apply);
  };
  if (import.meta.hot) import.meta.hot.dispose(dispose);
  return dispose;
}
