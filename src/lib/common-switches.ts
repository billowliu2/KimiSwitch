/**
 * "Common switches" card (kimi-code 2.9.0). Every value lives in
 * `config.raw_other` — top-level scalars or small sections nothing else in
 * this app models — so getters read that JSON object and setters return a new
 * object. A value equal to its upstream default is removed so the config keeps
 * tracking the default instead of pinning a copy of it; keys a setter does not
 * own are carried over verbatim.
 */

export const PERMISSION_MODES = ["manual", "auto", "yolo"] as const;
export type PermissionMode = (typeof PERMISSION_MODES)[number];
export const DEFAULT_PERMISSION_MODE: PermissionMode = "manual";

export const TOKEN_COUNTING_STRATEGIES = [
  "measured+estimated",
  "measured",
  "estimated",
] as const;
export type TokenCountingStrategy = (typeof TOKEN_COUNTING_STRATEGIES)[number];
export const DEFAULT_TOKEN_COUNTING_STRATEGY: TokenCountingStrategy =
  "measured+estimated";

/** Top-level boolean switches with their kimi-code 2.11.0 defaults. */
export const TOP_LEVEL_SWITCHES = {
  telemetry: { defaultValue: true },
  default_plan_mode: { defaultValue: false },
  merge_all_available_skills: { defaultValue: true },
  builtin_product_skills: { defaultValue: true },
  cloud_instructions: { defaultValue: true },
} as const;
export type TopLevelSwitchKey = keyof typeof TOP_LEVEL_SWITCHES;

function asRecord(value: unknown): Record<string, unknown> {
  if (value && typeof value === "object" && !Array.isArray(value)) {
    return value as Record<string, unknown>;
  }
  return {};
}

/** Effective value: an explicit boolean wins, anything else is the default. */
export function getTopLevelSwitch(rawOther: unknown, key: TopLevelSwitchKey): boolean {
  const raw = asRecord(rawOther)[key];
  return typeof raw === "boolean" ? raw : TOP_LEVEL_SWITCHES[key].defaultValue;
}

/** Whether the config carries an explicit boolean for the key. */
export function isTopLevelSwitchSet(rawOther: unknown, key: TopLevelSwitchKey): boolean {
  return typeof asRecord(rawOther)[key] === "boolean";
}

/** The default removes the key; anything else is written. */
export function setTopLevelSwitch(
  rawOther: unknown,
  key: TopLevelSwitchKey,
  value: boolean
): unknown {
  const root = { ...asRecord(rawOther) };
  if (value === TOP_LEVEL_SWITCHES[key].defaultValue) {
    delete root[key];
  } else {
    root[key] = value;
  }
  return root;
}

function isPermissionMode(value: unknown): value is PermissionMode {
  return (PERMISSION_MODES as readonly string[]).includes(value as string);
}

/** `default_permission_mode`: an absent or unknown value shows the default. */
export function getPermissionMode(rawOther: unknown): PermissionMode {
  const raw = asRecord(rawOther).default_permission_mode;
  return isPermissionMode(raw) ? raw : DEFAULT_PERMISSION_MODE;
}

export function isPermissionModeSet(rawOther: unknown): boolean {
  return typeof asRecord(rawOther).default_permission_mode === "string";
}

export function setPermissionMode(rawOther: unknown, mode: PermissionMode): unknown {
  const root = { ...asRecord(rawOther) };
  if (mode === DEFAULT_PERMISSION_MODE) {
    delete root.default_permission_mode;
  } else {
    root.default_permission_mode = mode;
  }
  return root;
}

/** `[mcp] default_deferred` (kimi-code 2.2.0+): upstream default true. */
export function getMcpDefaultDeferred(rawOther: unknown): boolean {
  const raw = asRecord(asRecord(rawOther).mcp).default_deferred;
  return typeof raw === "boolean" ? raw : true;
}

/** Whether the config carries an explicit boolean for `default_deferred`. */
export function isMcpDefaultDeferredSet(rawOther: unknown): boolean {
  return typeof asRecord(asRecord(rawOther).mcp).default_deferred === "boolean";
}

export function setMcpDefaultDeferred(rawOther: unknown, value: boolean): unknown {
  const root = { ...asRecord(rawOther) };
  const mcp = { ...asRecord(root.mcp) };
  if (value) {
    delete mcp.default_deferred;
  } else {
    mcp.default_deferred = false;
  }
  if (Object.keys(mcp).length > 0) {
    root.mcp = mcp;
  } else {
    delete root.mcp;
  }
  return root;
}

function isTokenCountingStrategy(value: unknown): value is TokenCountingStrategy {
  return (TOKEN_COUNTING_STRATEGIES as readonly string[]).includes(value as string);
}

export function getTokenCountingStrategy(rawOther: unknown): TokenCountingStrategy {
  const raw = asRecord(asRecord(rawOther).token_counting).strategy;
  return isTokenCountingStrategy(raw) ? raw : DEFAULT_TOKEN_COUNTING_STRATEGY;
}

export function isTokenCountingStrategySet(rawOther: unknown): boolean {
  return typeof asRecord(asRecord(rawOther).token_counting).strategy === "string";
}

export function setTokenCountingStrategy(
  rawOther: unknown,
  strategy: TokenCountingStrategy
): unknown {
  const root = { ...asRecord(rawOther) };
  const section = { ...asRecord(root.token_counting) };
  if (strategy === DEFAULT_TOKEN_COUNTING_STRATEGY) {
    delete section.strategy;
  } else {
    section.strategy = strategy;
  }
  if (Object.keys(section).length > 0) {
    root.token_counting = section;
  } else {
    delete root.token_counting;
  }
  return root;
}
