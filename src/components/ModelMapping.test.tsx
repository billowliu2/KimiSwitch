import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { I18nProvider } from "../i18n";
import type { Model, Provider } from "../types";
import { ModelMapping } from "./ProviderEdit";

const provider: Provider = {
  name: "minimax-token",
  provider_type: "openai",
  base_url: "https://example.com/v1",
  api_key: null,
  env: {},
};

const model: Model = {
  alias: "minimax-token/MiniMax-M3",
  provider: "minimax-token",
  model: "MiniMax-M3",
  aliases: ["fast"],
  max_context_size: 512000,
  display_name: "MiniMax-M3",
  capabilities: ["thinking", "image_in"],
  raw_other: { max_output_size: 512000, default_effort: "high" },
};

function renderTable() {
  return renderToStaticMarkup(
    <I18nProvider>
      <ModelMapping
        agent="kimi_code"
        provider={provider}
        models={[model]}
        defaultModel={model.alias}
        onModelChange={() => {}}
        onModelDelete={() => {}}
        onModelAdd={() => {}}
        onBulkAdd={() => {}}
        onSetDefault={() => {}}
      />
    </I18nProvider>,
  );
}

describe("ModelMapping table", () => {
  beforeEach(() => {
    vi.stubGlobal("localStorage", {
      getItem: () => "zh",
      setItem: () => {},
    });
    vi.stubGlobal("navigator", { language: "zh-CN" });
  });

  it("keeps display name as the only name field and hides redundant columns", () => {
    const html = renderTable();

    expect(html).toContain("显示名称");
    expect(html).toContain("实际请求模型");
    expect(html).not.toContain(">供应商</th>");
    expect(html).not.toContain(">别名</th>");
    expect(html).not.toContain("逗号分隔");
    expect(html).not.toContain('value="fast"');
  });

  it("restores the previous compact table layout", () => {
    const html = renderTable();

    expect(html).toContain('<table class="w-full min-w-[760px] text-sm">');
    expect(html).toContain("图像输入");
  });
});
