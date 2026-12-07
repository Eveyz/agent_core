import { memo } from "react";
import ZapIcon from "lucide-react/dist/esm/icons/zap.mjs";
import CheckCircleIcon from "lucide-react/dist/esm/icons/circle-check.mjs";
import { AgentTurnUI } from "../chat/AgentTurn";
import { AssistantMarkdownContent } from "../chat/AssistantMarkdownContent";
import { ElapsedTime } from "../chat/ProcessingTimer";
import type { ChatEntry } from "../../features/chat/types";
import { stripContextStatus } from "../../utils/chatUtils";
import { AgentMonogram } from "./AgentAvatar";
import { resolveAgentColor } from "./agentIdentity";

export const AgentTurnFrame = memo(function AgentTurnFrame({
  name,
  working,
  entry,
  color,
  error,
  isGroupStart = true,
}: {
  name: string;
  working: boolean;
  entry: ChatEntry;
  color?: string;
  error?: string;
  isGroupStart?: boolean;
}) {
  const resolvedColor = resolveAgentColor(name, color);
  return (
    <div
      className={`agent-assistant-turn${error ? " has-error" : ""}${isGroupStart ? "" : " continued"}`}
      data-group-start={isGroupStart || undefined}
      data-role="assistant"
      style={{ "--current-agent-color": resolvedColor } as React.CSSProperties}
    >
      <div
        className={`agent-turn-avatar${working ? " working" : ""}`}
        aria-hidden={!isGroupStart && !working}
      >
        {(isGroupStart || working) ? (
          <AgentMonogram name={name} color={resolvedColor} size="md" working={working} />
        ) : null}
      </div>
      <div className="agent-turn-content">
        {(isGroupStart || working || error) ? (
          <div className="agent-turn-meta">
            {isGroupStart ? <div className="agent-turn-author">{name}</div> : null}
            {working && (
              <div className="agent-turn-status" data-testid="agent-turn-status">
                Working
                {entry.startTime ? (
                  <>
                    <span aria-hidden="true"> · </span>
                    <ElapsedTime startTime={entry.startTime} endTime={entry.endTime} />
                  </>
                ) : null}
              </div>
            )}
            {error && <div className="agent-turn-error">{error}</div>}
          </div>
        ) : null}
        {(entry.blocks?.length ?? 0) > 0 && (
          <AgentTurnUI entry={entry} variant="conversation" />
        )}
      </div>
    </div>
  );
});

export const PeerMessageCard = memo(function PeerMessageCard({
  senderName,
  senderColor,
  content,
  kind,
  priority,
  status,
  pending = false,
}: {
  senderName: string;
  senderColor?: string;
  content: string;
  kind: "message" | "reply";
  priority: boolean;
  status?: string | null;
  pending?: boolean;
}) {
  return (
    <div className={`agent-protocol-event${pending ? " pending" : ""}`}>
      <div className="agent-protocol-avatar">
        <AgentMonogram name={senderName} color={senderColor} size="md" />
      </div>
      <div className="agent-protocol-body">
        <div className="agent-peer-message-label">
          <span>{kind === "reply" ? "Reply" : "Message"} from {senderName}</span>
          {priority && <span className="agent-protocol-priority"><ZapIcon size={11} /> Priority</span>}
        </div>
        <div className="agent-peer-message-content">
          <AssistantMarkdownContent
            className="assistant-msg agent-peer-markdown"
            content={stripContextStatus(content)}
          />
        </div>
        {status && <div className="agent-protocol-status">{status}</div>}
      </div>
    </div>
  );
});

export const ReplyReceipt = memo(function ReplyReceipt({
  fromName,
  toName,
  status,
}: {
  fromName: string;
  toName?: string;
  status?: string | null;
}) {
  return (
    <div className="agent-reply-receipt-row">
      <div className="agent-reply-receipt">
        <CheckCircleIcon size={13} />
        <span>
          {fromName} replied to {toName || "the requesting agent"}
        </span>
        {status && <small>· {status}</small>}
      </div>
    </div>
  );
});

export const ChannelEntryCard = memo(function ChannelEntryCard({
  kind,
  title,
  body,
}: {
  kind: "delegation" | "approval" | "input";
  title: string;
  body: string;
}) {
  const label = kind === "delegation" ? "Delegated" : kind === "approval" ? "Approval" : "Input";
  return (
    <div className={`agent-channel-card kind-${kind}`}>
      <strong>{label}: {title}</strong>
      {body ? <p>{body}</p> : null}
    </div>
  );
});
