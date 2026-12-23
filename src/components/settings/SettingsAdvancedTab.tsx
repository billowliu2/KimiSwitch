import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useTranslation } from "../../i18n";
import type { TranslationKey } from "../../i18n/zh";
import type { ExperimentalEnvStatus, Model, SecondaryModelEntry } from "../../types";
import {
  EXPERIMENTAL_FLAGS,
  EXPERIMENTAL_MASTER_ENV,
  clearSecondaryModel,
  getSubagentModelPool,
  isBetaMasterOn,
  isMasterEnvOn,
  getDeprecatedSecondaryModelKeys,
  loadSubagentFavorites,
  mergeSubagentFavorites,
  removeSubagentPoolEntry,
  resolveExperimentalFlag,
  saveSubagentFavorites,
  setBetaMaster,
  setExperimentalFlag,
  setSecondaryModelOnly,
  setSubagentDefault,
  setSubagentFollowMain,
  setSubagentModelPool,
  setSubagentPoolEntryEffort,
  setSubagentProviders,
  setSubagentRule,
  upsertSubagentPoolEntry,
  validateSubagentPool,
  type ExperimentalFlagDef,
  type PoolValidationError,
  type SubagentModelPool,
  type ValidationErrorKey,
} from "../../lib/subagent-settings";
import { Card, Segmented, Toggle } from "../ui/controls";
import { applyModelsDevSnapshot, reloadModelsDev } from "../../lib/models-dev";
import {
  PERMISSION_MODES,
  TOKEN_COUNTING_STRATEGIES,
  getMcpDefaultDeferred,
  getPermissionMode,
  getTokenCountingStrategy,
  getTopLevelSwitch,
  isMcpDefaultDeferredSet,
  isPermissionModeSet,
  isTokenCountingStrategySet,
  isTopLevelSwitchSet,
  setMcpDefaultDeferred,
  setPermissionMode,
  setTokenCountingStrategy,
  setTopLevelSwitch,
  type PermissionMode,
  type TokenCountingStrategy,
} from "../../lib/common-switches";

/** Mirror of models_dev::ModelsDevStatus (camelCase over IPC). */
interface ModelsDevStatus {
  source: "synced" | "builtin";
  lastUpdated: string;
  modelCount: number;
  providerCount: number;
}

interface SettingsAdvancedTabProps {
  /** config.raw_other — hosts the `[experimental]` and `[secondary_model]` sections. */
  rawOther: unknown;
  /** All configured models (alias → entry) for the secondary-model picker. */
  models: Record<string, Model>;
  onChange: (nextRawOther: unknown) => void;
  /**
   * Seed model capabilities/effort from the models.dev snapshot; returns how
   * many models changed. Optional because the standalone subagent settings
   * page reuses this tab without a config-level seed hook (seeding is a no-op
   * there).
   */
  onSeedModelsFromReference?: () => number;
}

// Effort tiers the CLI accepts; the value is forwarded verbatim upstream, and
// per-model support comes from `[models."<alias>"] support_efforts`.
const EFFORTS = ["low", "medium", "high", "xhigh", "max"] as const;
const EFFORT_LABELS: Record<(typeof EFFORTS)[number], TranslationKey> = {
  low: "thinkingLow",
  medium: "thinkingMedium",
  high: "thinkingHigh",
  max: "thinkingMax",
  xhigh: "thinkingXHigh",
};

const FLAG_LABELS: Record<string, { name: TranslationKey; desc: TranslationKey }> = {
  notify_user: { name: "flagNotifyUser", desc: "flagNotifyUserDesc" },
  tower: { name: "flagTower", desc: "flagTowerDesc" },
  auto_review: { name: "flagAutoReview", desc: "flagAutoReviewDesc" },
  prompt_prediction: { name: "flagPromptPrediction", desc: "flagPromptPredictionDesc" },
  tui_dom: { name: "flagTuiDom", desc: "flagTuiDomDesc" },
};

const PERMISSION_MODE_LABELS: Record<PermissionMode, TranslationKey> = {
  manual: "permissionModeManual",
  auto: "permissionModeAuto",
  yolo: "permissionModeYolo",
};
const TOKEN_STRATEGY_LABELS: Record<TokenCountingStrategy, TranslationKey> = {
  "measured+estimated": "tokenStrategyMixed",
  measured: "tokenStrategyMeasured",
  estimated: "tokenStrategyEstimated",
};

/** Validation-error i18n key per engine rule, for the pre-write self-check. */
const POOL_ERROR_KEYS: Record<ValidationErrorKey, TranslationKey> = {
  inheritReserved: "secondaryPoolErrorInheritReserved",
};

/**
 * One row of the subagent model pool: pin-to-one control + alias + editable
 * description and per-entry effort + remove. Text edits commit on blur/Enter.
 */
function PoolEntryRow({
  alias,
  displayName,
  description,
  effort,
  isDefault,
  canRemove,
  onSetDefault,
  onSave,
  onSaveEffort,
  onRemove,
}: {
  alias: string;
  displayName: string | null;
  description: string;
  effort: string;
  isDefault: boolean;
  canRemove: boolean;
  onSetDefault: (alias: string) => void;
  onSave: (alias: string, description: string) => void;
  onSaveEffort: (alias: string, effort: string) => void;
  onRemove: (alias: string) => void;
}) {
  const { t } = useTranslation();
  const [draft, setDraft] = useState(description);

  const commit = () => {
    if (draft === description) return;
    onSave(alias, draft);
  };

  return (
    <div className="flex items-center gap-2 text-sm">
      <input
        type="radio"
        checked={isDefault}
        aria-label={t("secondaryPoolPinModel")}
        onChange={() => onSetDefault(alias)}
        className="shrink-0 accent-blue-600 focus:ring-blue-500"
      />
      <span className="shrink-0 font-medium text-content-primary">{alias}</span>
      {displayName && (
        <span className="shrink-0 text-xs text-content-muted">{displayName}</span>
      )}
      {isDefault && (
        <span className="shrink-0 text-xs text-blue-600 dark:text-blue-400 border border-blue-500/30 rounded px-1">
          {t("secondaryPoolPinned")}
        </span>
      )}
      <input
        type="text"
        value={draft}
        placeholder={t("secondaryPoolDescPlaceholder")}
        onChange={(e) => setDraft(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            (e.currentTarget as HTMLInputElement).blur();
          } else if (e.key === "Escape") {
            setDraft(description);
            (e.currentTarget as HTMLInputElement).blur();
          }
        }}
        className="flex-1 min-w-0 bg-input border border-border rounded px-2 py-1 text-xs focus:ring-2 focus:ring-blue-500 focus:outline-none"
      />
      <select
        aria-label={t("secondaryPoolEffort")}
        value={effort}
        onChange={(e) => onSaveEffort(alias, e.target.value)}
        className="w-28 shrink-0 bg-input border border-border rounded px-2 py-1 text-xs focus:ring-2 focus:ring-blue-500 focus:outline-none"
      >
        <option value="">{t("secondaryPoolEffortDefault")}</option>
        {[...EFFORTS, "off"].map((tier) => (
          <option key={tier} value={tier}>{tier}</option>
        ))}
        {effort && ![...EFFORTS, "off"].includes(effort) && (
          <option value={effort}>{effort}</option>
        )}
      </select>
      {canRemove && (
        <button
          type="button"
          onClick={() => onRemove(alias)}
          className="shrink-0 px-2 py-1 text-xs border border-border rounded hover:bg-hover-2 text-content-muted focus:ring-2 focus:ring-blue-500 focus:outline-none"
        >
          {t("secondaryPoolRemove")}
        </button>
      )}
    </div>
  );
}

/** One toggle row of the common-switches card: title + description + Toggle.
 *  A neutral "default" badge marks a value the config does not pin. */
function CommonSwitchRow({
  title,
  desc,
  checked,
  isDefault,
  onChange,
}: {
  title: string;
  desc: string;
  checked: boolean;
  isDefault: boolean;
  onChange: (checked: boolean) => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex items-center gap-3">
      <div className="flex-1 min-w-0">
        <div className="flex items-center gap-2 text-sm text-content-primary">
          {title}
          {isDefault && (
            <span className="shrink-0 text-xs text-content-muted border border-border rounded px-1">
              {t("commonSwitchDefault")}
            </span>
          )}
        </div>
        <div className="text-xs text-content-muted">{desc}</div>
      </div>
      <Toggle checked={checked} ariaLabel={title} onChange={onChange} />
    </div>
  );
}

export function SettingsAdvancedTab({
  rawOther,
  models,
  onChange,
  onSeedModelsFromReference = () => 0,
}: SettingsAdvancedTabProps) {
  const { t } = useTranslation();
  const [env, setEnv] = useState<ExperimentalEnvStatus | null>(null);
  /** Pre-write validation failures (fallback guard; normal flows stay clear). */
  const [poolErrors, setPoolErrors] = useState<PoolValidationError[]>([]);
  /** Local draft for the "add pool entry" select (reset after each pick). */
  const [addSelection, setAddSelection] = useState("");
  /** WebUI-open button in flight; disables both buttons while non-null. */
  const [webuiBusy, setWebuiBusy] = useState<"embedded" | "browser" | null>(null);
  /** models.dev snapshot provenance (synced copy vs bundled asset). */
  const [modelsDevStatus, setModelsDevStatus] = useState<ModelsDevStatus | null>(null);
  /** Sync/restore button in flight; blocks the card's buttons. */
  const [modelsDevBusy, setModelsDevBusy] = useState(false);
  /** Last sync error (inline) and success flag (auto-cleared on next action). */
  const [syncError, setSyncError] = useState<string | null>(null);
  const [syncOk, setSyncOk] = useState(false);
  /** Models whose capabilities/effort were seeded from the reference data. */
  const [seededCount, setSeededCount] = useState(0);

  useEffect(() => {
    invoke<ExperimentalEnvStatus>("get_experimental_env_status")
      .then(setEnv)
      .catch(() => setEnv({}));
    invoke<ModelsDevStatus>("get_models_dev_status")
      .then(setModelsDevStatus)
      .catch(() => setModelsDevStatus(null));
  }, []);

  const refreshModelsDevStatus = () => {
    invoke<ModelsDevStatus>("get_models_dev_status")
      .then(setModelsDevStatus)
      .catch(() => {});
  };

  const handleModelsDevSync = async () => {
    setModelsDevBusy(true);
    setSyncError(null);
    setSyncOk(false);
    setSeededCount(0);
    try {
      const st = await invoke<ModelsDevStatus>("sync_models_dev");
      setModelsDevStatus(st);
      // Hot-swap the frontend index; the dashboard price index rebuilds on
      // its next query (mtime-triggered on the Rust side).
      const raw = await invoke<string | null>("get_models_dev_snapshot");
      if (raw) applyModelsDevSnapshot(JSON.parse(raw) as Record<string, unknown>);
      setSyncOk(true);
      // The index changed — fill in what the configured models are missing.
      const seeded = onSeedModelsFromReference();
      setSeededCount(seeded);
    } catch (err) {
      setSyncError(err instanceof Error ? err.message : String(err));
    } finally {
      setModelsDevBusy(false);
    }
  };

  const handleModelsDevRestore = async () => {
    if (!confirm(t("modelsDataRestoreConfirm"))) return;
    setModelsDevBusy(true);
    setSyncError(null);
    setSyncOk(false);
    setSeededCount(0);
    try {
      const st = await invoke<ModelsDevStatus>("reset_models_dev");
      setModelsDevStatus(st);
      await reloadModelsDev();
      setSeededCount(onSeedModelsFromReference());
    } catch (err) {
      setSyncError(err instanceof Error ? err.message : String(err));
      refreshModelsDevStatus();
    } finally {
      setModelsDevBusy(false);
    }
  };

  const pool = getSubagentModelPool(rawOther);
  const poolKeys = pool ? Object.keys(pool.models) : [];
  const isPoolView =
    !!pool && (poolKeys.length > 0 || pool.defaultModel !== undefined || !!pool.providers);
  // 2.11.0 has no pool default. A lone legacy alias or a single candidate is
  // shown only to explain which model is pinned.
  const effectiveDefault = pool
    ? pool.defaultModel ?? pool.model ?? (poolKeys.length === 1 ? poolKeys[0] : undefined)
    : undefined;
  const canUpgrade = !!pool && !isPoolView && pool.model !== undefined;
  const deprecatedKeys = getDeprecatedSecondaryModelKeys(rawOther);
  const betaMasterOn = isBetaMasterOn(rawOther, env);

  const aliasList = Object.keys(models).sort();

  const aliasLabel = (alias: string): string =>
    models[alias]?.display_name
      ? `${alias}（${models[alias].display_name}）`
      : alias;
  const entryDescription = (entry: SecondaryModelEntry | undefined): string =>
    typeof entry === "string" ? entry : entry?.description ?? "";
  const entryEffort = (entry: SecondaryModelEntry | undefined): string =>
    typeof entry === "object" && entry !== null ? entry.effort ?? "" : "";

  // Rows of the pool view: every `models` table key plus the effective default
  // when it is not already in the table (the implicit single-entry form).
  const implicitDefault =
    pool && effectiveDefault && !(effectiveDefault in pool.models)
      ? [effectiveDefault]
      : [];
  const poolEntries = [...poolKeys, ...implicitDefault];
  const poolPinsSingleModel =
    !!pool &&
    poolEntries.length === 1 &&
    pool.followMain !== true &&
    (pool.providers?.length ?? 0) === 0;
  const [favorites, setFavorites] = useState<SubagentModelPool | undefined>(() =>
    mergeSubagentFavorites(loadSubagentFavorites(), pool)
  );
  const [manualMode, setManualMode] = useState(() => {
    const stored = loadSubagentFavorites();
    return poolPinsSingleModel && Object.keys(stored?.models ?? {}).length > 1;
  });
  const manualView = manualMode && poolPinsSingleModel && !!favorites;
  const displayedPool = manualView && favorites ? favorites : pool;
  const displayedEntries = manualView && favorites
    ? Object.keys(favorites.models)
    : poolEntries;
  const addableAliases = aliasList.filter((a) => !(a in (displayedPool?.models ?? {})));
  const providerGroups = [...new Set(
    Object.values(models)
      .map((entry) => entry.provider_id || entry.provider)
      .filter((provider) => provider.length > 0)
  )].sort();
  const providerOptions = [...new Set([
    ...providerGroups,
    ...(pool?.providers ?? []),
  ])].sort();

  // Inherited settings shown for the picked model: subagents bind the pointed
  // entry directly (no patch fields), so context size and effort come from the
  // model entry / global [thinking], not from a `[secondary_model]` patch.
  const selectedEntry = effectiveDefault ? models[effectiveDefault] : undefined;
  const inheritedContext = selectedEntry?.max_context_size;
  const modelEffort =
    selectedEntry &&
    typeof (selectedEntry.raw_other as Record<string, unknown> | undefined)
      ?.default_effort === "string"
      ? ((selectedEntry.raw_other as Record<string, unknown>).default_effort as string)
      : undefined;
  const selectedPoolEntry = pool && effectiveDefault ? pool.models[effectiveDefault] : undefined;
  const poolEntryEffort =
    selectedPoolEntry && typeof selectedPoolEntry !== "string"
      ? selectedPoolEntry.effort
      : undefined;
  const inheritedEffort = poolEntryEffort ?? modelEffort;

  const fmtContext = (n: number): string =>
    n >= 1_000_000
      ? `${(n / 1_000_000).toFixed(1)}M`
      : n >= 1000
        ? `${Math.round(n / 1000)}K`
        : String(n);
  const effortLabel = (e: string): string => {
    // Unknown values (hand-written config) are shown verbatim.
    const key = EFFORT_LABELS[e as (typeof EFFORTS)[number]];
    return key ? t(key) : e;
  };

  /**
   * Fallback guard before any pool-related write: validate the *target* state
   * against the engine rules (mirrored by `validateSubagentPool`) and block the
   * write when it would produce an invalid config. Normal UI flows never trip
   * this — it protects against stale/divergent configs.
   */
  const validateWrite = (nextRaw: unknown): boolean => {
    const nextPool = getSubagentModelPool(nextRaw);
    const errors = nextPool ? validateSubagentPool(nextPool, aliasList) : [];
    setPoolErrors(errors);
    return errors.length === 0;
  };

  const persistFavorites = (next: SubagentModelPool) => {
    setFavorites(next);
    saveSubagentFavorites(next);
  };

  const commitPoolWrite = (nextRaw: unknown) => {
    if (!validateWrite(nextRaw)) return;
    onChange(nextRaw);
    const nextPool = getSubagentModelPool(nextRaw);
    if (nextPool) persistFavorites(nextPool);
  };

  const pinFavorite = (alias: string) => {
    const source = favorites ?? pool;
    if (!source) return;
    const nextFavorites = {
      ...source,
      models: { ...source.models, [alias]: source.models[alias] ?? "" },
    };
    const withFavorites = setSubagentModelPool(rawOther, nextFavorites);
    const nextRaw = setSecondaryModelOnly(withFavorites, alias);
    if (!validateWrite(nextRaw)) return;
    persistFavorites(nextFavorites);
    setManualMode(true);
    onChange(nextRaw);
  };

  const handleUpgrade = () => {
    if (!effectiveDefault) return;
    commitPoolWrite(setSubagentDefault(rawOther, effectiveDefault));
  };

  const handleSetDefault = (alias: string) => {
    if (manualView && alias === effectiveDefault) return;
    pinFavorite(alias);
  };

  const handleSaveDescription = (alias: string, description: string) => {
    if (manualView && favorites) {
      const current = favorites.models[alias];
      const entry = current && typeof current === "object" && current.effort
        ? { ...current, description }
        : description;
      const nextFavorites = {
        ...favorites,
        models: { ...favorites.models, [alias]: entry },
      };
      if (alias !== effectiveDefault) {
        persistFavorites(nextFavorites);
        return;
      }
      const withFavorites = setSubagentModelPool(rawOther, nextFavorites);
      const nextRaw = setSecondaryModelOnly(withFavorites, alias);
      if (!validateWrite(nextRaw)) return;
      persistFavorites(nextFavorites);
      onChange(nextRaw);
      return;
    }
    commitPoolWrite(upsertSubagentPoolEntry(rawOther, alias, description));
  };

  const handleSaveEffort = (alias: string, effort: string) => {
    if (manualView && favorites) {
      const current = favorites.models[alias];
      const description = typeof current === "string" ? current : current?.description ?? "";
      const entry: SecondaryModelEntry = effort ? { description, effort } : description;
      const nextFavorites = {
        ...favorites,
        models: { ...favorites.models, [alias]: entry },
      };
      if (alias !== effectiveDefault) {
        persistFavorites(nextFavorites);
        return;
      }
      const withFavorites = setSubagentModelPool(rawOther, nextFavorites);
      const nextRaw = setSecondaryModelOnly(withFavorites, alias);
      if (!validateWrite(nextRaw)) return;
      persistFavorites(nextFavorites);
      onChange(nextRaw);
      return;
    }
    commitPoolWrite(setSubagentPoolEntryEffort(rawOther, alias, effort));
  };

  const handleFollowMain = (enabled: boolean) => {
    commitPoolWrite(setSubagentFollowMain(rawOther, enabled));
  };

  const handleProviderGroup = (provider: string, enabled: boolean) => {
    const current = pool?.providers ?? [];
    const providers = enabled
      ? [...current, provider]
      : current.filter((item) => item !== provider);
    commitPoolWrite(setSubagentProviders(rawOther, providers));
  };

  const handleRule = (rule: string) => {
    if (rule === (pool?.rule ?? "")) return;
    commitPoolWrite(setSubagentRule(rawOther, rule));
  };

  const handleRemoveEntry = (alias: string) => {
    if (manualView && favorites) {
      const nextModels = { ...favorites.models };
      delete nextModels[alias];
      const nextFavorites = { ...favorites, models: nextModels };
      if (alias !== effectiveDefault) {
        persistFavorites(nextFavorites);
        return;
      }
      const nextAlias = Object.keys(nextModels)[0];
      if (nextAlias) {
        const withFavorites = setSubagentModelPool(rawOther, nextFavorites);
        const nextRaw = setSecondaryModelOnly(withFavorites, nextAlias);
        if (!validateWrite(nextRaw)) return;
        persistFavorites(nextFavorites);
        onChange(nextRaw);
      } else {
        persistFavorites(nextFavorites);
        setManualMode(false);
        setPoolErrors([]);
        onChange(clearSecondaryModel(rawOther));
      }
      return;
    }
    commitPoolWrite(removeSubagentPoolEntry(rawOther, alias));
  };

  const handleAddEntry = (alias: string) => {
    if (manualView && favorites) {
      persistFavorites({
        ...favorites,
        models: { ...favorites.models, [alias]: "" },
      });
      return;
    }
    commitPoolWrite(upsertSubagentPoolEntry(rawOther, alias, ""));
  };

  const handleUsePool = () => {
    if (!favorites) return;
    const nextRaw = setSubagentModelPool(rawOther, favorites);
    if (!validateWrite(nextRaw)) return;
    onChange(nextRaw);
    setManualMode(false);
    persistFavorites(favorites);
  };

  const handleClear = () => {
    setPoolErrors([]);
    setManualMode(false);
    onChange(clearSecondaryModel(rawOther));
  };

  const renderFlagRow = (flag: ExperimentalFlagDef) => {
    const labels = FLAG_LABELS[flag.id];
    const state = resolveExperimentalFlag(rawOther, env, flag);
    return (
      <div key={flag.id} className="flex items-center gap-3">
        <div className="flex-1 min-w-0">
          <div className="flex items-center gap-2 text-sm text-content-primary">
            {t(labels.name)}
            {flag.stage === "beta" && (
              <span className="shrink-0 text-xs text-amber-600 dark:text-amber-400 border border-amber-500/30 rounded px-1">
                {t("flagRequiresBeta")}
              </span>
            )}
            {flag.effectTiming === "restart" && (
              <span className="shrink-0 text-xs text-content-muted border border-content-muted/30 rounded px-1">
                {t("flagEffectRestart")}
              </span>
            )}
            {flag.effectTiming === "next-session" && (
              <span className="shrink-0 text-xs text-content-muted border border-content-muted/30 rounded px-1">
                {t("flagEffectNextSession")}
              </span>
            )}
          </div>
          <div className="text-xs text-content-muted">
            {t(labels.desc)}
            <code className="ml-2">{flag.envVar}</code>
          </div>
        </div>
        {state.locked && (
          <span className="text-xs text-content-muted shrink-0">
            🔒 {state.source === "beta" ? t("lockedByBetaMaster") : t("lockedByEnv")}
          </span>
        )}
        <Toggle
          checked={state.on}
          disabled={state.locked}
          ariaLabel={t(labels.name)}
          onChange={(checked) =>
            onChange(setExperimentalFlag(rawOther, flag.id, checked))
          }
        />
      </div>
    );
  };

  return (
    <div className="space-y-4">
      {betaMasterOn && (
        <div className="bg-green-100 dark:bg-green-900/20 border border-green-300 dark:border-green-500/30 rounded-lg px-4 py-2 text-sm text-green-700 dark:text-green-400">
          {t("betaMasterOnHint")}
        </div>
      )}

      {/* Kimi Code WebUI quick open */}
      <Card title={t("webuiSection")}>
        <p className="text-xs text-content-muted">{t("webuiDesc")}</p>
        <div className="mt-3 flex flex-wrap gap-2">
          <button
            type="button"
            disabled={webuiBusy !== null}
            onClick={async () => {
              setWebuiBusy("embedded");
              try {
                await invoke("open_kimi_web_embedded");
              } catch (err) {
                alert(err instanceof Error ? err.message : String(err));
              } finally {
                setWebuiBusy(null);
              }
            }}
            className="px-3 py-1.5 text-sm rounded bg-blue-600 text-white hover:bg-blue-500 focus:ring-2 focus:ring-blue-500 focus:outline-none disabled:opacity-50 disabled:cursor-not-allowed"
          >
            {webuiBusy === "embedded" ? t("webuiOpening") : t("openWebUIEmbedded")}
          </button>
          <button
            type="button"
            disabled={webuiBusy !== null}
            onClick={async () => {
              setWebuiBusy("browser");
              try {
                await invoke("open_kimi_web");
              } catch (err) {
                alert(err instanceof Error ? err.message : String(err));
              } finally {
                setWebuiBusy(null);
              }
            }}
            className="px-3 py-1.5 text-sm border border-border rounded hover:bg-hover-2 focus:ring-2 focus:ring-blue-500 focus:outline-none disabled:opacity-50 disabled:cursor-not-allowed"
          >
            {webuiBusy === "browser" ? t("webuiOpening") : t("openWebUIBrowser")}
          </button>
        </div>
      </Card>

      {/* models.dev reference data: online sync / restore bundled */}
      <Card title={t("modelsDataSection")}>
        <p className="text-xs text-content-muted">{t("modelsDataDesc")}</p>
        {modelsDevStatus && (
          <div className="flex flex-wrap items-center gap-2 text-sm">
            <span
              className={`shrink-0 rounded border px-1.5 py-0.5 text-xs ${
                modelsDevStatus.source === "synced"
                  ? "border-blue-500/30 text-blue-600 dark:text-blue-400"
                  : "border-border text-content-muted"
              }`}
            >
              {modelsDevStatus.source === "synced"
                ? t("modelsDataSourceSynced")
                : t("modelsDataSourceBuiltin")}
            </span>
            <span className="text-xs text-content-muted">
              {t("modelsDataStats", {
                date: modelsDevStatus.lastUpdated,
                models: modelsDevStatus.modelCount.toLocaleString(),
                providers: modelsDevStatus.providerCount.toLocaleString(),
              })}
            </span>
          </div>
        )}
        {syncOk && (
          <div className="bg-green-100 dark:bg-green-900/20 border border-green-300 dark:border-green-500/30 rounded-lg px-3 py-2 text-xs text-green-700 dark:text-green-400">
            {t("modelsDataSyncOk")}
          </div>
        )}
        {seededCount > 0 && (
          <div className="text-xs text-content-muted mt-1">
            {t("modelsDevSeeded", { count: seededCount })}
          </div>
        )}
        {syncError && (
          <div
            role="alert"
            className="bg-red-100 dark:bg-red-900/20 border border-red-300 dark:border-red-500/30 rounded-lg px-3 py-2 text-xs text-red-700 dark:text-red-400"
          >
            {t("modelsDataSyncFailed")}: {syncError}
          </div>
        )}
        <div className="flex flex-wrap gap-2">
          <button
            type="button"
            disabled={modelsDevBusy}
            onClick={handleModelsDevSync}
            className="px-3 py-1.5 text-sm rounded bg-blue-600 text-white hover:bg-blue-500 focus:ring-2 focus:ring-blue-500 focus:outline-none disabled:opacity-50 disabled:cursor-not-allowed"
          >
            {modelsDevBusy ? t("modelsDataSyncing") : t("modelsDataSyncNow")}
          </button>
          {modelsDevStatus?.source === "synced" && (
            <button
              type="button"
              disabled={modelsDevBusy}
              onClick={handleModelsDevRestore}
              className="px-3 py-1.5 text-sm border border-border rounded hover:bg-hover-2 focus:ring-2 focus:ring-blue-500 focus:outline-none disabled:opacity-50 disabled:cursor-not-allowed"
            >
              {t("modelsDataRestore")}
            </button>
          )}
        </div>
      </Card>

      {/* Subagent: secondary model picker / pool + inherited settings */}
      <Card title={t("secondaryModelSection")}>
        {displayedPool ? (
          <>
            <div className="space-y-2">
              {displayedEntries.map((alias) => (
                <PoolEntryRow
                  key={alias}
                  alias={alias}
                  displayName={models[alias]?.display_name ?? null}
                  description={entryDescription(displayedPool.models[alias])}
                  effort={entryEffort(displayedPool.models[alias])}
                  isDefault={(manualView || poolPinsSingleModel) && alias === effectiveDefault}
                  canRemove={alias in displayedPool.models}
                  onSetDefault={handleSetDefault}
                  onSave={handleSaveDescription}
                  onSaveEffort={handleSaveEffort}
                  onRemove={handleRemoveEntry}
                />
              ))}
            </div>
            {manualView && (
              <div className="flex flex-wrap items-center gap-3 rounded-lg border border-border bg-input/40 px-3 py-2">
                <span className="flex-1 min-w-48 text-xs text-content-muted">
                  {t("secondaryPoolManualHint")}
                </span>
                <button
                  type="button"
                  onClick={handleUsePool}
                  className="shrink-0 px-2 py-1 text-xs border border-border rounded hover:bg-hover-2 focus:ring-2 focus:ring-blue-500 focus:outline-none"
                >
                  {t("secondaryPoolUsePool")}
                </button>
              </div>
            )}
            <p className="text-xs text-content-muted">
              {t("secondaryPoolDescHint")}
            </p>
            {!manualView && poolPinsSingleModel && (
              <p className="text-xs rounded-lg border border-border bg-input/40 px-3 py-2 text-content-muted">
                {t("secondaryPoolPinsSingleModel", {
                  alias: aliasLabel(effectiveDefault ?? ""),
                })}
              </p>
            )}
            <label className="flex items-center gap-3 text-sm text-content-primary">
              <span className="shrink-0 text-content-muted">
                {t("secondaryPoolAddLabel")}
              </span>
              <select
                className="flex-1 max-w-md bg-input border border-border rounded px-2 py-1 text-sm focus:ring-2 focus:ring-blue-500 focus:outline-none"
                value={addSelection}
                onChange={(e) => {
                  const alias = e.target.value;
                  setAddSelection("");
                  if (alias) handleAddEntry(alias);
                }}
              >
                <option value="">{t("secondaryPoolAddPlaceholder")}</option>
                {addableAliases.map((alias) => (
                  <option key={alias} value={alias}>
                    {aliasLabel(alias)}
                  </option>
                ))}
              </select>
            </label>

            {!manualView && (
              <>
                <CommonSwitchRow
                  title={t("secondaryPoolFollowMain")}
                  desc={t("secondaryPoolFollowMainDesc")}
                  checked={displayedPool.followMain === true}
                  isDefault={displayedPool.followMain !== true}
                  onChange={handleFollowMain}
                />

                {providerOptions.length > 0 && (
                  <div className="space-y-2">
                    <div className="text-sm text-content-primary">{t("secondaryPoolProviders")}</div>
                    <div className="flex flex-wrap gap-3">
                      {providerOptions.map((provider) => (
                        <label key={provider} className="flex items-center gap-2 text-xs text-content-primary">
                          <input
                            type="checkbox"
                            checked={displayedPool.providers?.includes(provider) ?? false}
                            onChange={(e) => handleProviderGroup(provider, e.target.checked)}
                            className="accent-blue-600"
                          />
                          {provider}
                        </label>
                      ))}
                    </div>
                    <p className="text-xs text-content-muted">{t("secondaryPoolProvidersDesc")}</p>
                  </div>
                )}

                <label className="block space-y-1 text-sm text-content-primary">
                  <span>{t("secondaryPoolRule")}</span>
                  <textarea
                    key={displayedPool.rule ?? ""}
                    defaultValue={displayedPool.rule ?? ""}
                    onBlur={(e) => handleRule(e.currentTarget.value)}
                    placeholder={t("secondaryPoolRulePlaceholder")}
                    rows={2}
                    className="w-full bg-input border border-border rounded px-2 py-1 text-xs focus:ring-2 focus:ring-blue-500 focus:outline-none"
                  />
                </label>
              </>
            )}

            <button
              type="button"
              onClick={handleClear}
              className="px-3 py-1.5 text-sm border border-border rounded hover:bg-hover-2 focus:ring-2 focus:ring-blue-500 focus:outline-none"
            >
              {t("secondaryModelClear")}
            </button>
          </>
        ) : (
          <>
            <label className="flex items-center gap-3 text-sm text-content-primary">
              <span className="shrink-0 text-content-muted">
                {t("secondaryModelLabel")}
              </span>
              <select
                className="flex-1 max-w-md bg-input border border-border rounded px-2 py-1 text-sm focus:ring-2 focus:ring-blue-500 focus:outline-none"
                value={effectiveDefault ?? ""}
                onChange={(e) => {
                  const alias = e.target.value;
                  if (alias === "") {
                    setPoolErrors([]);
                    onChange(clearSecondaryModel(rawOther));
                  } else {
                    // Only the model reference is persisted — no patch fields.
                    // Subagents bind the pointed entry directly and inherit
                    // its settings; usage records stay keyed on the real
                    // alias instead of the synthesized `__secondary__` entry.
                    const nextRaw = setSecondaryModelOnly(rawOther, alias);
                    if (validateWrite(nextRaw)) onChange(nextRaw);
                  }
                }}
              >
                <option value="">{t("secondaryModelUnset")}</option>
                {aliasList.map((alias) => (
                  <option key={alias} value={alias}>
                    {aliasLabel(alias)}
                  </option>
                ))}
              </select>
            </label>

            {canUpgrade && (
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onClick={handleUpgrade}
                  className="px-3 py-1.5 text-sm border border-border rounded hover:bg-hover-2 focus:ring-2 focus:ring-blue-500 focus:outline-none"
                >
                  {t("secondaryPoolUpgrade")}
                </button>
                <span className="text-xs text-content-muted">
                  {t("secondaryPoolUpgradeDesc")}
                </span>
              </div>
            )}
          </>
        )}

        {deprecatedKeys.length > 0 && (
          <div
            role="status"
            className="rounded-lg border border-amber-500/40 bg-amber-100/60 dark:bg-amber-900/20 px-3 py-2 text-xs text-amber-800 dark:text-amber-300 space-y-1"
          >
            <div className="font-medium">
              {t("secondaryDeprecatedKeysTitle", {
                keys: deprecatedKeys.join(", "),
              })}
            </div>
            <div>{t("secondaryDeprecatedKeysDesc")}</div>
            {deprecatedKeys.includes("force") && (
              <div>{t("secondaryDeprecatedForceDesc")}</div>
            )}
          </div>
        )}

        {poolErrors.length > 0 && (
          <div
            role="alert"
            className="bg-red-100 dark:bg-red-900/20 border border-red-300 dark:border-red-500/30 rounded-lg px-3 py-2 text-sm text-red-700 dark:text-red-400 space-y-1"
          >
            {poolErrors.map((err, i) => (
              <div key={i}>{t(POOL_ERROR_KEYS[err.key], err.params)}</div>
            ))}
          </div>
        )}

        <div className="border-t border-border" />

        {effectiveDefault !== undefined && (
          <div className="rounded-lg border border-border bg-input/40 px-3 py-2.5 space-y-2">
            <div className="flex items-baseline gap-2 text-sm">
              <span className="shrink-0 text-content-muted">
                {t("secondaryModelInheritedContext")}
              </span>
              <span className="font-medium text-content-primary">
                {inheritedContext ? fmtContext(inheritedContext) : "—"}
              </span>
            </div>
            <div className="flex items-baseline gap-2 text-sm">
              <span className="shrink-0 text-content-muted">
                {t("secondaryModelInheritedEffort")}
              </span>
              <span className="font-medium text-content-primary">
                {inheritedEffort ? effortLabel(inheritedEffort) : "—"}
              </span>
            </div>
            <p className="text-xs text-content-muted">
              {t("secondaryModelInheritedHint")}
            </p>
          </div>
        )}

        <p className="text-xs text-content-muted">{t("secondaryModelPriorityHint")}</p>
      </Card>

      {/* Common switches — runtime behaviour the TUI only exposes through
          slash commands or env vars (kimi-code 2.9.0). Default-equal values
          are never written; see src/lib/common-switches.ts. */}
      <Card title={t("commonSwitches")}>
        <div className="flex items-center gap-3">
          <div className="flex-1 min-w-0">
            <div className="flex items-center gap-2 text-sm text-content-primary">
              {t("permissionMode")}
              {!isPermissionModeSet(rawOther) && (
                <span className="shrink-0 text-xs text-content-muted border border-border rounded px-1">
                  {t("commonSwitchDefault")}
                </span>
              )}
            </div>
            <div className="text-xs text-content-muted">{t("permissionModeDesc")}</div>
          </div>
          <Segmented
            options={PERMISSION_MODES.map((key) => ({
              key,
              label: t(PERMISSION_MODE_LABELS[key]),
            }))}
            value={getPermissionMode(rawOther)}
            onChange={(value) =>
              onChange(setPermissionMode(rawOther, value as PermissionMode))
            }
          />
        </div>
        <CommonSwitchRow
          title={t("telemetrySwitch")}
          desc={t("telemetrySwitchDesc")}
          checked={getTopLevelSwitch(rawOther, "telemetry")}
          isDefault={!isTopLevelSwitchSet(rawOther, "telemetry")}
          onChange={(checked) => onChange(setTopLevelSwitch(rawOther, "telemetry", checked))}
        />
        <CommonSwitchRow
          title={t("planModeSwitch")}
          desc={t("planModeSwitchDesc")}
          checked={getTopLevelSwitch(rawOther, "default_plan_mode")}
          isDefault={!isTopLevelSwitchSet(rawOther, "default_plan_mode")}
          onChange={(checked) =>
            onChange(setTopLevelSwitch(rawOther, "default_plan_mode", checked))
          }
        />
        <CommonSwitchRow
          title={t("mergeSkillsSwitch")}
          desc={t("mergeSkillsSwitchDesc")}
          checked={getTopLevelSwitch(rawOther, "merge_all_available_skills")}
          isDefault={!isTopLevelSwitchSet(rawOther, "merge_all_available_skills")}
          onChange={(checked) =>
            onChange(setTopLevelSwitch(rawOther, "merge_all_available_skills", checked))
          }
        />
        <CommonSwitchRow
          title={t("builtinSkillsSwitch")}
          desc={t("builtinSkillsSwitchDesc")}
          checked={getTopLevelSwitch(rawOther, "builtin_product_skills")}
          isDefault={!isTopLevelSwitchSet(rawOther, "builtin_product_skills")}
          onChange={(checked) =>
            onChange(setTopLevelSwitch(rawOther, "builtin_product_skills", checked))
          }
        />
        <CommonSwitchRow
          title={t("cloudInstructionsSwitch")}
          desc={t("cloudInstructionsSwitchDesc")}
          checked={getTopLevelSwitch(rawOther, "cloud_instructions")}
          isDefault={!isTopLevelSwitchSet(rawOther, "cloud_instructions")}
          onChange={(checked) =>
            onChange(setTopLevelSwitch(rawOther, "cloud_instructions", checked))
          }
        />
        <div className="flex items-center gap-3">
          <div className="flex-1 min-w-0">
            <div className="flex items-center gap-2 text-sm text-content-primary">
              {t("mcpDeferredSwitch")}
              {!isMcpDefaultDeferredSet(rawOther) && (
                <span className="shrink-0 text-xs text-content-muted border border-border rounded px-1">
                  {t("commonSwitchDefault")}
                </span>
              )}
            </div>
            <div className="text-xs text-content-muted">{t("mcpDeferredSwitchDesc")}</div>
          </div>
          <Toggle
            checked={getMcpDefaultDeferred(rawOther)}
            ariaLabel={t("mcpDeferredSwitch")}
            onChange={(checked) => onChange(setMcpDefaultDeferred(rawOther, checked))}
          />
        </div>
        <div className="flex items-center gap-3">
          <div className="flex-1 min-w-0">
            <div className="flex items-center gap-2 text-sm text-content-primary">
              {t("tokenCountingStrategy")}
              {!isTokenCountingStrategySet(rawOther) && (
                <span className="shrink-0 text-xs text-content-muted border border-border rounded px-1">
                  {t("commonSwitchDefault")}
                </span>
              )}
            </div>
            <div className="text-xs text-content-muted">{t("tokenCountingStrategyDesc")}</div>
          </div>
          <Segmented
            options={TOKEN_COUNTING_STRATEGIES.map((key) => ({
              key,
              label: t(TOKEN_STRATEGY_LABELS[key]),
            }))}
            value={getTokenCountingStrategy(rawOther)}
            onChange={(value) =>
              onChange(setTokenCountingStrategy(rawOther, value as TokenCountingStrategy))
            }
          />
        </div>
        <p className="text-xs text-content-muted">{t("commonSwitchesHint")}</p>
      </Card>

      {/* Experimental feature flags — one unified list */}
      <Card title={t("experimentalFlags")}>
        <div className="flex items-center gap-3">
          <div className="flex-1 min-w-0">
            <div className="text-sm text-content-primary">{t("flagBetaMaster")}</div>
            <div className="text-xs text-content-muted">
              {t("flagBetaMasterDesc")}
              <code className="ml-2">{EXPERIMENTAL_MASTER_ENV}</code>
            </div>
          </div>
          <Toggle
            checked={betaMasterOn}
            disabled={isMasterEnvOn(env)}
            ariaLabel={t("flagBetaMaster")}
            onChange={(checked) => onChange(setBetaMaster(rawOther, checked))}
          />
        </div>
        {EXPERIMENTAL_FLAGS.map(renderFlagRow)}
        <p className="text-xs text-content-muted">{t("experimentalFlagsHint")}</p>
      </Card>
    </div>
  );
}
