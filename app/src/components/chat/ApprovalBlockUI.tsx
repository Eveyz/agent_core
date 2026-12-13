import { useState, memo, useCallback } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useStore } from 'react-redux';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import { toolApprovalResponded } from '../../features/chat/chatSlice';
import type { RootState } from '../../store';
import type { ApprovalBlock } from './turnHelpers';
import PermissionApprovalCard, { type ApprovalRespondOptions } from './PermissionApprovalCard';

const APPROVAL_LABELS: Record<string, string> = {
  deny: 'Denied (once)',
  deny_with_feedback: 'Denied (with guidance)',
  deny_persistent: 'Denied (always)',
  allow_once: 'Allowed (once)',
  allow_session: 'Allowed (session)',
  allow_for_15m: 'Allowed (15m)',
  allow_project: 'Allowed (project)',
  allow_persistent: 'Allowed (always)',
};

const ApprovalBlockUI = memo(function ApprovalBlockUI({
  block,
  isOverlay = false,
  queueIndex = 0,
  queueTotal = 1,
  onQueueNavigate,
}: {
  block: ApprovalBlock;
  isOverlay?: boolean;
  queueIndex?: number;
  queueTotal?: number;
  onQueueNavigate?: (nextIndex: number) => void;
}) {
  const dispatch = useAppDispatch();
  const store = useStore<RootState>();
  const [chosenAction, setChosenAction] = useState<string | null>(null);

  const promptId = block.prompt_id ?? '';
  const handleRespond = useCallback(
    async (choice: string, options?: ApprovalRespondOptions) => {
      setChosenAction(choice);
      const sessionId = store.getState().project.activeSessionId;
      if (!sessionId) return;
      const runId = store.getState().chat.runId[sessionId];
      if (!runId) return;
      dispatch(toolApprovalResponded({ sessionId, promptId, approved: !choice.startsWith('deny') }));
      try {
        const payload: Record<string, unknown> = { runId, promptId, choice };
        if (options?.feedback !== undefined) payload.feedback = options.feedback;
        if (options?.usePrefix !== undefined) payload.usePrefix = options.usePrefix;
        await invoke('approve_tool', payload);
      } catch (e) {
        console.error('Failed to approve tool', e);
      }
    },
    [dispatch, promptId, store],
  );

  const isResolved = block.status === 'approved' || block.status === 'denied';
  const normalizedDanger = (block.danger_level ?? '').trim().toLowerCase();
  const statusLabel = chosenAction
    ? APPROVAL_LABELS[chosenAction] ?? (block.status === 'approved' ? 'Approved' : 'Denied')
    : block.status === 'approved'
    ? 'Approved'
    : block.status === 'denied'
    ? 'Denied'
    : '';

  if (isResolved) {
    return (
      <div className="approval-block approval-resolved">
        <div className="approval-header">
          <span className="approval-title">{block.tool_name}</span>
          {block.danger_level ? (
            <span className={`danger-badge danger-${normalizedDanger}`}>{block.danger_level}</span>
          ) : null}
          <span
            className={`approval-status-badge ${
              block.status === 'approved' ? 'status-approved' : 'status-denied'
            }`}
          >
            {statusLabel}
          </span>
        </div>
      </div>
    );
  }

  return (
    <PermissionApprovalCard
      promptId={promptId}
      toolName={block.tool_name}
      toolInput={block.tool_input}
      dangerLevel={block.danger_level}
      explanation={block.explanation}
      suggestedPrefixRule={block.suggested_prefix_rule}
      suggestedExactRule={block.suggested_exact_rule}
      riskFlags={block.risk_flags}
      subagentLabel={block.subagent_name}
      isOverlay={isOverlay}
      variant="chat"
      queueIndex={queueIndex}
      queueTotal={queueTotal}
      onQueueNavigate={onQueueNavigate}
      onRespond={handleRespond}
    />
  );
});

export default ApprovalBlockUI;
