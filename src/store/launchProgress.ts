import type { LaunchProgress } from "./types";

// The mutex worker and login monitor run concurrently. Neither alone means ready.
export const launchStages = ["queue", "clean", "copy", "launch", "game", "login", "cleanup", "done"] as const;
export type LaunchStage = typeof launchStages[number];

export function stageOf(step: string): LaunchStage | undefined {
  switch (step) {
    case "connect":
    case "mutex":
    case "login": return "login";
    case "checkpoint": return "cleanup";
    default: return launchStages.find(stage => stage === step);
  }
}

export function nextProgress(previous: LaunchProgress | undefined, event: LaunchProgress) {
  // Delayed window diagnostics belong in the log, never in the active progress bar.
  if (event.step === "window" || (event.step === "queue" && event.status === "warning")) return previous;
  if (!previous || previous.task_id === undefined || event.task_id === undefined) return event;
  if (event.task_id !== previous.task_id) return event.task_id > previous.task_id ? event : previous;
  // The optional Battle.net reopen starts a second clean phase in the same task.
  if (event.status === "error" || event.step === "done" || event.step === "clean") return event;
  const from = stageOf(previous.step);
  const to = stageOf(event.step);
  if (from && to && launchStages.indexOf(to) < launchStages.indexOf(from)) return previous;
  return event;
}
