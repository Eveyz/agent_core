import { describe, expect, it } from "vitest";
import {
  agentMonogram,
  cleanSidebarPreview,
  resolveAgentColor,
  shortModelLabel,
} from "./agentIdentity";

describe("agentAvatar helpers", () => {
  it("computes crisp monograms for CJK, multi-word, and single-word names", () => {
    expect(agentMonogram("差评分析师")).toBe("差");
    expect(agentMonogram("深圳和香港天气查询")).toBe("深");
    expect(agentMonogram("Filings Analyst")).toBe("FA");
    expect(agentMonogram("Earnings Analyst")).toBe("EA");
    expect(agentMonogram("coder")).toBe("C");
    expect(agentMonogram("Debugger")).toBe("D");
    expect(agentMonogram("   ")).toBe("A");
  });

  it("assigns deterministic distinct colors when explicit color is empty", () => {
    const c1 = resolveAgentColor("coder");
    const c2 = resolveAgentColor("coder", "");
    expect(c1).toBe(c2);
    expect(resolveAgentColor("coder", "#ff0000")).toBe("#ff0000");
    const unique = new Set(
      ["coder", "Debugger", "Writer", "Router", "Coordinator", "Filings Analyst"].map((n) =>
        resolveAgentColor(n),
      ),
    );
    expect(unique.size).toBeGreaterThanOrEqual(4);
  });

  it("strips closed and unclosed <think> tags from sidebar previews", () => {
    expect(cleanSidebarPreview("<think>The search results show many</think>Here is the summary.")).toBe(
      "Here is the summary.",
    );
    expect(cleanSidebarPreview("<think>The read_file tried to read from disk...")).toBe("");
    expect(cleanSidebarPreview("   Normal   reply\nwith lines   ", 20)).toBe("Normal reply with l…");
  });

  it("strips inline Markdown syntax from sidebar previews without breaking snake_case", () => {
    expect(cleanSidebarPreview("你好！我是**差评分析师**，专注评论洞察")).toBe(
      "你好！我是差评分析师，专注评论洞察",
    );
    expect(cleanSidebarPreview("我是这个频道的 **coder / 实施工程师**")).toBe(
      "我是这个频道的 coder / 实施工程师",
    );
    expect(cleanSidebarPreview("## Summary\n- Fixed `foo_bar_baz` via [PR #12](https://example.com)")).toBe(
      "Summary Fixed foo_bar_baz via PR #12",
    );
  });

  it("extracts concise model tail", () => {
    expect(shortModelLabel("nividia/nvidia/nemotron-3.5-lightning-30b-a3b")).toBe(
      "nemotron-3.5-lightning-30b-a3b",
    );
    expect(shortModelLabel("")).toBe("Default model");
  });
});
