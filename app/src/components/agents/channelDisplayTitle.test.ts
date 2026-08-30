import { describe, expect, it } from "vitest";
import { channelDisplayTitle } from "./channelDisplayTitle";

const agents = new Map([["coder", { name: "Coder" }]]);

describe("channelDisplayTitle", () => {
  it("shows the live agent name for a Direct chat whose title is a UUID", () => {
    expect(
      channelDisplayTitle(
        {
          title: "03b4546f-aabc-4486-82b8-aaaaaaaaaaaa",
          is_direct: true,
          lead_agent_id: "coder",
          channel_id: "03b4546f-aabc-4486-82b8-aaaaaaaaaaaa",
        },
        agents,
      ),
    ).toBe("Coder");
  });

  it("keeps a Team channel's real title", () => {
    expect(
      channelDisplayTitle(
        {
          title: "coding team",
          is_direct: false,
          lead_agent_id: "coder",
          channel_id: "team-1",
        },
        agents,
      ),
    ).toBe("coding team");
  });
});
