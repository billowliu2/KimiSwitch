import type { ExperimentalEnvStatus, SecondaryModelConfig } from "../types";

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
 * packages/agent-core-v2/src at kimi-code 2.10.1; keep the env-var list in sync
 * with `EXPERIMENTAL_FLAG_ENV_VARS` in src-tauri/src/commands.rs.
 */
export const EXPERIMENTAL_FLAGS: ExperimentalFlagDef[] = [
  {
    id: "wait_for",
    envVar: "KIMI_CODE_EXPERIMENTAL_WAIT_FOR",
    stage: "experimental",
    effectTiming: "immediate",
  },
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
    id: "read_media_merged",
    envVar: "KIMI_CODE_EXPERIMENTAL_READ_MEDIA_MERGED",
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

/**
 * Parsed subagent model pool (`[secondary_model]` v2 keys). The currently
 * effective default is `defaultModel ?? model` (v2 pool key first, legacy v1
 * recipe key as fallback).
 *
 * kimi-code 2.5.0 (#4418) changed what the pool *means*: subagents run only on
 * listed entries, `primary` is no longer an implicit choice (it is reserved for
 * Tower spawn), and a single-entry pool (or a lone `default_model`) pins every
 * spawn without offering a `model` parameter at all. `force` is gone: a lone
 * `default_model` already pins every subagent.
 */
export interface SubagentModelPool {
  /** v2 pool default (`default_model`). */
  defaultModel?: string;
  /** Legacy v1 recipe key (`model`), kept in sync with `defaultModel`. */
  model?: string;
  /** `[models]` table (alias → description); non-string values dropped. */
  models: Record<string, string>;
}

/**
 * Keys the kimi-code 2.5.0 engine no longer reads anywhere in
 * `[secondary_model]` (#4418): `force`, plus the model-tuning overrides that
 * never took effect in the v2 engine — subagents bind the `[models]` entry as
 * configured, so tuning belongs on `[models.<alias>]`.
 *
 * Every write path drops these instead of carrying them forward, so a save
 * migrates the section and the CLI stops warning about them. Reads report them
 * separately (see `getDeprecatedSecondaryModelKeys`) so the UI can explain the
 * cleanup before it happens rather than silently editing the user's file.
 * `default_effort` is deliberately absent: it is still valid.
 */
const DEPRECATED_SECONDARY_MODEL_KEYS: ReadonlySet<string> = new Set([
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

/** Upstream's own ordering, so the UI lists keys the way the CLI's warning
 *  does (`force` first, then the tuning keys). */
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
];

/** Copy a `[secondary_model]` section, dropping the keys 2.5.0 removed.
 *  Every writer funnels through this so the cleanup cannot be forgotten. */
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

/**
 * Keys present in `[secondary_model]` that kimi-code 2.5.0 ignores, in the
 * order the CLI's warning lists them. Empty when the section is absent or
 * carries nothing deprecated.
 */
export function getDeprecatedSecondaryModelKeys(rawOther: unknown): string[] {
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  return DEPRECATED_SECONDARY_MODEL_ORDER.filter((key) => key in section);
}

/** Read `[secondary_model]` from raw_other; `{}` when absent. */
export function getSecondaryModel(rawOther: unknown): SecondaryModelConfig {
  const section = asRecord(rawOther)["secondary_model"];
  const cfg = asRecord(section);
  const out: SecondaryModelConfig = {};
  if (typeof cfg.default_model === "string" && cfg.default_model !== "")
    out.default_model = cfg.default_model;
  if (typeof cfg.model === "string" && cfg.model !== "") out.model = cfg.model;
  const models = asRecord(cfg.models);
  const pool: Record<string, string> = {};
  for (const [k, v] of Object.entries(models)) {
    if (typeof v === "string") pool[k] = v;
  }
  if (Object.keys(pool).length > 0) out.models = pool;
  if (typeof cfg.default_effort === "string" && cfg.default_effort !== "")
    out.default_effort = cfg.default_effort;
  return out;
}

/** Read the v2 subagent model pool from raw_other; `undefined` when there is
 *  no `[secondary_model]` section or it is empty. The effective default is
 *  `defaultModel ?? model`. */
export function getSubagentModelPool(
  rawOther: unknown
): SubagentModelPool | undefined {
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  if (Object.keys(section).length === 0) return undefined;
  const models: Record<string, string> = {};
  for (const [k, v] of Object.entries(asRecord(section["models"]))) {
    if (typeof v === "string") models[k] = v;
  }
  const out: SubagentModelPool = { models };
  if (typeof section["default_model"] === "string" && section["default_model"] !== "")
    out.defaultModel = section["default_model"];
  if (typeof section["model"] === "string" && section["model"] !== "")
    out.model = section["model"];
  return out;
}

/**
 * Write `[secondary_model]` picking the given alias as the subagent model.
 *
 * Pool-aware: when a pool exists (`models` table or `default_model` present)
 * the alias becomes the v2 default (added to the `models` table with an empty
 * description when missing) and the legacy `model` key is synced; the rest of
 * the section — unknown fields, `default_effort` — is preserved while the keys
 * 2.5.0 removed are dropped. This keeps usage records keyed on the real model
 * alias instead of the synthesized `__secondary__` derived entry.
 *
 * Without a pool the legacy single-model form is written: only `model`, with
 * every deprecated key dropped so stale patches are cleaned up when the model
 * is re-picked; unknown fields are preserved.
 */
export function setSecondaryModelOnly(
  rawOther: unknown,
  alias: string
): unknown {
  const root = { ...asRecord(rawOther) };
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  const next: Record<string, unknown> = carrySecondaryModelSection(section);
  const hasPool =
    section["models"] !== undefined || section["default_model"] !== undefined;
  if (hasPool) {
    next.default_model = alias;
    next.model = alias;
    const models: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(asRecord(next.models))) models[k] = v;
    if (!(alias in models)) models[alias] = "";
    next.models = models;
  } else {
    next.model = alias;
  }
  root.secondary_model = next;
  return root;
}

/**
 * Rebuild the subagent model pool atomically. `default_model` and `model` are
 * written with the same value — the effective default, `defaultModel ?? model`
 * — plus the `models` table; unknown fields in the section are preserved while
 * the keys 2.5.0 removed are dropped. An empty `models` table is omitted: the
 * engine requires `default_model` to be a key of the table, so an empty table
 * can never be valid, and omitting it keeps the implicit single-entry form.
 */
export function setSubagentModelPool(
  rawOther: unknown,
  pool: SubagentModelPool
): unknown {
  const root = { ...asRecord(rawOther) };
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  const next: Record<string, unknown> = carrySecondaryModelSection(section);
  const effective = pool.defaultModel ?? pool.model;
  if (effective) {
    next.default_model = effective;
    next.model = effective;
  } else {
    delete next.default_model;
    delete next.model;
  }
  if (Object.keys(pool.models).length > 0) {
    next.models = { ...pool.models };
  } else {
    delete next.models;
  }
  root.secondary_model = next;
  return root;
}

/** Add or update one alias in the pool `models` table. When the section is
 *  the implicit single-entry form (a `default_model`/`model` but no table),
 *  the effective default is materialized into the table first — otherwise the
 *  new table would fail the engine rule "default_model must be a pool key".
 *  The rest of the section (unknown fields, `default_effort`) is preserved
 *  while the keys 2.5.0 removed are dropped. */
export function upsertSubagentPoolEntry(
  rawOther: unknown,
  alias: string,
  description: string
): unknown {
  const root = { ...asRecord(rawOther) };
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  const next: Record<string, unknown> = carrySecondaryModelSection(section);
  const models: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(asRecord(next.models))) models[k] = v;
  const effectiveDefault =
    typeof next.default_model === "string" && next.default_model !== ""
      ? next.default_model
      : typeof next.model === "string" && next.model !== ""
        ? next.model
        : undefined;
  if (effectiveDefault !== undefined && !(effectiveDefault in models)) {
    models[effectiveDefault] = "";
  }
  models[alias] = description;
  next.models = models;
  if (effectiveDefault !== undefined) {
    next.default_model = effectiveDefault;
    next.model = effectiveDefault;
  }
  root.secondary_model = next;
  return root;
}

/**
 * Remove one alias from the pool `models` table. If it was the default, the
 * default falls back to the first remaining key (`default_model` and `model`
 * are both synced). Removing the last entry drops the `models` table and
 * leaves `default_model`/`model` in place — the implicit single-entry pool.
 */
export function removeSubagentPoolEntry(
  rawOther: unknown,
  alias: string
): unknown {
  const root = { ...asRecord(rawOther) };
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  const next: Record<string, unknown> = carrySecondaryModelSection(section);
  const models: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(asRecord(next.models))) {
    if (k !== alias) models[k] = v;
  }
  const remaining = Object.keys(models);
  if (remaining.length === 0) {
    delete next.models;
  } else {
    next.models = models;
    if (next.default_model === alias) {
      next.default_model = remaining[0];
      next.model = remaining[0];
    }
  }
  root.secondary_model = next;
  return root;
}

/** Set the pool default alias, syncing `default_model` and `model`; the alias
 *  is added to the `models` table with an empty description when missing. */
export function setSubagentDefault(
  rawOther: unknown,
  alias: string
): unknown {
  const root = { ...asRecord(rawOther) };
  const section = asRecord(asRecord(rawOther)["secondary_model"]);
  const next: Record<string, unknown> = carrySecondaryModelSection(section);
  const models: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(asRecord(next.models))) models[k] = v;
  if (!(alias in models)) models[alias] = "";
  next.models = models;
  next.default_model = alias;
  next.model = alias;
  root.secondary_model = next;
  return root;
}

/** Keys of validation errors, mirroring the kimi-code engine checks. */
export type ValidationErrorKey =
  | "primaryReserved"
  | "defaultRequired"
  | "defaultNotInPool"
  | "aliasNotInModels";

/** A pool validation error; `params` carries the offending alias. */
export interface PoolValidationError {
  key: ValidationErrorKey;
  params?: Record<string, string>;
}

/**
 * Mirror the kimi-code engine validation for the subagent model pool
 * (violations fail the kimi session with CONFIG_INVALID):
 * 1. `"primary"` is reserved and cannot be a pool key;
 * 2. a `models` table requires `default_model`;
 * 3. `default_model` must be a key of the `models` table;
 * 4. every pool key must resolve in the top-level `[models]` registry.
 *
 * The two former `force` rules are gone with the key itself (kimi-code 2.5.0,
 * #4418): a lone `default_model` already pins every subagent, so there is
 * nothing left for `force` to express and a leftover `force` key is ignored by
 * the engine rather than treated as a config error.
 *
 * `availableAliases` is the set of top-level `[models]` aliases. A pool
 * without a `models` table is the implicit single-entry form: only the
 * effective default is checked against the registry.
 */
export function validateSubagentPool(
  pool: SubagentModelPool,
  availableAliases: string[]
): PoolValidationError[] {
  const errors: PoolValidationError[] = [];
  const { defaultModel, model, models } = pool;
  const effectiveDefault = defaultModel ?? model;
  const poolKeys = Object.keys(models);
  const hasPoolTable = poolKeys.length > 0;
  const registry = new Set(availableAliases);

  const aliasError = (alias: string) => {
    if (alias !== "primary" && !registry.has(alias)) {
      errors.push({ key: "aliasNotInModels", params: { alias } });
    }
  };

  // Rule 1: "primary" is reserved as a pool key.
  if (effectiveDefault === "primary") {
    errors.push({ key: "primaryReserved", params: { alias: "primary" } });
  }
  for (const key of poolKeys) {
    if (key === "primary") {
      errors.push({ key: "primaryReserved", params: { alias: key } });
    }
  }

  // Rule 2: a `models` table requires `default_model`.
  if (hasPoolTable && !defaultModel) {
    errors.push({ key: "defaultRequired" });
  }

  // Rule 3: `default_model` must be a key of the `models` table.
  if (hasPoolTable && defaultModel && !(defaultModel in models)) {
    errors.push({ key: "defaultNotInPool", params: { alias: defaultModel } });
  }

  // Rule 4: every pool key must resolve in the `[models]` registry.
  for (const key of poolKeys) aliasError(key);
  if (!hasPoolTable && effectiveDefault) aliasError(effectiveDefault);

  return errors;
}

/** Remove `[secondary_model]` entirely (the "not configured" option). */
export function clearSecondaryModel(rawOther: unknown): unknown {
  const root = { ...asRecord(rawOther) };
  delete root.secondary_model;
  return root;
}
