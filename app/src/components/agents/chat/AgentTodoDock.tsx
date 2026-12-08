import { memo, useState } from "react";
import CheckCircleIcon from "lucide-react/dist/esm/icons/check-circle.mjs";
import CircleIcon from "lucide-react/dist/esm/icons/circle.mjs";
import LoaderIcon from "lucide-react/dist/esm/icons/loader.mjs";
import AlertCircleIcon from "lucide-react/dist/esm/icons/alert-circle.mjs";
import ChevronDownIcon from "lucide-react/dist/esm/icons/chevron-down.mjs";
import ChevronRightIcon from "lucide-react/dist/esm/icons/chevron-right.mjs";
import type { TurnBlock } from "../../../features/chat/types";
import { parseTodoResult, type ParsedTodoResult } from "../../chat/ToolBlockUI";
import type { ConversationRenderItem, LiveConversationTurn } from "../conversationTurns";

export interface ActiveAgentTodo {
  plan: ParsedTodoResult;
  agentId?: string;
}

function findLatestTodoInBlocks(blocks?: TurnBlock[]): ParsedTodoResult | "cleared" | null {
  if (!blocks || blocks.length === 0) return null;
  for (let i = blocks.length - 1; i >= 0; i -= 1) {
    const block = blocks[i];
    if (
      block.type !== "tool" ||
      block.is_error ||
      !block.result ||
      (block.name !== "todo_write" && block.name !== "todo_update" && block.name !== "todo_read")
    ) {
      continue;
    }
    if (block.result.trim().startsWith("No todo items.")) {
      return "cleared";
    }
    const parsed = parseTodoResult(block.result);
    if (parsed) return parsed;
  }
  return null;
}

/**
 * Extract the newest active (incomplete) todo plan from live or recent persisted
 * turns since the latest user prompt, matching Normal Chat's docked TodoPanel.
 */
export function extractLatestActiveTodo(args: {
  liveTurn: LiveConversationTurn | null;
  parallelLiveTurns: LiveConversationTurn[];
  visibleFinishedLiveTurns: LiveConversationTurn[];
  conversationItems: ConversationRenderItem[];
}): ActiveAgentTodo | null {
  const { liveTurn, parallelLiveTurns, visibleFinishedLiveTurns, conversationItems } = args;

  const liveCandidates: Array<{ blocks?: TurnBlock[]; agentId?: string }> = [];
  if (liveTurn) liveCandidates.push({ blocks: liveTurn.blocks, agentId: liveTurn.agentId });
  for (let i = parallelLiveTurns.length - 1; i >= 0; i -= 1) {
    liveCandidates.push({
      blocks: parallelLiveTurns[i].blocks,
      agentId: parallelLiveTurns[i].agentId,
    });
  }
  for (let i = visibleFinishedLiveTurns.length - 1; i >= 0; i -= 1) {
    liveCandidates.push({
      blocks: visibleFinishedLiveTurns[i].blocks,
      agentId: visibleFinishedLiveTurns[i].agentId,
    });
  }

  for (const candidate of liveCandidates) {
    const hit = findLatestTodoInBlocks(candidate.blocks);
    if (hit === "cleared") return null;
    if (hit) {
      return hit.completedCount < hit.totalCount
        ? { plan: hit, agentId: candidate.agentId }
        : null;
    }
  }

  for (let i = conversationItems.length - 1; i >= 0; i -= 1) {
    const item = conversationItems[i];
    if (item.type === "user") break;
    if (item.type !== "turn") continue;
    const hit = findLatestTodoInBlocks(item.entry.blocks);
    if (hit === "cleared") return null;
    if (hit) {
      return hit.completedCount < hit.totalCount
        ? { plan: hit, agentId: item.agentId }
        : null;
    }
  }

  return null;
}

function todoStatusIcon(status: string) {
  switch (status) {
    case "completed":
      return <CheckCircleIcon size={14} className="todo-icon todo-icon-completed" />;
    case "in_progress":
      return <LoaderIcon size={14} className="todo-icon todo-icon-in-progress" />;
    case "blocked":
      return <AlertCircleIcon size={14} className="todo-icon todo-icon-blocked" />;
    default:
      return <CircleIcon size={14} className="todo-icon todo-icon-pending" />;
  }
}

export const AgentTodoDock = memo(function AgentTodoDock({
  todo,
  speakerName,
}: {
  todo: ActiveAgentTodo | null;
  speakerName?: string;
}) {
  const [collapsed, setCollapsed] = useState(true);

  if (!todo) return null;

  const { plan } = todo;
  const pct = plan.totalCount ? Math.round((plan.completedCount / plan.totalCount) * 100) : 0;

  return (
    <div className="agent-conversation-todo-dock" data-testid="agent-todo-dock">
      <div className="todo-panel">
        <button
          type="button"
          className="todo-header agent-todo-header-btn"
          onClick={() => setCollapsed((v) => !v)}
          aria-expanded={!collapsed}
          style={{ marginBottom: collapsed ? 0 : 8 }}
        >
          <span className="todo-title-group">
            {collapsed ? (
              <ChevronRightIcon size={14} style={{ color: "var(--text-dim)" }} />
            ) : (
              <ChevronDownIcon size={14} style={{ color: "var(--text-dim)" }} />
            )}
            <span className="todo-title">
              {speakerName ? `Plan · ${speakerName}` : "Current Plan"}
            </span>
          </span>
          <span className="todo-progress-text">
            {plan.completedCount}/{plan.totalCount}
          </span>
        </button>

        {!collapsed && (
          <>
            <div className="todo-progress-bar">
              <div className="todo-progress-fill" style={{ width: `${pct}%` }} />
            </div>
            <ul className="todo-list">
              {plan.items.map((item) => (
                <li key={item.id} className={`todo-item todo-item-${item.status}`}>
                  {todoStatusIcon(item.status)}
                  <span className="todo-desc">{item.description}</span>
                </li>
              ))}
            </ul>
          </>
        )}
      </div>
    </div>
  );
});
