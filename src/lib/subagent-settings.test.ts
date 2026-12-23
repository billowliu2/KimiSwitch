import { describe, expect, it } from "vitest";
import {
  DESKTOP_ONLY_EXPERIMENTAL_FLAGS,
  EXPERIMENTAL_FLAGS,
  clearSecondaryModel,
  getBetaMaster,
  getDeprecatedSecondaryModelKeys,
  getExperimentalDesktopBucket,
  getExperimentalFlags,
  getSecondaryModel,
  getSubagentModelPool,
  isExperimentalFlagSet,
  mergeSubagentFavorites,
  parseSubagentFavorites,
  removeSubagentPoolEntry,
  resolveExperimentalFlag,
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
  type SubagentModelPool,
} from "./subagent-settings";

function rawWith(section: Record<string, unknown>): unknown {
  return { secondary_model: section };
}

function section(raw: unknown): Record<string, unknown> {
  const sec = (raw as { secondary_model?: unknown })?.secondary_model;
  return sec && typeof sec === "object" && !Array.isArray(sec)
    ? (sec as Record<string, unknown>)
    : {};
}

function modelsOf(raw: unknown): Record<string, unknown> {
  const models = section(raw).models;
  return models && typeof models === "object" && !Array.isArray(models)
    ? (models as Record<string, unknown>)
    : {};
}

describe("getSecondaryModel / getSubagentModelPool (kimi-code 2.11.0)", () => {
  it("returns no pool for an absent, empty or follow_main-only section", () => {
    expect(getSecondaryModel({})).toEqual({});
    expect(getSubagentModelPool({})).toBeUndefined();
    expect(getSubagentModelPool(rawWith({}))).toBeUndefined();
    expect(getSubagentModelPool(rawWith({ follow_main: true }))).toBeUndefined();
  });

  it("reads legacy model and default_model for migration", () => {
    expect(getSubagentModelPool(rawWith({ model: "kimi-k2" }))).toEqual({
      model: "kimi-k2",
      models: {},
    });
    expect(getSubagentModelPool(rawWith({ default_model: "kimi-k1" }))).toEqual({
      defaultModel: "kimi-k1",
      models: {},
    });
    const divergent = getSubagentModelPool(
      rawWith({ model: "kimi-k2", default_model: "kimi-k1" })
    );
    expect(divergent?.defaultModel ?? divergent?.model).toBe("kimi-k1");
  });

  it("reads string and object candidates plus every new pool field", () => {
    const raw = rawWith({
      default_model: "legacy-is-ignored",
      follow_main: true,
      providers: ["managed:kimi-code", "managed:kimi-code", "other"],
      rule: "检索使用轻量模型",
      models: {
        "kimi-k2": "快速",
        "kimi-k3": { description: "困难任务", effort: "max" },
      },
    });
    expect(getSecondaryModel(raw)).toMatchObject({
      follow_main: true,
      providers: ["managed:kimi-code", "other"],
      rule: "检索使用轻量模型",
      models: {
        "kimi-k2": "快速",
        "kimi-k3": { description: "困难任务", effort: "max" },
      },
    });
    const pool = getSubagentModelPool(raw);
    expect(pool).toEqual({
      models: {
        "kimi-k2": "快速",
        "kimi-k3": { description: "困难任务", effort: "max" },
      },
      followMain: true,
      providers: ["managed:kimi-code", "other"],
      rule: "检索使用轻量模型",
    });
    expect(pool?.defaultModel).toBeUndefined();
  });

  it("drops malformed entries without discarding valid candidates", () => {
    const pool = getSubagentModelPool(rawWith({
      models: { valid: "", object: { effort: "high" }, broken: 42, nope: true },
    }));
    expect(pool?.models).toEqual({ valid: "", object: { effort: "high" } });
  });

  it("reports deprecated tuning keys and default_effort in upstream order", () => {
    expect(getDeprecatedSecondaryModelKeys(rawWith({
      default_effort: "high",
      force: true,
      max_output_size: 1,
      off_effort: "off",
    }))).toEqual(["force", "max_output_size", "off_effort", "default_effort"]);
  });
});

describe("subagent favorites", () => {
  it("round-trips a manual-switch list with descriptions and pool settings", () => {
    const pool: SubagentModelPool = {
      models: {
        "kimi-k2": "快速",
        "kimi-k3": { description: "困难任务", effort: "max" },
      },
      followMain: true,
      providers: ["managed:kimi-code"],
      rule: "保留规则",
    };
    expect(parseSubagentFavorites(JSON.stringify(pool))).toEqual(pool);
  });

  it("rejects malformed or empty favorites", () => {
    expect(parseSubagentFavorites(null)).toBeUndefined();
    expect(parseSubagentFavorites("not json")).toBeUndefined();
    expect(parseSubagentFavorites('{"models":{"bad":42}}')).toBeUndefined();
  });

  it("merges newly configured entries without losing saved favorites", () => {
    const stored = parseSubagentFavorites(JSON.stringify({
      models: { old: { description: "旧", effort: "high" } },
      followMain: true,
      rule: "旧规则",
    }));
    expect(mergeSubagentFavorites(stored, {
      models: { current: "新" },
      providers: ["provider-a"],
    })).toEqual({
      models: {
        old: { description: "旧", effort: "high" },
        current: "新",
      },
      followMain: true,
      providers: ["provider-a"],
      rule: "旧规则",
    });
  });
});

describe("secondary model writers migrate to the 2.11.0 schema", () => {
  it("creates a single-candidate models table instead of legacy model", () => {
    expect(section(setSecondaryModelOnly({}, "kimi-k2"))).toEqual({
      models: { "kimi-k2": "" },
    });
  });

  it("pinning preserves the selected entry and rule, removing other sources", () => {
    const raw = rawWith({
      follow_main: true,
      providers: ["provider-a"],
      rule: "保留规则",
      models: {
        "kimi-k2": "快速",
        "kimi-k3": { description: "困难任务", effort: "max" },
      },
    });
    expect(section(setSecondaryModelOnly(raw, "kimi-k3"))).toEqual({
      rule: "保留规则",
      models: { "kimi-k3": { description: "困难任务", effort: "max" } },
    });
  });

  it("cleans legacy and deprecated keys while retaining unknown fields", () => {
    const next = setSecondaryModelOnly(rawWith({
      model: "old",
      default_model: "old",
      default_effort: "high",
      force: true,
      max_output_size: 64000,
      custom: "keep",
    }), "kimi-k2");
    expect(section(next)).toEqual({ custom: "keep", models: { "kimi-k2": "" } });
  });

  it("setSubagentDefault is the single-candidate pin operation", () => {
    const raw = rawWith({ models: { "kimi-k2": "K2", "kimi-k3": "K3" } });
    expect(section(setSubagentDefault(raw, "kimi-k2"))).toEqual({
      models: { "kimi-k2": "K2" },
    });
  });

  it("setSubagentModelPool writes all new fields and is idempotent", () => {
    const pool: SubagentModelPool = {
      models: { "kimi-k3": { description: "困难任务", effort: "max" } },
      followMain: true,
      providers: ["provider-a", "provider-a", "provider-b"],
      rule: "按需选择",
    };
    const once = setSubagentModelPool(rawWith({ custom: "keep", force: true }), pool);
    expect(section(once)).toEqual({
      custom: "keep",
      models: { "kimi-k3": { description: "困难任务", effort: "max" } },
      follow_main: true,
      providers: ["provider-a", "provider-b"],
      rule: "按需选择",
    });
    expect(setSubagentModelPool(once, pool)).toEqual(once);
  });

  it("setSubagentModelPool can materialize a legacy effective alias", () => {
    const next = setSubagentModelPool({}, { defaultModel: "kimi-k2", models: {} });
    expect(section(next)).toEqual({ models: { "kimi-k2": "" } });
  });

  it("upsert materializes a legacy alias and preserves an object's effort", () => {
    const legacy = upsertSubagentPoolEntry(rawWith({ default_model: "kimi-k1" }), "kimi-k2", "K2");
    expect(modelsOf(legacy)).toEqual({ "kimi-k1": "", "kimi-k2": "K2" });
    const withEffort = upsertSubagentPoolEntry(rawWith({
      models: { "kimi-k3": { description: "旧描述", effort: "max" } },
    }), "kimi-k3", "新描述");
    expect(modelsOf(withEffort)).toEqual({
      "kimi-k3": { description: "新描述", effort: "max" },
    });
  });

  it("remove keeps provider groups, follow_main and rule without a default fallback", () => {
    const next = removeSubagentPoolEntry(rawWith({
      follow_main: true,
      providers: ["provider-a"],
      rule: "保留规则",
      models: { "kimi-k1": "K1", "kimi-k2": "K2" },
    }), "kimi-k1");
    expect(section(next)).toEqual({
      follow_main: true,
      providers: ["provider-a"],
      rule: "保留规则",
      models: { "kimi-k2": "K2" },
    });
  });

  it("removing the final field removes the section; clear always removes it", () => {
    expect(section(removeSubagentPoolEntry(rawWith({ models: { "kimi-k1": "" } }), "kimi-k1")))
      .toEqual({});
    expect(clearSecondaryModel(rawWith({ models: { "kimi-k1": "" }, rule: "x" })))
      .toEqual({});
  });
});

describe("secondary pool field editors", () => {
  it("follow_main migrates a legacy default into models", () => {
    expect(section(setSubagentFollowMain(rawWith({ model: "kimi-k1" }), true))).toEqual({
      models: { "kimi-k1": "" },
      follow_main: true,
    });
  });

  it("provider groups are deduplicated and legacy candidates are retained", () => {
    expect(section(setSubagentProviders(rawWith({ default_model: "kimi-k1" }), [
      "provider-a", "provider-a", "provider-b",
    ]))).toEqual({
      models: { "kimi-k1": "" },
      providers: ["provider-a", "provider-b"],
    });
  });

  it("rule edits preserve candidates and blank removes only the rule", () => {
    const raw = rawWith({ models: { "kimi-k1": "" } });
    expect(section(setSubagentRule(raw, " 检索优先 "))).toMatchObject({ rule: " 检索优先 " });
    expect(section(setSubagentRule(setSubagentRule(raw, "x"), " "))).toEqual({
      models: { "kimi-k1": "" },
    });
  });

  it("effort edits switch between string and object entries without losing descriptions", () => {
    const raw = rawWith({ models: { "kimi-k3": "困难任务" } });
    expect(modelsOf(setSubagentPoolEntryEffort(raw, "kimi-k3", "max"))).toEqual({
      "kimi-k3": { description: "困难任务", effort: "max" },
    });
    const cleared = setSubagentPoolEntryEffort(
      setSubagentPoolEntryEffort(raw, "kimi-k3", "max"),
      "kimi-k3",
      ""
    );
    expect(modelsOf(cleared)).toEqual({ "kimi-k3": "困难任务" });
  });
});

describe("validateSubagentPool (2.11.0)", () => {
  const pool = (models: SubagentModelPool["models"]): SubagentModelPool => ({ models });

  it("rejects only the reserved inherit candidate", () => {
    expect(validateSubagentPool(pool({ inherit: "" }), [])).toEqual([
      { key: "inheritReserved", params: { alias: "inherit" } },
    ]);
  });

  it("allows primary and unresolved aliases to remain for CLI spawn-time diagnostics", () => {
    expect(validateSubagentPool(pool({ primary: "", ghost: "" }), [])).toEqual([]);
  });
});

describe("experimental flag registry (kimi-code 2.11.0)", () => {
  it("mirrors the current tui-stage flags", () => {
    expect(EXPERIMENTAL_FLAGS.map((flag) => flag.id)).toEqual([
      "notify_user",
      "tower",
      "auto_review",
      "prompt_prediction",
      "tui_dom",
    ]);
    const byId = (id: string) => EXPERIMENTAL_FLAGS.find((flag) => flag.id === id)!;
    expect(byId("notify_user").effectTiming).toBe("next-session");
    expect(byId("tower").effectTiming).toBe("restart");
    expect(byId("auto_review").stage).toBe("experimental");
    expect(byId("auto_review").effectTiming).toBe("next-session");
    expect(byId("auto_review").envVar).toBe("KIMI_CODE_EXPERIMENTAL_AUTO_REVIEW");
    expect(byId("prompt_prediction").stage).toBe("beta");
    expect(byId("tui_dom").stage).toBe("beta");
    expect(byId("tui_dom").effectTiming).toBe("restart");
  });

  it("drops retired and graduated flags", () => {
    for (const id of ["wait_for", "read_media_merged", "worktree", "tool-select", "subagent_fork"]) {
      expect(EXPERIMENTAL_FLAGS.some((flag) => flag.id === id)).toBe(false);
    }
  });

  it("lists desktop/web-only flags separately including ui_plugins", () => {
    expect([...DESKTOP_ONLY_EXPERIMENTAL_FLAGS]).toEqual([
      "session_mentions",
      "sidebar_multi_tab",
      "context_inspector",
      "ui_plugins",
    ]);
  });
});

describe("resolveExperimentalFlag", () => {
  const autoReview = EXPERIMENTAL_FLAGS.find((flag) => flag.id === "auto_review")!;
  const prediction = EXPERIMENTAL_FLAGS.find((flag) => flag.id === "prompt_prediction")!;

  it("defaults to off and reads an explicit cli value", () => {
    expect(resolveExperimentalFlag({}, null, autoReview)).toEqual({
      on: false,
      locked: false,
      source: "default",
    });
    expect(resolveExperimentalFlag(
      { experimental: { cli: { auto_review: true } } },
      null,
      autoReview
    )).toEqual({ on: true, locked: false, source: "config" });
  });

  it("locks to the flag's own env var on or off", () => {
    expect(resolveExperimentalFlag({}, { [autoReview.envVar]: "0" }, autoReview))
      .toEqual({ on: false, locked: true, source: "env" });
    expect(resolveExperimentalFlag({}, { [autoReview.envVar]: "true" }, autoReview))
      .toEqual({ on: true, locked: true, source: "env" });
  });

  it("master env affects only beta-tier flags", () => {
    expect(resolveExperimentalFlag({}, { KIMI_CODE_EXPERIMENTAL_FLAG: "1" }, autoReview))
      .toEqual({ on: false, locked: false, source: "default" });
    expect(resolveExperimentalFlag(
      { experimental: { cli: { prompt_prediction: false } } },
      { KIMI_CODE_EXPERIMENTAL_FLAG: "1" },
      prediction
    )).toEqual({ on: true, locked: true, source: "beta" });
  });
});

describe("experimental section buckets (kimi-code 2.9.0+)", () => {
  it("reads cli and desktop buckets independently", () => {
    const raw = { experimental: { cli: { auto_review: true }, desktop: { tower: true } } };
    expect(getExperimentalFlags(raw)).toEqual({ auto_review: true });
    expect(isExperimentalFlagSet(raw, "auto_review")).toBe(true);
    expect(isExperimentalFlagSet(raw, "tower")).toBe(false);
    expect(getExperimentalDesktopBucket(raw)).toEqual({ tower: true });
  });

  it("still folds legacy flat keys and repairs scalar buckets", () => {
    expect(getExperimentalFlags({ experimental: { auto_review: true, notify_user: true } }))
      .toEqual({ auto_review: true, notify_user: true });
    expect(getExperimentalFlags({ experimental: { cli: false } })).toEqual({});
    const repaired = setExperimentalFlag({ experimental: { cli: false } }, "tower", true);
    expect(repaired).toEqual({ experimental: { cli: { tower: true } } });
  });

  it("writes cli only and preserves desktop and unknown keys", () => {
    const next = setExperimentalFlag({
      experimental: {
        cli: { auto_review: true },
        desktop: { tower: true },
        custom: "x",
      },
    }, "notify_user", true);
    expect(next).toEqual({
      experimental: {
        cli: { auto_review: true, notify_user: true },
        desktop: { tower: true },
        custom: "x",
      },
    });
  });

  it("folds legacy flat booleans into both buckets with notify_user cli-only", () => {
    const next = setExperimentalFlag(
      { experimental: { auto_review: true, notify_user: true } },
      "tower",
      true
    );
    expect(next).toEqual({
      experimental: {
        cli: { auto_review: true, notify_user: true, tower: true },
        desktop: { auto_review: true },
      },
    });
  });

  it("deletes disabled flags and empty buckets", () => {
    const on = setExperimentalFlag({}, "tower", true);
    const off = setExperimentalFlag(on, "tower", false) as Record<string, unknown>;
    expect(off).not.toHaveProperty("experimental");
  });

  it("reads and clears the beta master switch", () => {
    expect(getBetaMaster({})).toBeUndefined();
    const on = setBetaMaster({}, true);
    expect(getBetaMaster(on)).toBe(true);
    const off = setBetaMaster(on, undefined) as Record<string, unknown>;
    expect(off).not.toHaveProperty("experimental");
  });
});
