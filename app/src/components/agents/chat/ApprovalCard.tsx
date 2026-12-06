import type { AgentConversationApprovalRequired } from "../../../features/agents/types";

export interface ApprovalCardProps {
  approval: AgentConversationApprovalRequired;
  resolvingChoice?: string;
  agentName: string;
  onRespond: (approval: AgentConversationApprovalRequired, choice: string) => void;
}

export function ApprovalCard({
  approval,
  resolvingChoice,
  agentName,
  onRespond,
}: ApprovalCardProps) {
  const approvalKey = `${approval.turn_id}:${approval.prompt_id}`;

  return (
    <div className="agent-approval-card" key={approvalKey} aria-busy={Boolean(resolvingChoice)}>
      <div className="agent-approval-header">
        <strong>Approval Required: {approval.tool_name || "tool"}</strong>
        {approval.danger_level && (
          <span className={`danger-badge danger-${approval.danger_level}`}>
            {approval.danger_level}
          </span>
        )}
      </div>
      <p>{approval.explanation || `${agentName} wants to use a tool.`}</p>
      <pre>
        {typeof approval.tool_input === "string"
          ? approval.tool_input
          : JSON.stringify(approval.tool_input ?? {}, null, 2)}
      </pre>
      <div className="agent-approval-actions">
        <button
          className="btn-deny"
          disabled={Boolean(resolvingChoice)}
          aria-pressed={resolvingChoice === "deny"}
          onClick={() => void onRespond(approval, "deny")}
        >
          Deny Once
        </button>
        <button
          className="btn-allow"
          disabled={Boolean(resolvingChoice)}
          aria-pressed={resolvingChoice === "allow_once"}
          onClick={() => void onRespond(approval, "allow_once")}
        >
          Allow Once
        </button>
        <button
          className="btn-allow"
          disabled={Boolean(resolvingChoice)}
          aria-pressed={resolvingChoice === "allow_session"}
          onClick={() => void onRespond(approval, "allow_session")}
        >
          Allow for this run
        </button>
      </div>
      {resolvingChoice && <small className="agent-approval-resolving">Applying your choice…</small>}
    </div>
  );
}
