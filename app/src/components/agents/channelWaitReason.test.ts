import { describe, expect, it } from "vitest";
import { channelWaitLabel } from "./channelWaitReason";
import { channelWorkStatus } from "./channelWorkStatus";
import { foldPassedTurns } from "./conversationTurns";

describe("channelWaitLabel", () => {
  it("covers waiting input, queue, and interrupted runs", () => {
    expect(channelWaitLabel("waiting_input")).toBe("Waiting for input");
    expect(channelWaitLabel("queued_behind_run")).toBe("Queued behind channel run");
    expect(channelWaitLabel("waiting_agent")).toBe("Waiting for agent");
    expect(channelWaitLabel("run_failed")).toBe("Run interrupted");
  });
});

describe("channelWorkStatus", () => {
  it("shows the running speaker and who is waiting", () => {
    const nameOf = (id: string) => (id === "coder" ? "Coder" : "Debugger");
    expect(channelWorkStatus(
      [
        { agent_id: "coder", status: "running" },
        { agent_id: "debugger", status: "queued" },
      ],
      nameOf,
    )).toBe("Coder · Working · Debugger waiting");
    expect(channelWorkStatus(
      [
        { agent_id: "coder", status: "completed" },
        { agent_id: "debugger", status: "queued" },
      ],
      nameOf,
    )).toBe("Debugger · Waiting for Coder");
  });
});

describe("foldPassedTurns", () => {
  it("folds passed speakers without covering replies", () => {
    expect(foldPassedTurns([
      { agent_id: "coder", status: "completed" },
      { agent_id: "reviewer", status: "passed" },
      { agent_id: "debugger", status: "passed" },
    ])).toEqual({ count: 2, names: ["reviewer", "debugger"] });
  });
});
