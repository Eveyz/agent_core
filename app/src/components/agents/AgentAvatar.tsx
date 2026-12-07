import type { CSSProperties } from "react";
import { agentMonogram, resolveAgentColor } from "./agentIdentity";

export type AvatarSize = "xs" | "sm" | "md" | "lg";

export function AgentMonogram({
  name,
  color,
  size = "sm",
  working = false,
  className = "",
}: {
  name: string;
  color?: string | null;
  size?: AvatarSize;
  working?: boolean;
  className?: string;
}) {
  const resolved = resolveAgentColor(name, color);
  const label = agentMonogram(name);
  return (
    <span
      className={`agent-monogram agent-monogram--${size}${working ? " is-working" : ""}${className ? ` ${className}` : ""}`}
      style={{ "--agent-color": resolved } as CSSProperties}
      aria-hidden="true"
    >
      <span className="agent-monogram-glyph">{label}</span>
      {working && <span className="agent-monogram-pulse agent-presence-dot working" />}
    </span>
  );
}

export function ChannelMark({
  size = "sm",
  working = false,
  className = "",
}: {
  size?: AvatarSize;
  working?: boolean;
  className?: string;
}) {
  return (
    <span
      className={`channel-mark channel-mark--${size}${working ? " is-working" : ""}${className ? ` ${className}` : ""}`}
      aria-hidden="true"
    >
      <span className="channel-mark-hash">#</span>
      {working && <span className="agent-monogram-pulse agent-presence-dot working" />}
    </span>
  );
}
