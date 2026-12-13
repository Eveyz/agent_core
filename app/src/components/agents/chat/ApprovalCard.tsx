import type { AgentConversationApprovalRequired } from "../../../features/agents/types";
import PermissionApprovalCard, { type ApprovalRespondOptions } from "../../chat/PermissionApprovalCard";

export interface ApprovalCardProps {
  approval: AgentConversationApprovalRequired;
  resolvingChoice?: string;
  agentName: string;
  onRespond: (
    approval: AgentConversationApprovalRequired,
    choice: string,
    options?: ApprovalRespondOptions,
  ) => void;
}

export function ApprovalCard({
  approval,
  resolvingChoice,
  agentName,
  onRespond,
}: ApprovalCardProps) {
  return (
    <PermissionApprovalCard
      promptId={approval.prompt_id}
      toolName={approval.tool_name || "tool"}
      toolInput={approval.tool_input}
      dangerLevel={approval.danger_level}
      explanation={approval.explanation || `${agentName} wants to use a tool.`}
      suggestedPrefixRule={approval.suggested_prefix_rule}
      suggestedExactRule={approval.suggested_exact_rule}
      riskFlags={approval.risk_flags}
      variant="agent"
      resolvingChoice={resolvingChoice}
      onRespond={(choice, options) => void onRespond(approval, choice, options)}
    />
  );
}
