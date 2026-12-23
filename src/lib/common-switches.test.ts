import { describe, expect, it } from "vitest";
import {
  DEFAULT_PERMISSION_MODE,
  PERMISSION_MODES,
  TOKEN_COUNTING_STRATEGIES,
  getMcpDefaultDeferred,
  getPermissionMode,
  getTokenCountingStrategy,
  getTopLevelSwitch,
  isMcpDefaultDeferredSet,
  isPermissionModeSet,
  isTopLevelSwitchSet,
  setMcpDefaultDeferred,
  setPermissionMode,
  setTokenCountingStrategy,
  setTopLevelSwitch,
} from "./common-switches";

describe("top-level switches", () => {
  it("reads the upstream default when the key is absent or not boolean", () => {
    expect(getTopLevelSwitch({}, "telemetry")).toBe(true);
    expect(getTopLevelSwitch({ telemetry: "no" }, "telemetry")).toBe(true);
    expect(getTopLevelSwitch({}, "default_plan_mode")).toBe(false);
    expect(getTopLevelSwitch({}, "cloud_instructions")).toBe(true);
    expect(isTopLevelSwitchSet({}, "telemetry")).toBe(false);
    expect(isTopLevelSwitchSet({ telemetry: false }, "telemetry")).toBe(true);
  });

  it("writes a non-default value and removes a default-equal one", () => {
    const off = setTopLevelSwitch({}, "telemetry", false) as Record<string, unknown>;
    expect(off.telemetry).toBe(false);
    expect(setTopLevelSwitch(off, "telemetry", true)).toEqual({});
    const on = setTopLevelSwitch({}, "default_plan_mode", true) as Record<string, unknown>;
    expect(on.default_plan_mode).toBe(true);
    expect(setTopLevelSwitch(on, "default_plan_mode", false)).toEqual({});
    const cloudOff = setTopLevelSwitch({}, "cloud_instructions", false) as Record<string, unknown>;
    expect(cloudOff.cloud_instructions).toBe(false);
    expect(setTopLevelSwitch(cloudOff, "cloud_instructions", true)).toEqual({});
  });

  it("leaves the input untouched and keeps sibling keys", () => {
    const raw = { telemetry: true, other: 1 };
    const next = setTopLevelSwitch(raw, "merge_all_available_skills", false) as Record<
      string,
      unknown
    >;
    expect(next).toEqual({ telemetry: true, other: 1, merge_all_available_skills: false });
    expect(raw).toEqual({ telemetry: true, other: 1 });
  });
});

describe("default_permission_mode", () => {
  it("defaults to manual and treats unknown values as unset for display", () => {
    expect(getPermissionMode({})).toBe(DEFAULT_PERMISSION_MODE);
    expect(getPermissionMode({ default_permission_mode: "bogus" })).toBe("manual");
    expect(isPermissionModeSet({ default_permission_mode: "bogus" })).toBe(true);
    for (const mode of PERMISSION_MODES) {
      expect(getPermissionMode({ default_permission_mode: mode })).toBe(mode);
    }
  });

  it("manual removes the key, other modes are written", () => {
    const yolo = setPermissionMode({}, "yolo") as Record<string, unknown>;
    expect(yolo.default_permission_mode).toBe("yolo");
    expect(setPermissionMode(yolo, "manual")).toEqual({});
  });
});

describe("[mcp] default_deferred", () => {
  it("defaults to true and keeps the other mcp keys", () => {
    expect(getMcpDefaultDeferred({})).toBe(true);
    expect(getMcpDefaultDeferred({ mcp: { reconnect_initial_delay_ms: 7000 } })).toBe(true);
    const next = setMcpDefaultDeferred(
      { mcp: { reconnect_initial_delay_ms: 7000 } },
      false
    ) as { mcp: Record<string, unknown> };
    expect(next.mcp).toEqual({ reconnect_initial_delay_ms: 7000, default_deferred: false });
    expect(isMcpDefaultDeferredSet({ mcp: { reconnect_initial_delay_ms: 7000 } })).toBe(false);
    expect(isMcpDefaultDeferredSet({ mcp: { default_deferred: true } })).toBe(true);
  });

  it("true removes the key and drops an emptied section", () => {
    expect(setMcpDefaultDeferred({ mcp: { default_deferred: false } }, true)).toEqual({});
  });
});

describe("[token_counting] strategy", () => {
  it("defaults to measured+estimated and treats unknown values as unset for display", () => {
    expect(getTokenCountingStrategy({})).toBe("measured+estimated");
    expect(getTokenCountingStrategy({ token_counting: { strategy: "bogus" } })).toBe(
      "measured+estimated"
    );
    for (const strategy of TOKEN_COUNTING_STRATEGIES) {
      expect(getTokenCountingStrategy({ token_counting: { strategy } })).toBe(strategy);
    }
  });

  it("the default removes the key and drops an emptied section", () => {
    const measured = setTokenCountingStrategy({}, "measured") as {
      token_counting: Record<string, unknown>;
    };
    expect(measured.token_counting).toEqual({ strategy: "measured" });
    expect(setTokenCountingStrategy(measured, "measured+estimated")).toEqual({});
  });
});
