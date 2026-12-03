export type CollaborationMode = "default" | "host" | "follower" | "uber_diablo";
export interface RoomFlowStrategy {
  step_delay_ms: number;
  character_delay_ms: number;
  /** Legacy snapshots default to a 50 ms key hold. */
  key_hold_ms?: number;
  /** Delay from A/V release to Ctrl release; defaults to 50 ms. */
  chord_hold_ms?: number;
  /** Wait after opening a room form; defaults to 300 ms. */
  form_settle_ms?: number;
  /** Ctrl lead time before A/V down; defaults to 50 ms. */
  physical_ctrl_settle_ms?: number;
  /** Maximum wait for one synchronous key message; defaults to 2000 ms. */
  sync_message_timeout_ms?: number;
}

export type FollowerJoinMode = "simultaneous" | "interval";

export interface RoomAutomationConfig {
  collaboration_mode?: CollaborationMode;
  show_uber_diablo_in_quick_settings?: boolean;
  enabled: boolean;
  primary_account_id: string;
  follower_account_ids: string[];
  auto_followers_enabled: boolean;
  auto_followers_delay_secs: number;
  /** Absent only on a legacy snapshot; the UI treats it as `simultaneous`. */
  follower_join_mode?: FollowerJoinMode;
  /** Absent only on a legacy snapshot; the UI treats it as 3 seconds. */
  follower_join_interval_secs?: number;
  /** Legacy snapshots default to enabled; the create shortcut restores these windows. */
  minimize_followers_after_join?: boolean;
  /** Absent only on a legacy snapshot; the UI treats it as 20 seconds. */
  minimize_followers_delay_secs?: number;
  shortcut: string;
  join_shortcut: string;
  name_prefix: string;
  password: string;
  next_sequence: number;
  sequence_width: number;
  /** Backend-owned revision; preserved across ordinary edits. */
  chat_signal_epoch?: number;
  background_text_strategy: "post_keys" | "send_keys";
  strategy_version: number;
  flow: RoomFlowStrategy;
}

export interface RoomAutomationNormalizationReport {
  source_strategy_version: number;
  target_strategy_version: number;
  changed: boolean;
}

export interface RoomAutomationConfigSnapshot {
  schema_version: number;
  generation: number;
  config: RoomAutomationConfig;
  normalization: RoomAutomationNormalizationReport;
}

export interface RoomAutomationSaveOutcome {
  snapshot: RoomAutomationConfigSnapshot;
  apply_warning: string | null;
}

export type RoomAutomationPhase =
  | "idle"
  | "primary"
  | "waiting"
  | "followers"
  | "complete"
  | "cancelled"
  | "error";

export type RoomAutomationWaitingMode =
  | { mode: "manual" }
  | { mode: "automatic"; delay_secs: number };

export type RoomAutomationRecoveryAction = "retry_primary" | "resume_followers";

export interface RoomAutomationWorkflowStatus {
  revision: number;
  task_id: number | null;
  running: boolean;
  phase: RoomAutomationPhase;
  recovery_action: RoomAutomationRecoveryAction | null;
  waiting_mode: RoomAutomationWaitingMode | null;
  room_name: string | null;
  room_sequence: number | null;
  attempt: number;
  primary_account_id: string | null;
  follower_account_ids: string[];
  completed_follower_account_ids: string[];
  undelivered_follower_account_ids?: string[];
  started_at: string | null;
  last_error: string | null;
}

