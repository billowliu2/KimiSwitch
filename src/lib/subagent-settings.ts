import type {
  ExperimentalEnvStatus,
  SecondaryModelConfig,
  SecondaryModelEntry,
} from "../types";

/**
 * Helpers for the `[experimental]` and `[secondary_model]` sections of the
 * Kimi Code config.toml. Both live in `config.raw_other` (the pass-through
 * bucket for unknown top-level TOML sections), so these helpers read/write
 * that JSON object directly.
 */

function asRecord(value: unknown): Record<string, unknown> {
  if (value && typeof value === "object" && !Array.isArray(value)) {
    return value as Record<string, unknown>;
  }
  return {};
}

function isTruthyEnv(value: string | undefined): boolean {
  if (!value) return false;
  return ["1", "true", "yes", "on"].includes(value.trim().toLowerCase());
}

// ---------------------------------------------------------------------------
// [experimental] — experimental feature flags (kimi-code 2.9.0)
// ---------------------------------------------------------------------------

/** Profiles kimi-code 2.9.0 buckets `[experimental]` into (`flagRegistry.ts`). */
export const EXPERIMENTAL_PROFILES = ["cli", "desktop"] as const;
export type ExperimentalProfile = (typeof EXPERIMENTAL_PROFILES)[number];

/** Turns on every beta-stage flag (`flag.ts` BETA_MASTER_CONFIG_KEY). */
export const BETA_MASTER_KEY = "beta";

/** Legacy flat keys that only ever applied to the CLI profile (`flag.ts`). */
export const LEGACY_CLI_ONLY_KEYS: ReadonlySet<string> = new Set(["notify_user"]);

const PROFILE_SET: ReadonlySet<string> = new Set(EXPERIMENTAL_PROFILES);

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export interface ExperimentalFlagDef {
  /** Flag id as stored in `[experimental.cli]` (e.g. "wait_for"). */
  id: string;
  /** Single-feature env var that can force the flag (locks the UI toggle). */
  envVar: string;
  /** kimi-code 2.9.0 stage for the `tui` surface. */
  stage: "experimental" | "beta";
  /** When a change takes effect upstream. */
  effectTiming: "immediate" | "next-session" | "restart";
}

/**
 * Flags registered upstream with a `tui` stage — the only ones this app edits.
 * Mirrors the per-feature flag definitions under
 * packages/agent-core-v2/src at kimi-code 2.11.0; keep the env-var list in sync
 * with `EXPERIMENTAL_FLAG_ENV_VARS` in src-tauri/src/commands.rs.
 */
export const EXPERIMENTAL_FLAGS: ExperimentalFlagDef[] = [
  {
    id: "notify_user",
    envVar: "KIMI_CODE_EXPERIMENTAL_NOTIFY_USER",
    stage: "experimental",
    effectTiming: "next-session",
  },
  {
    id: "tower",
    envVar: "KIMI_CODE_EXPERIMENTAL_TOWER",
    stage: "experimental",
    effectTiming: "restart",
  },
  {
    id: "auto_review",
    envVar: "KIMI_CODE_EXPERIMENTAL_AUTO_REVIEW",
    stage: "experimental",
    effectTiming: "next-session",
  },
  {
    id: "prompt_prediction",
    envVar: "KIMI_CODE_EXPERIMENTAL_PROMPT_PREDICTION",
    stage: "beta",
    effectTiming: "immediate",
  },
  {
    id: "tui_dom",
    envVar: "KIMI_CODE_EXPERIMENTAL_TUI_DOM",
    stage: "beta",
    effectTiming: "restart",
  },
];

/** Registered upstream without a `tui` stage: preserved, never edited here. */
export const DESKTOP_ONLY_EXPERIMENTAL_FLAGS = [
  "session_mentions",
  "sidebar_multi_tab",
  "context_inspector",
  "ui_plugins",
] as const;

export const EXPERIMENTAL_MASTER_ENV = "KIMI_CODE_EXPERIMENTAL_FLAG";

/** Whether the master env var is set to a truthy value. Since kimi-code
 *  2.9.0 it only applies to the beta tier: it turns the beta master switch
 *  on, which forces every beta-stage flag on. Experimental-stage flags are
 *  unaffected. It locks no UI toggle by itself; only a flag's own
 *  single-feature env var does. */
export function isMasterEnvOn(env: ExperimentalEnvStatus | null): boolean {
  return isTruthyEnv(env?.[EXPERIMENTAL_MASTER_ENV]);
}

/** Beta master switch: master env var (beta tier only) or `[experimental.cli] beta`. */
export function isBetaMasterOn(
  rawOther: unknown,
  env: ExperimentalEnvStatus | null
): boolean {
  return isTruthyEnv(env?.[EXPERIMENTAL_MASTER_ENV]) || getBetaMaster(rawOther) === true;
}

export interface ExperimentalFlagState {
  on: boolean;
  locked: boolean;
  source: "env" | "beta" | "config" | "default";
}

/** Mirror of kimi-code 2.9.0 `flagService.evaluate()` for the `tui` surface. */
export function resolveExperimentalFlag(
  rawOther: unknown,
  env: ExperimentalEnvStatus | null,
  flag: ExperimentalFlagDef
): ExperimentalFlagState {
  if (isFlagLockedByEnv(env, flag)) {
    return { on: forcedEnvValue(env, flag), locked: true, source: "env" };
  }
  if (flag.stage === "beta" && isBetaMasterOn(rawOther, env)) {
    return { on: true, locked: true, source: "beta" };
  }
  const flags = getExperimentalFlags(rawOther);
  if (Object.hasOwn(flags, flag.id)) {
    return { on: flags[flag.id] === true, locked: false, source: "config" };
  }
  return { on: false, locked: false, source: "default" };
}

/** Whether a flag's value is overridden by its env var (set & non-empty),
 *  locking the config toggle. Kimi Code lets the env var force the flag on
 *  *or* off, so a set env var locks regardless of its truthiness. */
export function isFlagLockedByEnv(
  env: ExperimentalEnvStatus | null,
  flag: ExperimentalFlagDef
): boolean {
  return env !== null && flag.envVar in env;
}

/** The value a locked flag is forced to by its env var. */
export function forcedEnvValue(
  env: ExperimentalEnvStatus | null,
  flag: ExperimentalFlagDef
): boolean {
  return isTruthyEnv(env?.[flag.envVar]);
}

/**
 * Mirror of kimi-code 2.9.0 `experimentalFromToml`: profile buckets are kept
 * as-is, legacy flat booleans are folded into the buckets (`notify_user` →
 * cli only), non-boolean keys survive verbatim. A scalar bucket (`cli = false`)
 * is preserved here and repaired by `withCliBucket`; it is never reported as a
 * flag.
 */
export function normalizeExperimentalSection(
  section: unknown
): Record<string, unknown> {
  if (!isPlainObject(section)) return {};
  const out: Record<string, unknown> = {};
  for (const profile of EXPERIMENTAL_PROFILES) {
    const raw = section[profile];
    if (raw === undefined) continue;
    out[profile] = isPlainObject(raw) ? { ...raw } : raw;
  }
  for (const [key, value] of Object.entries(section)) {
    if (PROFILE_SET.has(key)) continue;
    if (typeof value !== "boolean") {
      out[key] = value;
      continue;
    }
    const targets: readonly ExperimentalProfile[] = LEGACY_CLI_ONLY_KEYS.has(key)
      ? ["cli"]
      : EXPERIMENTAL_PROFILES;
    for (const profile of targets) {
      const existing = out[profile];
      if (existing === undefined) {
        out[profile] = { [key]: value };
      } else if (isPlainObject(existing) && !Object.hasOwn(existing, key)) {
        existing[key] = value;
      }
    }
  }
  return out;
}

function booleanEntries(value: unknown): Record<string, boolean> {
  const out: Record<string, boolean> = {};
  if (!isPlainObject(value)) return out;
  for (const [key, entry] of Object.entries(value)) {
    if (typeof entry === "boolean") out[key] = entry;
  }
  return out;
}

/** Effective CLI flag values (`[experimental.cli]`, legacy flat folded in). */
export function getExperimentalFlags(rawOther: unknown): Record<string, boolean> {
  const section = normalizeExperimentalSection(asRecord(rawOther)["experimental"]);
  return booleanEntries(section["cli"]);
}

/** `[experimental.desktop]` as written on disk — read-only in this app. */
export function getExperimentalDesktopBucket(
  rawOther: unknown
): Record<string, boolean> {
  const section = normalizeExperimentalSection(asRecord(rawOther)["experimental"]);
  return booleanEntries(section["desktop"]);
}

export function isExperimentalFlagSet(rawOther: unknown, id: string): boolean {
  return Object.hasOwn(getExperimentalFlags(rawOther), id);
}

/** `beta` master switch inside `[experimental.cli]`; undefined when unset. */
export function getBetaMaster(rawOther: unknown): boolean | undefined {
  const flags = getExperimentalFlags(rawOther);
  return Object.hasOwn(flags, BETA_MASTER_KEY) ? flags[BETA_MASTER_KEY] : undefined;
}

function withCliBucket(
  rawOther: unknown,
  mutate: (cli: Record<string, unknown>) => void
): unknown {
  const root = { ...asRecord(rawOther) };
  const next: Record<string, unknown> = {
    ...normalizeExperimentalSection(root["experimental"]),
  };
  // A scalar bucket makes the whole section invalid upstream — repair it.
  for (const profile of EXPERIMENTAL_PROFILES) {
    const bucket = next[profile];
    if (bucket !== undefined && !isPlainObject(bucket)) next[profile] = {};
  }
  const cli = { ...(next["cli"] as Record<string, unknown> | undefined) };
  mutate(cli);
  next["cli"] = cli;
  for (const profile of EXPERIMENTAL_PROFILES) {
    const bucket = next[profile];
    if (isPlainObject(bucket) && Object.keys(bucket).length === 0) {
      delete next[profile];
    }
  }
  if (Object.keys(next).length === 0) {
    delete root["experimental"];
  } else {
    root["experimental"] = next;
  }
  return root;
}

/**
 * Set one flag in `[experimental.cli]`. 2.9.0 has no default-on flag and the
 * master env no longer force-ons experimental-tier flags, so "off" is always
 * expressed by deleting the key (no `explicitFalse` escape hatch any more).
 */
export function setExperimentalFlag(
  rawOther: unknown,
  id: string,
  enabled: boolean
): unknown {
  return withCliBucket(rawOther, (cli) => {
    if (enabled) cli[id] = true;
    else delete cli[id];
  });
}

export function setBetaMaster(
  rawOther: unknown,
  enabled: boolean | undefined
): unknown {
  return withCliBucket(rawOther, (cli) => {
    if (enabled === undefined) delete cli[BETA_MASTER_KEY];
    else cli[BETA_MASTER_KEY] = enabled;
  });
}

// ---------------------------------------------------------------------------
// [secondary_model] — subagent model pool
// ---------------------------------------------------------------------------

export type { SecondaryModelEntry } from "../types";

/** Parsed candidate pool. Legacy default keys are exposed only to migrate the
 * simple picker; writers always emit the 2.11.0 shape. */
export interface SubagentModelPool {
  defaultModel?: string;
  model?: string;
  models: Record<string, SecondaryModelEntry>;
  followMain?: boolean;
  providers?: string[];
  rule?: string;
}

const SUBAGENT_FAVORITES_KEY = "kimi-switch-subagent-favorites-v1";

export function parseSubagentFavorites(raw: string | null): SubagentModelPool | undefined {
  if (!raw) return undefined;
  try {
    const value: unknown = JSON.parse(raw);
    if (!isPlainObject(value)) return undefined;
    const models: Record<string, SecondaryModelEntry> = {};
    for (const [alias, entry] of Object.entries(asRecord(value.models))) {
      const parsed = readSecondaryModelEntry(entry);
      if (parsed !== undefined) models[alias] = parsed;
    }
    const out: SubagentModelPool = { models };
    if (typeof value.defaultModel === "string" && value.defaultModel)
      out.defaultModel = value.defaultModel;
    if (typeof value.model === "string" && value.model) out.model = value.model;
    if (value.followMain === true) out.followMain = true;
    if (Array.isArray(value.providers)) {
      const providers = [...new Set(value.providers.filter(
        (p): p is string => typeof p === "string" && p.trim().length > 0
      ))];
      if (providers.length > 0) out.providers = providers;
    }
    if (typeof value.rule === "string") out.rule = value.rule;
    if (Object.keys(models).length === 0 && !out.defaultModel && !out.model) {
      return undefined;
    }
    return out;
  } catch {
    return undefined;
  }
}

export function mergeSubagentFavorites(
  stored: SubagentModelPool | undefined,
  current: SubagentModelPool | undefined
): SubagentModelPool | undefined {
  if (!stored) return current;
  if (!current) return stored;
  return {
    defaultModel: current.defaultModel ?? stored.defaultModel,
    model: current.model ?? stored.model,
    models: { ...stored.models, ...current.models },
    followMain: current.followMain ?? stored.followMain,
    providers: current.providers ?? stored.providers,
    rule: current.rule ?? stored.rule,
  };
}

export function loadSubagentFavorites(): SubagentModelPool | undefined {
  try {
    return parseSubagentFavorites(localStorage.getItem(SUBAGENT_FAVORITES_KEY));
  } catch {
    return undefined;
  }
}

export function saveSubagentFavorites(pool: SubagentModelPool): void {
  try {
    localStorage.setItem(SUBAGENT_FAVORITES_KEY, JSON.stringify(pool));
  } catch {
    // Config writes still work when browser storage is unavailable.
  }
}

/** Keys removed upstream. Every writer drops them and the pre-2.11 default
 * aliases, while preserving unrelated fields and the new pool settings. */
const DEPRECATED_SECONDARY_MODEL_KEYS: ReadonlySet<string> = new Set([
  "default_model",
  "model",
  "default_effort",
  "force",
  "max_context_size",
  "max_input_size",
  "max_output_size",
  "capabilities",
  "display_name",
  "reasoning_key",
  "adaptive_thinking",
  "support_efforts",
  "off_effort",
]);

const DEPRECATED_SECONDARY_MODEL_ORDER: readonly string[] = [
  "force",
  "max_context_size",
  "max_input_size",
  "max_output_size",
  "capabilities",
  "display_name",
  "reasoning_key",
  "adaptive_thinking",
  "support_efforts",
  "off_effort",
  "default_effort",
];

function carrySecondaryModelSection(
  section: Record<string, unknown>
): Record<string, unknown> {
  const next: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(section)) {
    if (DEPRECATED_SECONDARY_MODEL_KEYS.has(k)) continue;
    next[k] = v;
  }
  return next;
}

/** Deprecated keys reported before a write removes them. Legacy default
 * aliases are migrated silently; these fields have no current meaning. */
export function getDeprecatedSecondaryModelKeys(rawOther: unknown): string[] {
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  return DEPRECATED_SECONDARY_MODEL_ORDER.filter((key) => key in section);
}

function readSecondaryModelEntry(value: unknown): SecondaryModelEntry | undefined {
  if (typeof value === "string") return value;
  if (!isPlainObject(value)) return undefined;
  const out: { description?: string; effort?: string } = {};
  if (typeof value.description === "string") out.description = value.description;
  if (typeof value.effort === "string") out.effort = value.effort;
  return Object.keys(out).length > 0 ? out : "";
}

/** Read `[secondary_model]` from raw_other; `{}` when absent. */
export function getSecondaryModel(rawOther: unknown): SecondaryModelConfig {
  const cfg = asRecord(asRecord(rawOther)["secondary_model"]);
  const out: SecondaryModelConfig = {};
  if (typeof cfg.default_model === "string" && cfg.default_model !== "")
    out.default_model = cfg.default_model;
  if (typeof cfg.model === "string" && cfg.model !== "") out.model = cfg.model;
  if (typeof cfg.default_effort === "string" && cfg.default_effort !== "")
    out.default_effort = cfg.default_effort;
  const models: Record<string, SecondaryModelEntry> = {};
  for (const [alias, value] of Object.entries(asRecord(cfg.models))) {
    const entry = readSecondaryModelEntry(value);
    if (entry !== undefined) models[alias] = entry;
  }
  if (Object.keys(models).length > 0) out.models = models;
  if (cfg.follow_main === true) out.follow_main = true;
  if (Array.isArray(cfg.providers)) {
    const providers = [...new Set(cfg.providers.filter(
      (p): p is string => typeof p === "string" && p.trim().length > 0
    ))];
    if (providers.length > 0) out.providers = providers;
  }
  if (typeof cfg.rule === "string") out.rule = cfg.rule;
  return out;
}

/** Read the 2.11.0 candidate pool, retaining legacy defaults only when the
 * upstream legacy form is present (`models` and `providers` both absent). */
export function getSubagentModelPool(
  rawOther: unknown
): SubagentModelPool | undefined {
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  const cfg = getSecondaryModel(rawOther);
  const models = cfg.models ?? {};
  const out: SubagentModelPool = { models };
  if (cfg.follow_main === true) out.followMain = true;
  if (cfg.providers) out.providers = [...cfg.providers];
  if (cfg.rule !== undefined) out.rule = cfg.rule;
  if (section.models === undefined && section.providers === undefined) {
    if (cfg.default_model) out.defaultModel = cfg.default_model;
    if (cfg.model) out.model = cfg.model;
  }
  const hasLegacyDefault = out.defaultModel !== undefined || out.model !== undefined;
  if (Object.keys(models).length === 0 && !out.providers && !hasLegacyDefault) {
    return undefined;
  }
  return out;
}

function materializeSecondaryModels(rawOther: unknown): Record<string, SecondaryModelEntry> {
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  const cfg = getSecondaryModel(rawOther);
  const models = { ...(cfg.models ?? {}) };
  if (section.models === undefined && section.providers === undefined) {
    const legacy = cfg.default_model ?? cfg.model;
    if (legacy && !(legacy in models)) models[legacy] = "";
  }
  return models;
}

function withEntryDescription(
  entry: SecondaryModelEntry | undefined,
  description: string
): SecondaryModelEntry {
  if (entry !== undefined && typeof entry !== "string" && entry.effort) {
    return { ...entry, description };
  }
  return description;
}

function withEntryEffort(
  entry: SecondaryModelEntry | undefined,
  effort: string
): SecondaryModelEntry {
  const description = typeof entry === "string" ? entry : entry?.description ?? "";
  return effort ? { description, effort } : description;
}

/** Pin every subagent to one candidate, mirroring `/secondary-model` in
 * 2.11.0: other candidates, providers and follow_main are removed, while the
 * selected entry's description/effort and the overall rule are retained. */
export function setSecondaryModelOnly(
  rawOther: unknown,
  alias: string
): unknown {
  const root = { ...asRecord(rawOther) };
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  const next = carrySecondaryModelSection(section);
  delete next.providers;
  delete next.follow_main;
  next.models = { [alias]: materializeSecondaryModels(rawOther)[alias] ?? "" };
  root.secondary_model = next;
  return root;
}

/** Rebuild the candidate pool using only the 2.11.0 fields. */
export function setSubagentModelPool(
  rawOther: unknown,
  pool: SubagentModelPool
): unknown {
  const root = { ...asRecord(rawOther) };
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  const next = carrySecondaryModelSection(section);
  const models = { ...pool.models };
  const legacy = pool.defaultModel ?? pool.model;
  if (legacy && Object.keys(models).length === 0) models[legacy] = "";
  if (Object.keys(models).length > 0) next.models = models;
  else delete next.models;
  if (pool.followMain === true) next.follow_main = true;
  else delete next.follow_main;
  if (pool.providers && pool.providers.length > 0) {
    next.providers = [...new Set(pool.providers)];
  } else {
    delete next.providers;
  }
  if (pool.rule && pool.rule.trim()) next.rule = pool.rule;
  else delete next.rule;
  if (Object.keys(next).length > 0) root.secondary_model = next;
  else delete root.secondary_model;
  return root;
}

/** Add or update a candidate description without dropping its effort. */
export function upsertSubagentPoolEntry(
  rawOther: unknown,
  alias: string,
  description: string
): unknown {
  const root = { ...asRecord(rawOther) };
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  const next = carrySecondaryModelSection(section);
  const models = materializeSecondaryModels(rawOther);
  models[alias] = withEntryDescription(models[alias], description);
  next.models = models;
  root.secondary_model = next;
  return root;
}

/** Remove a candidate. Provider groups, follow_main and the selection rule
 * remain configured; no legacy default is synthesized. */
export function removeSubagentPoolEntry(
  rawOther: unknown,
  alias: string
): unknown {
  const root = { ...asRecord(rawOther) };
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  const next = carrySecondaryModelSection(section);
  const models = materializeSecondaryModels(rawOther);
  delete models[alias];
  if (Object.keys(models).length > 0) next.models = models;
  else delete next.models;
  if (Object.keys(next).length > 0) root.secondary_model = next;
  else delete root.secondary_model;
  return root;
}

/** Pin the pool to one alias (the 2.11.0 replacement for a default key). */
export function setSubagentDefault(
  rawOther: unknown,
  alias: string
): unknown {
  return setSecondaryModelOnly(rawOther, alias);
}

export function setSubagentFollowMain(rawOther: unknown, enabled: boolean): unknown {
  const root = { ...asRecord(rawOther) };
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  const next = carrySecondaryModelSection(section);
  const models = materializeSecondaryModels(rawOther);
  if (Object.keys(models).length > 0) next.models = models;
  if (enabled) next.follow_main = true;
  else delete next.follow_main;
  if (Object.keys(next).length > 0) root.secondary_model = next;
  else delete root.secondary_model;
  return root;
}

export function setSubagentProviders(rawOther: unknown, providers: string[]): unknown {
  const root = { ...asRecord(rawOther) };
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  const next = carrySecondaryModelSection(section);
  const models = materializeSecondaryModels(rawOther);
  if (Object.keys(models).length > 0) next.models = models;
  const unique = [...new Set(providers.filter((p) => p.trim().length > 0))];
  if (unique.length > 0) next.providers = unique;
  else delete next.providers;
  if (Object.keys(next).length > 0) root.secondary_model = next;
  else delete root.secondary_model;
  return root;
}

export function setSubagentRule(rawOther: unknown, rule: string): unknown {
  const root = { ...asRecord(rawOther) };
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  const next = carrySecondaryModelSection(section);
  const models = materializeSecondaryModels(rawOther);
  if (Object.keys(models).length > 0) next.models = models;
  if (rule.trim()) next.rule = rule;
  else delete next.rule;
  if (Object.keys(next).length > 0) root.secondary_model = next;
  else delete root.secondary_model;
  return root;
}

export function setSubagentPoolEntryEffort(
  rawOther: unknown,
  alias: string,
  effort: string
): unknown {
  const root = { ...asRecord(rawOther) };
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  const next = carrySecondaryModelSection(section);
  const models = materializeSecondaryModels(rawOther);
  models[alias] = withEntryEffort(models[alias], effort);
  next.models = models;
  root.secondary_model = next;
  return root;
}
/** 2.11.0 reserves `inherit` for `follow_main`; unresolved aliases are allowed
 * to remain in the file and are reported by the CLI only when spawned. */
export type ValidationErrorKey = "inheritReserved";

export interface PoolValidationError {
  key: ValidationErrorKey;
  params?: Record<string, string>;
}

export function validateSubagentPool(
  pool: SubagentModelPool,
  _availableAliases: string[]
): PoolValidationError[] {
  if (Object.hasOwn(pool.models, "inherit") || pool.defaultModel === "inherit" || pool.model === "inherit") {
    return [{ key: "inheritReserved", params: { alias: "inherit" } }];
  }
  return [];
}

/** Remove `[secondary_model]` entirely (the "not configured" option). */
export function clearSecondaryModel(rawOther: unknown): unknown {
  const root = { ...asRecord(rawOther) };
  delete root.secondary_model;
  return root;
}
