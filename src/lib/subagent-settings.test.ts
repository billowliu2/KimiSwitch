import { describe, expect, it } from "vitest";
import {
  DESKTOP_ONLY_EXPERIMENTAL_FLAGS,
  EXPERIMENTAL_FLAGS,
  getBetaMaster,
  getExperimentalDesktopBucket,
  getExperimentalFlags,
  getSecondaryModel,
  getSubagentModelPool,
  getDeprecatedSecondaryModelKeys,
  isExperimentalFlagSet,
  removeSubagentPoolEntry,
  resolveExperimentalFlag,
  setBetaMaster,
  setExperimentalFlag,
  setSecondaryModelOnly,
  setSubagentDefault,
  setSubagentModelPool,
  upsertSubagentPoolEntry,
  validateSubagentPool,
  type SubagentModelPool,
} from "./subagent-settings";

// ---------------------------------------------------------------------------
// Helpers — drill into the `[secondary_model]` section of the written result
// ---------------------------------------------------------------------------

function rawWith(section: Record<string, unknown>): unknown {
  return { secondary_model: section };
}

function section(raw: unknown): Record<string, unknown> {
  const root = raw as { secondary_model?: unknown };
  const sec = root?.secondary_model;
  return sec && typeof sec === "object" && !Array.isArray(sec)
    ? (sec as Record<string, unknown>)
    : {};
}

function modelsOf(raw: unknown): Record<string, unknown> {
  const m = section(raw)["models"];
  return m && typeof m === "object" && !Array.isArray(m)
    ? (m as Record<string, unknown>)
    : {};
}

// ---------------------------------------------------------------------------
// Reading — four config combinations + effective-default normalization
// ---------------------------------------------------------------------------

describe("getSecondaryModel / getSubagentModelPool", () => {
  it("returns an empty config / undefined pool when the section is absent or empty", () => {
    expect(getSecondaryModel({})).toEqual({});
    expect(getSubagentModelPool({})).toBeUndefined();
    expect(getSubagentModelPool(rawWith({}))).toBeUndefined();
  });

  it("legacy `model` alone forms the effective default", () => {
    const raw = rawWith({ model: "kimi-k2" });
    expect(getSecondaryModel(raw)).toEqual({ model: "kimi-k2" });
    const pool = getSubagentModelPool(raw);
    expect(pool).toEqual({ model: "kimi-k2", models: {} });
    expect(pool?.defaultModel ?? pool?.model).toBe("kimi-k2");
  });

  it("`default_model` alone forms the effective default", () => {
    const raw = rawWith({ default_model: "kimi-k2" });
    expect(getSecondaryModel(raw)).toEqual({ default_model: "kimi-k2" });
    const pool = getSubagentModelPool(raw);
    expect(pool?.defaultModel).toBe("kimi-k2");
    expect(pool?.model).toBeUndefined();
    expect(pool?.defaultModel ?? pool?.model).toBe("kimi-k2");
  });

  it("a divergent `model` + `default_model` resolves the effective default to `default_model`", () => {
    const raw = rawWith({ model: "kimi-k2", default_model: "kimi-k1" });
    expect(getSecondaryModel(raw)).toEqual({
      model: "kimi-k2",
      default_model: "kimi-k1",
    });
    const pool = getSubagentModelPool(raw);
    expect(pool?.model).toBe("kimi-k2");
    expect(pool?.defaultModel).toBe("kimi-k1");
    expect(pool?.defaultModel ?? pool?.model).toBe("kimi-k1");
  });

  it("reads the models table filtering non-string values", () => {
    const raw = rawWith({
      default_model: "kimi-k2",
      models: { "kimi-k2": "Kimi K2", "kimi-k2-thinking": 42, broken: true },
      force: true,
    });
    expect(getSecondaryModel(raw).models).toEqual({ "kimi-k2": "Kimi K2" });
    expect(getSubagentModelPool(raw)).toMatchObject({
      models: { "kimi-k2": "Kimi K2" },
    });
  });

  it("no longer reports `force` or the removed tuning keys, only default_effort", () => {
    const raw = rawWith({
      default_model: "kimi-k2",
      force: true,
      max_output_size: 64000,
      max_context_size: 128000,
      default_effort: "high",
    });
    const cfg = getSecondaryModel(raw);
    expect(cfg).toEqual({ default_model: "kimi-k2", default_effort: "high" });
    const pool = getSubagentModelPool(rawWith({ models: "nope", model: "kimi-k2" }));
    expect(pool?.models).toEqual({});
    expect(pool?.model).toBe("kimi-k2");
  });

  it("reports the deprecated keys in upstream order", () => {
    expect(getDeprecatedSecondaryModelKeys({})).toEqual([]);
    expect(
      getDeprecatedSecondaryModelKeys(
        rawWith({ max_output_size: 1, force: true, default_effort: "high" })
      )
    ).toEqual(["force", "max_output_size"]);
    expect(
      getDeprecatedSecondaryModelKeys(
        rawWith({ off_effort: "off", capabilities: [], adaptive_thinking: true })
      )
    ).toEqual(["capabilities", "adaptive_thinking", "off_effort"]);
  });
});

// ---------------------------------------------------------------------------
// setSecondaryModelOnly — pool-aware pick
// ---------------------------------------------------------------------------

describe("setSecondaryModelOnly", () => {
  it("creates the section when absent", () => {
    const next = setSecondaryModelOnly({}, "kimi-k2");
    expect(section(next)).toEqual({ model: "kimi-k2" });
  });

  it("without a pool: writes only `model`, drops deprecated keys, keeps unknown fields", () => {
    const raw = rawWith({
      model: "old",
      max_output_size: 64000,
      max_context_size: 128000,
      custom_field: "keep",
    });
    const next = setSecondaryModelOnly(raw, "kimi-k2");
    expect(section(next)).toEqual({ model: "kimi-k2", custom_field: "keep" });
  });

  it("without a pool: keeps default_effort, which is still valid", () => {
    const raw = rawWith({ model: "old", default_effort: "high" });
    const next = setSecondaryModelOnly(raw, "kimi-k2");
    expect(section(next)).toEqual({ model: "kimi-k2", default_effort: "high" });
  });

  it("pool via default_model: syncs both keys, adds a missing alias to the table, cleans force", () => {
    const raw = rawWith({
      default_model: "kimi-k1",
      models: { "kimi-k1": "K1" },
      force: true,
      unknown_field: "keep",
    });
    const next = setSecondaryModelOnly(raw, "kimi-k2");
    expect(section(next)).toEqual({
      default_model: "kimi-k2",
      model: "kimi-k2",
      models: { "kimi-k1": "K1", "kimi-k2": "" },
      unknown_field: "keep",
    });
  });

  it("pool via models table: keeps existing descriptions", () => {
    const raw = rawWith({ models: { "kimi-k1": "K1", "kimi-k2": "K2" } });
    const next = setSecondaryModelOnly(raw, "kimi-k2");
    expect(modelsOf(next)).toEqual({ "kimi-k1": "K1", "kimi-k2": "K2" });
    expect(section(next).default_model).toBe("kimi-k2");
    expect(section(next).model).toBe("kimi-k2");
  });

  it("heals a divergent legacy + pool default to the picked alias", () => {
    const raw = rawWith({
      model: "kimi-k1",
      default_model: "kimi-k2",
      models: { "kimi-k1": "K1", "kimi-k2": "K2" },
    });
    const next = setSecondaryModelOnly(raw, "kimi-k1");
    expect(section(next).model).toBe("kimi-k1");
    expect(section(next).default_model).toBe("kimi-k1");
    expect(modelsOf(next)).toEqual({ "kimi-k1": "K1", "kimi-k2": "K2" });
  });

  it("preserves other top-level raw_other sections", () => {
    const raw = {
      experimental: { wait_for: true },
      secondary_model: { model: "kimi-k1" },
    };
    const next = setSecondaryModelOnly(raw, "kimi-k2") as {
      experimental?: unknown;
    };
    expect(next.experimental).toEqual({ wait_for: true });
  });
});

// ---------------------------------------------------------------------------
// Pool mutations — rebuild / upsert / remove / default
// ---------------------------------------------------------------------------

describe("pool mutations", () => {
  it("setSubagentModelPool rebuilds with dual-written default (effective wins) and drops force", () => {
    const raw = rawWith({ model: "stale", force: true, custom: "keep" });
    const next = setSubagentModelPool(raw, {
      defaultModel: "kimi-k2",
      model: "kimi-k1", // divergent — effective default (`defaultModel`) wins
      models: { "kimi-k2": "K2" },
    });
    expect(section(next)).toEqual({
      default_model: "kimi-k2",
      model: "kimi-k2",
      models: { "kimi-k2": "K2" },
      custom: "keep",
    });
  });

  it("setSubagentModelPool omits the models table when the pool has no entries", () => {
    const next = setSubagentModelPool(rawWith({}), {
      defaultModel: "kimi-k2",
      models: {},
    });
    expect(section(next)).toEqual({
      default_model: "kimi-k2",
      model: "kimi-k2",
    });
  });

  it("setSubagentModelPool is idempotent", () => {
    const pool: SubagentModelPool = {
      defaultModel: "kimi-k2",
      models: { "kimi-k2": "K2" },
    };
    const once = setSubagentModelPool(rawWith({ custom: "keep" }), pool);
    const twice = setSubagentModelPool(once, pool);
    expect(once).toEqual(twice);
  });

  it("upsertSubagentPoolEntry adds and updates aliases, preserving the rest", () => {
    const raw = rawWith({
      default_model: "kimi-k1",
      models: { "kimi-k1": "K1" },
    });
    const added = upsertSubagentPoolEntry(raw, "kimi-k2", "K2");
    expect(modelsOf(added)).toEqual({ "kimi-k1": "K1", "kimi-k2": "K2" });
    const updated = upsertSubagentPoolEntry(added, "kimi-k2", "K2 thinking");
    expect(modelsOf(updated)).toEqual({
      "kimi-k1": "K1",
      "kimi-k2": "K2 thinking",
    });
    expect(section(updated).default_model).toBe("kimi-k1");
  });

  it("upsertSubagentPoolEntry materializes the implicit default into a new table", () => {
    // Implicit single-entry form (default_model set, no models table): adding a
    // second alias must pull the default into the table, otherwise the result
    // violates "default_model must be a pool key" (rule 3) and gets rejected.
    const raw = rawWith({ default_model: "kimi-k1" });
    const added = upsertSubagentPoolEntry(raw, "kimi-k2", "");
    expect(modelsOf(added)).toEqual({ "kimi-k1": "", "kimi-k2": "" });
    expect(section(added).default_model).toBe("kimi-k1");
    const pool = getSubagentModelPool(added);
    expect(pool).toBeDefined();
    expect(
      validateSubagentPool(pool!, ["kimi-k1", "kimi-k2"]),
    ).toEqual([]);
  });

  it("upsertSubagentPoolEntry upgrades a legacy `model`-only section to a valid pool", () => {
    const raw = rawWith({ model: "kimi-k1" });
    const added = upsertSubagentPoolEntry(raw, "kimi-k2", "K2");
    expect(modelsOf(added)).toEqual({ "kimi-k1": "", "kimi-k2": "K2" });
    expect(section(added).default_model).toBe("kimi-k1");
    expect(section(added).model).toBe("kimi-k1");
    const pool = getSubagentModelPool(added);
    expect(validateSubagentPool(pool!, ["kimi-k1", "kimi-k2"])).toEqual([]);
  });

  it("removeSubagentPoolEntry keeps the default when removing a non-default alias", () => {
    const raw = rawWith({
      default_model: "kimi-k1",
      model: "kimi-k1",
      models: { "kimi-k1": "K1", "kimi-k2": "K2", "kimi-k3": "K3" },
    });
    const next = removeSubagentPoolEntry(raw, "kimi-k3");
    expect(modelsOf(next)).toEqual({ "kimi-k1": "K1", "kimi-k2": "K2" });
    expect(section(next).default_model).toBe("kimi-k1");
    expect(section(next).model).toBe("kimi-k1");
  });

  it("removeSubagentPoolEntry falls the default back to the first remaining key", () => {
    const raw = rawWith({
      default_model: "kimi-k1",
      model: "kimi-k1",
      models: { "kimi-k1": "K1", "kimi-k2": "K2" },
    });
    const next = removeSubagentPoolEntry(raw, "kimi-k1");
    expect(modelsOf(next)).toEqual({ "kimi-k2": "K2" });
    expect(section(next).default_model).toBe("kimi-k2");
    expect(section(next).model).toBe("kimi-k2");
  });

  it("removeSubagentPoolEntry collapses an emptied pool to the implicit form", () => {
    const raw = rawWith({
      default_model: "kimi-k1",
      model: "kimi-k1",
      models: { "kimi-k1": "K1" },
    });
    const next = removeSubagentPoolEntry(raw, "kimi-k1");
    const sec = section(next);
    expect(sec).not.toHaveProperty("models");
    expect(sec.default_model).toBe("kimi-k1");
    expect(sec.model).toBe("kimi-k1");
  });

  it("setSubagentDefault syncs both keys and adds a missing alias with an empty description", () => {
    const raw = rawWith({ models: { "kimi-k2": "K2" } });
    const next = setSubagentDefault(raw, "kimi-k1");
    expect(section(next).default_model).toBe("kimi-k1");
    expect(section(next).model).toBe("kimi-k1");
    expect(modelsOf(next)).toEqual({ "kimi-k2": "K2", "kimi-k1": "" });
  });
});

// ---------------------------------------------------------------------------
// Deprecated keys — cleaned on write instead of round-tripped
// ---------------------------------------------------------------------------

describe("deprecated [secondary_model] keys", () => {
  const deprecatedSection = {
    default_model: "kimi-k1",
    models: { "kimi-k1": "K1" },
    force: true,
    max_output_size: 64000,
    max_context_size: 128000,
    capabilities: ["thinking"],
    default_effort: "high",
    custom: "keep",
  };

  it("every write path drops them and keeps default_effort plus unknown keys", () => {
    const expected = {
      default_model: "kimi-k1",
      model: "kimi-k1",
      models: { "kimi-k1": "K1" },
      default_effort: "high",
      custom: "keep",
    };
    expect(section(setSecondaryModelOnly(rawWith(deprecatedSection), "kimi-k1"))).toEqual(
      expected
    );
    expect(
      section(
        setSubagentModelPool(rawWith(deprecatedSection), {
          defaultModel: "kimi-k1",
          models: { "kimi-k1": "K1" },
        })
      )
    ).toEqual(expected);
    expect(section(setSubagentDefault(rawWith(deprecatedSection), "kimi-k1"))).toEqual(
      expected
    );
    expect(
      section(upsertSubagentPoolEntry(rawWith(deprecatedSection), "kimi-k1", "K1"))
    ).toEqual(expected);
    // Removing the only entry leaves the implicit single-entry form behind.
    // `model` is not synthesized here — this write only un-lists the entry.
    expect(
      section(removeSubagentPoolEntry(rawWith(deprecatedSection), "kimi-k1"))
    ).toEqual({
      default_model: "kimi-k1",
      default_effort: "high",
      custom: "keep",
    });
  });

  it("a write adds nothing but the synced legacy `model` key to a clean section", () => {
    const clean = rawWith({
      default_model: "kimi-k1",
      models: { "kimi-k1": "K1" },
      default_effort: "high",
    });
    // `model` is always dual-written so a v1 engine resolves the same alias;
    // no deprecated key is introduced or resurrected.
    expect(section(setSubagentDefault(clean, "kimi-k1"))).toEqual({
      default_model: "kimi-k1",
      model: "kimi-k1",
      models: { "kimi-k1": "K1" },
      default_effort: "high",
    });
  });
});

// ---------------------------------------------------------------------------
// validateSubagentPool — mirror of the remaining engine rules
// ---------------------------------------------------------------------------

describe("validateSubagentPool", () => {
  const aliases = ["kimi-k1", "kimi-k2", "kimi-k3"];

  const pool = (p: Partial<SubagentModelPool>): SubagentModelPool => ({
    models: {},
    ...p,
  });

  it("accepts a valid pool", () => {
    expect(
      validateSubagentPool(
        pool({
          defaultModel: "kimi-k2",
          models: { "kimi-k2": "K2", "kimi-k3": "K3" },
        }),
        aliases
      )
    ).toEqual([]);
  });

  it("accepts the implicit single-entry form when the model resolves", () => {
    expect(validateSubagentPool(pool({ model: "kimi-k2" }), aliases)).toEqual([]);
  });

  it("flags `primary` as a reserved pool key", () => {
    const byDefault = validateSubagentPool(pool({ defaultModel: "primary" }), aliases);
    expect(byDefault).toContainEqual({
      key: "primaryReserved",
      params: { alias: "primary" },
    });
    const byEntry = validateSubagentPool(
      pool({ defaultModel: "kimi-k1", models: { primary: "" } }),
      aliases
    );
    expect(byEntry).toContainEqual({
      key: "primaryReserved",
      params: { alias: "primary" },
    });
  });

  it("requires `default_model` when the models table exists", () => {
    // Strict mirror of the engine: a `model` fallback does not satisfy the
    // `default_model` requirement once a `models` table is present.
    expect(
      validateSubagentPool(
        pool({ model: "kimi-k2", models: { "kimi-k2": "K2" } }),
        aliases
      )
    ).toEqual([{ key: "defaultRequired" }]);
  });

  it("flags a default that is not a key of the pool table", () => {
    const errors = validateSubagentPool(
      pool({ defaultModel: "kimi-k3", models: { "kimi-k2": "K2" } }),
      aliases
    );
    expect(errors).toContainEqual({
      key: "defaultNotInPool",
      params: { alias: "kimi-k3" },
    });
  });

  it("flags pool keys that do not resolve in the [models] registry", () => {
    const errors = validateSubagentPool(
      pool({ defaultModel: "kimi-k2", models: { "kimi-k2": "K2", ghost: "?" } }),
      aliases
    );
    expect(errors).toContainEqual({
      key: "aliasNotInModels",
      params: { alias: "ghost" },
    });
    // the implicit single-entry default is checked against the registry too
    const implicit = validateSubagentPool(pool({ model: "ghost" }), aliases);
    expect(implicit).toContainEqual({
      key: "aliasNotInModels",
      params: { alias: "ghost" },
    });
  });
});

// ---------------------------------------------------------------------------
// [experimental] — flag registry (kimi-code 0.42.0) + write semantics
// ---------------------------------------------------------------------------

describe("experimental flag registry (kimi-code 2.10.1)", () => {
  it("mirrors the tui-stage flags", () => {
    expect(EXPERIMENTAL_FLAGS.map((f) => f.id)).toEqual([
      "wait_for",
      "notify_user",
      "tower",
      "read_media_merged",
      "prompt_prediction",
      "tui_dom",
    ]);
    const byId = (id: string) => EXPERIMENTAL_FLAGS.find((f) => f.id === id)!;
    expect(byId("wait_for").stage).toBe("experimental");
    expect(byId("notify_user").effectTiming).toBe("next-session");
    expect(byId("tower").effectTiming).toBe("restart");
    expect(byId("read_media_merged").stage).toBe("experimental");
    expect(byId("read_media_merged").effectTiming).toBe("next-session");
    expect(byId("prompt_prediction").stage).toBe("beta");
    expect(byId("prompt_prediction").envVar).toBe(
      "KIMI_CODE_EXPERIMENTAL_PROMPT_PREDICTION"
    );
    expect(byId("tui_dom").stage).toBe("beta");
    expect(byId("tui_dom").effectTiming).toBe("restart");
    expect(byId("tui_dom").envVar).toBe("KIMI_CODE_EXPERIMENTAL_TUI_DOM");
  });

  it("has no default-on flag any more", () => {
    for (const flag of EXPERIMENTAL_FLAGS) {
      expect(Object.hasOwn(flag, "defaultEnabled")).toBe(false);
    }
  });

  it("drops flags that no longer exist upstream", () => {
    for (const id of ["worktree", "auto_review", "tool-select", "subagent_fork"]) {
      expect(EXPERIMENTAL_FLAGS.some((f) => f.id === id)).toBe(false);
    }
  });

  it("lists desktop-only flags separately", () => {
    expect([...DESKTOP_ONLY_EXPERIMENTAL_FLAGS]).toEqual([
      "session_mentions",
      "sidebar_multi_tab",
      "context_inspector",
    ]);
  });
});

describe("resolveExperimentalFlag", () => {
  const waitFor = EXPERIMENTAL_FLAGS.find((f) => f.id === "wait_for")!;
  const prediction = EXPERIMENTAL_FLAGS.find((f) => f.id === "prompt_prediction")!;

  it("defaults to off when nothing is set", () => {
    expect(resolveExperimentalFlag({}, null, waitFor)).toEqual({
      on: false,
      locked: false,
      source: "default",
    });
  });

  it("honours an explicit config value in the cli bucket", () => {
    expect(
      resolveExperimentalFlag({ experimental: { cli: { wait_for: true } } }, null, waitFor)
    ).toEqual({ on: true, locked: false, source: "config" });
  });

  it("locks to the flag's own env var, on or off", () => {
    expect(
      resolveExperimentalFlag({}, { [waitFor.envVar]: "0" }, waitFor)
    ).toEqual({ on: false, locked: true, source: "env" });
    expect(
      resolveExperimentalFlag({}, { [waitFor.envVar]: "true" }, waitFor)
    ).toEqual({ on: true, locked: true, source: "env" });
  });

  it("does not let the master env turn on experimental-tier flags", () => {
    expect(
      resolveExperimentalFlag({}, { KIMI_CODE_EXPERIMENTAL_FLAG: "1" }, waitFor)
    ).toEqual({ on: false, locked: false, source: "default" });
  });

  it("forces beta-tier flags on while the beta master switch is on", () => {
    expect(
      resolveExperimentalFlag(
        { experimental: { cli: { prompt_prediction: false } } },
        { KIMI_CODE_EXPERIMENTAL_FLAG: "1" },
        prediction
      )
    ).toEqual({ on: true, locked: true, source: "beta" });
    expect(
      resolveExperimentalFlag({ experimental: { cli: { beta: true } } }, null, prediction)
    ).toEqual({ on: true, locked: true, source: "beta" });
  });

  it("keeps beta-tier flags configurable while the master switch is off", () => {
    expect(
      resolveExperimentalFlag({ experimental: { cli: { prompt_prediction: true } } }, null, prediction)
    ).toEqual({ on: true, locked: false, source: "config" });
  });
});

describe("experimental section buckets (kimi-code 2.9.0)", () => {
  it("reads flags from the cli bucket and ignores the desktop bucket", () => {
    const raw = {
      experimental: { cli: { wait_for: true }, desktop: { tower: true } },
    };
    expect(getExperimentalFlags(raw)).toEqual({ wait_for: true });
    expect(isExperimentalFlagSet(raw, "wait_for")).toBe(true);
    expect(isExperimentalFlagSet(raw, "tower")).toBe(false);
    expect(getExperimentalDesktopBucket(raw)).toEqual({ tower: true });
  });

  it("still reads a legacy flat section", () => {
    const raw = { experimental: { wait_for: true, notify_user: true } };
    expect(getExperimentalFlags(raw)).toEqual({
      wait_for: true,
      notify_user: true,
    });
  });

  it("never reports a bucket name as a flag", () => {
    expect(getExperimentalFlags({ experimental: { cli: false } })).toEqual({});
    expect(isExperimentalFlagSet({ experimental: { cli: false } }, "cli")).toBe(
      false
    );
  });

  it("writes into the cli bucket and preserves the desktop bucket", () => {
    const raw = {
      experimental: { cli: { wait_for: true }, desktop: { tower: true } },
    };
    const next = setExperimentalFlag(raw, "notify_user", true) as {
      experimental: Record<string, unknown>;
    };
    expect(next.experimental).toEqual({
      cli: { wait_for: true, notify_user: true },
      desktop: { tower: true },
    });
  });

  it("folds legacy flat keys into buckets the way upstream does", () => {
    const next = setExperimentalFlag(
      { experimental: { wait_for: true, notify_user: true } },
      "tower",
      true
    ) as { experimental: Record<string, unknown> };
    // Upstream folds the legacy flat booleans into both buckets
    // (`notify_user` → cli only), but a flag the CLI surface toggles is
    // written to the `cli` bucket only — the desktop bucket keeps the values
    // the fold derived from the legacy keys and is never written to by the
    // CLI (kimi-code 2.9.0 `apps/kimi-code/src/tui/commands/config.ts:860`
    // writes `{ experimental: { cli: bucket } }`).
    expect(next.experimental).toEqual({
      cli: { wait_for: true, notify_user: true, tower: true },
      desktop: { wait_for: true },
    });
  });

  it("repairs a scalar bucket instead of writing it back", () => {
    const next = setExperimentalFlag(
      { experimental: { cli: false } },
      "tower",
      true
    ) as { experimental: Record<string, unknown> };
    expect(next.experimental).toEqual({ cli: { tower: true } });
    expect(JSON.stringify(next)).not.toContain('"cli":false');
  });

  it("disabling deletes the key and drops empty buckets and the section", () => {
    const on = setExperimentalFlag({}, "tower", true) as {
      experimental: Record<string, unknown>;
    };
    expect(on.experimental).toEqual({ cli: { tower: true } });
    const off = setExperimentalFlag(on, "tower", false) as Record<string, unknown>;
    expect(off).not.toHaveProperty("experimental");
  });

  it("keeps unknown non-boolean keys", () => {
    const next = setExperimentalFlag(
      { experimental: { cli: { wait_for: true }, custom: "x" } },
      "tower",
      true
    ) as { experimental: Record<string, unknown> };
    expect(next.experimental).toEqual({
      cli: { wait_for: true, tower: true },
      custom: "x",
    });
  });

  it("reads and writes the beta master switch inside the cli bucket", () => {
    expect(getBetaMaster({})).toBeUndefined();
    expect(getBetaMaster({ experimental: { cli: { beta: true } } })).toBe(true);
    const on = setBetaMaster({}, true) as { experimental: Record<string, unknown> };
    expect(on.experimental).toEqual({ cli: { beta: true } });
    const off = setBetaMaster(on, undefined) as Record<string, unknown>;
    expect(off).not.toHaveProperty("experimental");
  });
});
