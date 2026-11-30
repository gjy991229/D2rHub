import type { RoomAutomationConfig, RoomFlowStrategy } from "./types";

export interface RoomAutomationValidation {
  valid: boolean;
  fieldErrors: Partial<Record<
    | "primary"
    | "followers"
    | "shortcuts"
    | "prefix"
    | "password"
    | "sequence"
    | "timing",
    string
  >>;
}

const NAMED_SHORTCUT_KEYS: Record<string, string> = {
  space: "Space",
  enter: "Enter",
  tab: "Tab",
  escape: "Escape",
  esc: "Escape",
  backspace: "Backspace",
  delete: "Delete",
  del: "Delete",
  insert: "Insert",
  ins: "Insert",
  home: "Home",
  end: "End",
  pageup: "PageUp",
  pagedown: "PageDown",
  up: "Up",
  arrowup: "Up",
  down: "Down",
  arrowdown: "Down",
  left: "Left",
  arrowleft: "Left",
  right: "Right",
  arrowright: "Right",
  printscreen: "PrintScreen",
  scrolllock: "ScrollLock",
  pause: "Pause",
  numlock: "NumLock",
  "num*": "Num*",
  "num+": "Num+",
  "num-": "Num-",
  "num.": "Num.",
  "num/": "Num/",
};

function canonicalShortcutKey(value: string): string | null {
  if (value.length === 1 && /^[\x21-\x7e]$/.test(value) && value !== "+") {
    return value.toUpperCase();
  }
  const lower = value.toLowerCase();
  if (NAMED_SHORTCUT_KEYS[lower]) return NAMED_SHORTCUT_KEYS[lower];
  const functionKey = /^f(\d{1,2})$/.exec(lower);
  if (functionKey && Number(functionKey[1]) >= 1 && Number(functionKey[1]) <= 24) {
    return `F${Number(functionKey[1])}`;
  }
  const numpadKey = /^num(\d)$/.exec(lower);
  if (numpadKey) return `Num${numpadKey[1]}`;
  const virtualKey = /^vk([0-9a-f]{1,4})$/i.exec(value);
  return virtualKey ? `VK${virtualKey[1].toUpperCase()}` : null;
}

/** Mirrors the backend shortcut grammar and stable Ctrl/Alt/Shift order. */
export function canonicalizeRoomAutomationShortcut(value: string): string | null {
  if (!value.trim()) return null;
  const modifiers = { ctrl: false, alt: false, shift: false };
  let key: string | null = null;

  const rawComponents = value.split("+");
  if (rawComponents[rawComponents.length - 1]?.trim() === ""
    && rawComponents[rawComponents.length - 2]?.trim().toLowerCase() === "num") {
    rawComponents.splice(-2, 2, "Num+");
  }
  for (const rawComponent of rawComponents) {
    const component = rawComponent.trim();
    if (!component) return null;
    switch (component.toLowerCase()) {
      case "ctrl":
      case "control":
        if (modifiers.ctrl) return null;
        modifiers.ctrl = true;
        break;
      case "alt":
        if (modifiers.alt) return null;
        modifiers.alt = true;
        break;
      case "shift":
        if (modifiers.shift) return null;
        modifiers.shift = true;
        break;
      case "win":
      case "meta":
      case "cmd":
      case "command":
        return null;
      default: {
        if (key) return null;
        key = canonicalShortcutKey(component);
        if (!key) return null;
      }
    }
  }

  if (!key) return null;
  return [
    modifiers.ctrl ? "Ctrl" : null,
    modifiers.alt ? "Alt" : null,
    modifiers.shift ? "Shift" : null,
    key,
  ].filter(Boolean).join("+");
}

/**
 * Timing every room-form flow starts from. Keep in sync with the `FlowStrategy`
 * defaults in `src-tauri/src/capabilities/room_automation/model.rs`.
 */
export const DEFAULT_ROOM_FLOW_TIMING: Required<RoomFlowStrategy> = {
  step_delay_ms: 50,
  character_delay_ms: 50,
  key_hold_ms: 50,
  chord_hold_ms: 100,
  form_settle_ms: 300,
  physical_ctrl_settle_ms: 50,
  sync_message_timeout_ms: 2000,
};

export function roomAutomationConfigsEqual(
  left: RoomAutomationConfig | null,
  right: RoomAutomationConfig | null,
): boolean {
  if (!left || !right) return left === right;
  const withDefaults = (config: RoomAutomationConfig) => ({
    ...config,
    collaboration_mode: config.collaboration_mode ?? "default",
    follower_join_mode: config.follower_join_mode ?? "simultaneous",
    follower_join_interval_secs: config.follower_join_interval_secs ?? 3,
    minimize_followers_after_join: config.minimize_followers_after_join ?? true,
    minimize_followers_delay_secs: config.minimize_followers_delay_secs ?? 20,
    flow: { ...DEFAULT_ROOM_FLOW_TIMING, ...config.flow,
      key_hold_ms: config.flow.key_hold_ms ?? DEFAULT_ROOM_FLOW_TIMING.key_hold_ms,
      chord_hold_ms: config.flow.chord_hold_ms ?? DEFAULT_ROOM_FLOW_TIMING.chord_hold_ms,
      form_settle_ms: config.flow.form_settle_ms ?? DEFAULT_ROOM_FLOW_TIMING.form_settle_ms,
      physical_ctrl_settle_ms: config.flow.physical_ctrl_settle_ms ?? DEFAULT_ROOM_FLOW_TIMING.physical_ctrl_settle_ms,
      sync_message_timeout_ms: config.flow.sync_message_timeout_ms ?? DEFAULT_ROOM_FLOW_TIMING.sync_message_timeout_ms,
    },
  });
  const ordered = (value: unknown): unknown => Array.isArray(value) ? value.map(ordered)
    : value !== null && typeof value === "object"
      ? Object.fromEntries(Object.entries(value).sort(([a], [b]) => a.localeCompare(b)).map(([key, item]) => [key, ordered(item)]))
      : value;
  return JSON.stringify(ordered(withDefaults(left))) === JSON.stringify(ordered(withDefaults(right)));
}

export function generatedRoomName(config: RoomAutomationConfig): string {
  return `${config.name_prefix}${String(config.next_sequence).padStart(config.sequence_width, "0")}`;
}

export function validateRoomAutomationConfig(
  config: RoomAutomationConfig,
  copy: {
    primaryRequired: string;
    followersRequired: string;
    duplicateParticipants: string;
    shortcutRequired: string;
    shortcutInvalid: string;
    shortcutConflict: string;
    invalidRoomText: string;
    roomTooLong: string;
    invalidSequence: string;
    invalidTiming: string;
    accountUnavailable: string;
  },
  knownAccountIds?: readonly string[],
): RoomAutomationValidation {
  const fieldErrors: RoomAutomationValidation["fieldErrors"] = {};

  // Match the backend compatibility contract: an optional module may always
  // be switched off while retaining an incomplete legacy draft for later.
  if (!config.enabled) return { valid: true, fieldErrors };

  const followers = config.follower_account_ids.map((id) => id.trim()).filter(Boolean);
  const participantKeys = [config.primary_account_id, ...followers].map((id) => id.trim().toLowerCase());

  if (config.collaboration_mode === "follower" && !config.primary_account_id) fieldErrors.primary = copy.primaryRequired;
  if (followers.length === 0 && config.collaboration_mode !== "follower" &&
    (config.collaboration_mode !== "uber_diablo" || !config.primary_account_id.trim())) fieldErrors.followers = copy.followersRequired;
  if (knownAccountIds) {
    const known = new Set(knownAccountIds.map((id) => id.toLowerCase()));
    if (config.primary_account_id && !known.has(config.primary_account_id.toLowerCase())) {
      fieldErrors.primary = copy.accountUnavailable;
    }
    if (followers.some((id) => !known.has(id.toLowerCase()))) {
      fieldErrors.followers = copy.accountUnavailable;
    }
  }
  if (new Set(participantKeys.filter(Boolean)).size !== participantKeys.filter(Boolean).length) {
    fieldErrors.followers = copy.duplicateParticipants;
  }
  const primaryShortcut = canonicalizeRoomAutomationShortcut(config.shortcut);
  const followerShortcut = canonicalizeRoomAutomationShortcut(config.join_shortcut);
  if (!config.shortcut.trim() || !config.join_shortcut.trim()) {
    fieldErrors.shortcuts = copy.shortcutRequired;
  } else if (!primaryShortcut || !followerShortcut) {
    fieldErrors.shortcuts = copy.shortcutInvalid;
  } else if (primaryShortcut === followerShortcut) {
    fieldErrors.shortcuts = copy.shortcutConflict;
  }

  const hasRoomControlCharacters = (value: string) => Array.from(value).some((character) => {
    const code = character.codePointAt(0)!;
    return code < 0x20 || (code >= 0x7f && code <= 0x9f) || code === 0x2028 || code === 0x2029;
  });
  if (!config.name_prefix || hasRoomControlCharacters(config.name_prefix)) fieldErrors.prefix = copy.invalidRoomText;
  if (hasRoomControlCharacters(config.password)) fieldErrors.password = copy.invalidRoomText;
  if (generatedRoomName(config).length > 15 || config.password.length > 15) {
    if (generatedRoomName(config).length > 15) fieldErrors.prefix = copy.roomTooLong;
    if (config.password.length > 15) fieldErrors.password = copy.roomTooLong;
  }
  if (!Number.isSafeInteger(config.next_sequence) || config.next_sequence < 0
    || config.next_sequence > 4_294_967_295
    || !Number.isInteger(config.sequence_width) || config.sequence_width < 1 || config.sequence_width > 6) {
    fieldErrors.sequence = copy.invalidSequence;
  }
  const flows = [config.flow];
  const followerJoinInterval = config.follower_join_interval_secs ?? 3;
  const invalidFollowerJoinInterval = (config.follower_join_mode ?? "simultaneous") === "interval"
    && (!Number.isFinite(followerJoinInterval)
      || followerJoinInterval < 0.5 || followerJoinInterval > 60);
  if (!Number.isFinite(config.auto_followers_delay_secs)
    || config.auto_followers_delay_secs < 0.5 || config.auto_followers_delay_secs > 60
    || invalidFollowerJoinInterval
    || flows.some((flow) => {
      const timing = { ...flow,
        key_hold_ms: flow.key_hold_ms ?? DEFAULT_ROOM_FLOW_TIMING.key_hold_ms,
        chord_hold_ms: flow.chord_hold_ms ?? DEFAULT_ROOM_FLOW_TIMING.chord_hold_ms,
        form_settle_ms: flow.form_settle_ms ?? DEFAULT_ROOM_FLOW_TIMING.form_settle_ms,
        physical_ctrl_settle_ms: flow.physical_ctrl_settle_ms ?? DEFAULT_ROOM_FLOW_TIMING.physical_ctrl_settle_ms,
        sync_message_timeout_ms: flow.sync_message_timeout_ms ?? DEFAULT_ROOM_FLOW_TIMING.sync_message_timeout_ms,
      };
      return !Number.isSafeInteger(timing.step_delay_ms)
        || !Number.isSafeInteger(timing.character_delay_ms)
        || !Number.isSafeInteger(timing.key_hold_ms)
        || !Number.isSafeInteger(timing.chord_hold_ms)
        || timing.chord_hold_ms < 0 || timing.chord_hold_ms > 1000
        || !Number.isSafeInteger(timing.form_settle_ms) || timing.form_settle_ms < 0 || timing.form_settle_ms > 2000
        || !Number.isSafeInteger(timing.physical_ctrl_settle_ms) || timing.physical_ctrl_settle_ms < 0 || timing.physical_ctrl_settle_ms > 2000
        || !Number.isSafeInteger(timing.sync_message_timeout_ms) || timing.sync_message_timeout_ms < 250 || timing.sync_message_timeout_ms > 5000
        || timing.key_hold_ms < 10 || timing.key_hold_ms > 250
        || timing.step_delay_ms < 0 || timing.step_delay_ms > 2000
        || timing.character_delay_ms < 0 || timing.character_delay_ms > 250;
    })) {
    fieldErrors.timing = copy.invalidTiming;
  }

  return { valid: Object.keys(fieldErrors).length === 0, fieldErrors };
}
