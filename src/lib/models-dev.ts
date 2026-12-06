/**
 * Compact per-model reference data from models.dev
 * (see scripts/fetch-models-dev.mjs).
 *
 * The snapshot (~1.3 MB JSON) is NOT bundled into the main chunk anymore:
 * parsing a 1.3 MB JSON literal at startup blocks first paint. Loading order
 * (see modelsDevReady): the runtime-synced copy under ~/.kimi-switch/
 * (via models_dev.rs, written by the 高级设置 sync button) when present,
 * otherwise the bundled static asset (`/models-dev.json`). `getModelRef`
 * stays synchronous and returns undefined until the index is ready — callers
 * already fall back to defaults — and `modelsDevReady()` lets the app
 * re-render once the index arrives. `applyModelsDevSnapshot` hot-swaps the
 * index after an online sync without a restart.
 */

import { invoke } from "@tauri-apps/api/core";

export interface ModelCost {
  input?: number;
  output?: number;
  cache_read?: number;
  cache_write?: number;
}

export interface ModelRef {
  name?: string;
  context?: number;
  /** Upper bound on generated tokens (`limit.output` on models.dev). */
  output?: number;
  reasoning?: boolean;
  /**
   * Effort tiers parsed from models.dev `reasoning_options` (written by
   * fetch-models-dev.mjs / models_dev.rs). Absent = unknown, not "no tiers".
   */
  efforts?: string[];
  /** The "off" tier value when the model exposes an explicit off switch. */
  off_effort?: string;
  /** `reasoning_options` contains a `toggle` entry (thinking on/off switch). */
  toggle?: boolean;
  tool_call?: boolean;
  structured_output?: boolean;
  image?: boolean;
  video?: boolean;
  /** models.dev `modalities.input` contains "audio" (kimi-code `audio_in`). */
  audio?: boolean;
  /** models.dev `dynamically_loaded_tools === true` (kimi-code 2.9.0). */
  dynamically_loaded_tools?: boolean;
  /** $/M tokens from models.dev (added by fetch-models-dev.mjs). */
  cost?: ModelCost;
}

let byLowerKey: Record<string, ModelRef> | null = null;
let readyListeners: Array<() => void> = [];

function buildIndex(raw: Record<string, unknown>) {
  const data: Record<string, ModelRef> = {};
  for (const [key, value] of Object.entries(raw)) {
    if (key !== "last_updated" && value && typeof value === "object") {
      data[key] = value as ModelRef;
    }
  }
  // models.dev keys are "<lab>/<model>" and may be mixed-case (e.g.
  // "minimax/MiniMax-M3"), while provider APIs return bare model ids
  // (e.g. "kimi-k2.5"). Index lowercase for tolerant matching.
  const lower: Record<string, ModelRef> = {};
  for (const [key, value] of Object.entries(data)) {
    lower[key.toLowerCase()] = value;
  }
  return lower;
}

/**
 * Swap in a new snapshot (initial load, online sync, or restore-to-builtin)
 * and re-notify listeners so context/capability/price columns re-render.
 * Listeners stay registered across reloads by design.
 */
function applySnapshot(raw: Record<string, unknown>) {
  byLowerKey = buildIndex(raw);
  for (const cb of readyListeners) cb();
}

async function fetchBundled(): Promise<Record<string, unknown>> {
  const r = await fetch(`${import.meta.env.BASE_URL}models-dev.json`);
  if (!r.ok) throw new Error(`models-dev.json HTTP ${r.status}`);
  return (await r.json()) as Record<string, unknown>;
}

let loadPromise: Promise<void> | null = null;

export function modelsDevReady(): Promise<void> {
  if (!loadPromise) {
    // Prefer the runtime-synced copy (~/.kimi-switch/models-dev.json, via
    // models_dev.rs); outside Tauri (or without one) fall back to the bundled
    // static asset. A failed load is permanent for this session.
    loadPromise = (async () => {
      let raw: Record<string, unknown> | null = null;
      try {
        const synced = await invoke<string | null>("get_models_dev_snapshot");
        if (synced) raw = JSON.parse(synced) as Record<string, unknown>;
      } catch {
        /* not running inside Tauri — use the bundled asset */
      }
      applySnapshot(raw ?? (await fetchBundled()));
    })().catch((err) => {
      byLowerKey = {};
      loadPromise = null; // allow one retry next time
      console.warn("models-dev.json load failed:", err);
    });
  }
  return loadPromise;
}

/**
 * Apply a freshly synced snapshot (already fetched by the caller) and notify
 * listeners so the UI refreshes without a restart.
 */
export function applyModelsDevSnapshot(raw: Record<string, unknown>): void {
  applySnapshot(raw);
}

/**
 * Reload from the bundled static asset (after "restore built-in data" —
 * the synced copy was already deleted on the Rust side).
 */
export function reloadModelsDev(): Promise<void> {
  return fetchBundled().then(applySnapshot);
}

/** Register a callback invoked whenever the models.dev index changes. */
export function onModelsDevReady(cb: () => void): void {
  if (byLowerKey) {
    cb();
    return;
  }
  readyListeners.push(cb);
}

/**
 * Look up reference data for a provider model id.
 *
 * models.dev keys are `<provider>/<model>`, while a configured id can be bare
 * (`claude-sonnet-5`), vendor-prefixed (`deepseek/deepseek-v4.1-flash`) or even
 * carry our own provider name (`commandcode/deepseek-v4.1-flash`). The lookup
 * therefore tries the exact key first, then every trailing segment of the id
 * as a `/<segment…>` suffix, longest first — so a prefixed id still resolves to
 * its reference entry instead of "unknown".
 *
 * Returns undefined when nothing matches — callers fall back to
 * getDefaultMaxContextSize / manual capabilities.
 */
export function getModelRef(modelId: string): ModelRef | undefined {
  const id = modelId.trim().toLowerCase();
  if (!id || !byLowerKey) return undefined;
  const exact = byLowerKey[id];
  if (exact) return exact;
  const segments = id.split("/").filter((s) => s.length > 0);
  for (let start = 0; start < segments.length; start += 1) {
    const suffix = `/${segments.slice(start).join("/")}`;
    for (const [key, value] of Object.entries(byLowerKey)) {
      if (key.endsWith(suffix)) return value;
    }
  }
  return undefined;
}

/**
 * Map reference data to Kimi Code capability flags.
 * Multimodal (image_in/video_in/audio_in) comes from models.dev input
 * modalities; always_thinking is derived from `reasoning_options`: a model
 * with effort tiers but neither an "off" tier nor a toggle always thinks.
 */
export function capabilitiesFromRef(ref: ModelRef): string[] {
  const caps: string[] = [];
  if (ref.reasoning) caps.push("thinking");
  if (ref.tool_call) caps.push("tool_use");
  if (ref.image) caps.push("image_in");
  if (ref.video) caps.push("video_in");
  if (ref.audio) caps.push("audio_in");
  if (ref.dynamically_loaded_tools) caps.push("dynamically_loaded_tools");
  if (
    Array.isArray(ref.efforts) &&
    ref.efforts.length > 0 &&
    !ref.off_effort &&
    !ref.toggle
  ) {
    caps.push("always_thinking");
  }
  return caps;
}
