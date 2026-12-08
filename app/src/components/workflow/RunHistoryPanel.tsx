import { memo } from 'react';
import CheckCircleIcon from 'lucide-react/dist/esm/icons/check-circle.mjs';
import XCircleIcon from 'lucide-react/dist/esm/icons/x-circle.mjs';
import ClockIcon from 'lucide-react/dist/esm/icons/clock.mjs';
import LoaderIcon from 'lucide-react/dist/esm/icons/loader-2.mjs';
import RefreshCwIcon from 'lucide-react/dist/esm/icons/refresh-cw.mjs';
import SendIcon from 'lucide-react/dist/esm/icons/send.mjs';
import { useAppSelector } from '../../hooks/useAppDispatch';
import type { WorkflowLibraryEntry } from '../../features/workflow/types';

interface RunHistoryPanelProps {
  entry: WorkflowLibraryEntry;
  onRefresh: () => void;
  onSelectRun: (runId: string) => void;
  onContinueInChat?: (entry: WorkflowLibraryEntry) => void;
}

export const RunHistoryPanel = memo(function RunHistoryPanel({
  entry,
  onRefresh,
  onSelectRun,
  onContinueInChat,
}: RunHistoryPanelProps) {
  const runs = useAppSelector((s) => s.workflow.runs);
  const revisions = useAppSelector((s) => s.workflow.revisions);
  const activeRunId = useAppSelector((s) => s.workflow.activeRunId);
  return (
    <div className="wf-panel-inner">
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
        }}
      >
        <span className="wf-hub-section-title">Run History ({runs.length})</span>
        <button
          type="button"
          className="wf-icon-btn"
          aria-label="Refresh history"
          title="Refresh history"
          onClick={onRefresh}
        >
          <RefreshCwIcon size={13} aria-hidden="true" />
        </button>
      </div>

      {runs.length === 0 ? (
        <div className="wf-help">No runs recorded for this workflow yet.</div>
      ) : (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
          {runs.map((run) => {
            const isSelected = run.run_id === activeRunId;
            return (
              <button
                key={run.run_id}
                type="button"
                className="wf-subcard"
                style={{
                  textAlign: 'left',
                  cursor: 'pointer',
                  borderColor: isSelected ? 'var(--accent)' : undefined,
                  background: isSelected ? 'var(--accent-subtle)' : undefined,
                }}
                onClick={() => onSelectRun(run.run_id)}
              >
                <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                  {run.status === 'succeeded' && (
                    <CheckCircleIcon size={13} color="var(--success)" aria-hidden="true" />
                  )}
                  {(run.status === 'failed' || run.status === 'needs_attention') && (
                    <XCircleIcon size={13} color="var(--danger)" aria-hidden="true" />
                  )}
                  {run.status === 'running' && (
                    <LoaderIcon size={13} className="wf-spin" color="var(--warning)" aria-hidden="true" />
                  )}
                  {run.status !== 'succeeded' &&
                    run.status !== 'failed' &&
                    run.status !== 'needs_attention' &&
                    run.status !== 'running' && (
                      <ClockIcon size={13} color="var(--text-tertiary)" aria-hidden="true" />
                    )}
                  <strong style={{ fontSize: 12, textTransform: 'capitalize' }}>
                    {run.status}
                  </strong>
                  <span className="wf-badge" style={{ marginLeft: 'auto' }}>
                    {run.trigger || 'workflow'}
                  </span>
                </div>
                <div className="wf-help">
                  {new Date(run.created_at).toLocaleString()}
                </div>
                {run.failed_nodes.length > 0 && (
                  <div style={{ fontSize: 11, color: 'var(--danger)' }}>
                    Failed: {run.failed_nodes.join(', ')}
                  </div>
                )}
              </button>
            );
          })}
        </div>
      )}

      <div style={{ marginTop: 8 }}>
        <div className="wf-hub-section-title" style={{ marginBottom: 8 }}>
          Published Revisions ({revisions.length})
        </div>
        {revisions.length === 0 ? (
          <div className="wf-help">
            Not published yet. Publish from the toolbar to freeze an immutable revision for{' '}
            <code>@workflow</code> chat invocations.
          </div>
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
            {revisions.map((rev) => (
              <div key={rev.revision_id} className="wf-subcard">
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                  }}
                >
                  <strong style={{ fontSize: 12 }}>Revision r{rev.revision_number}</strong>
                  <code style={{ fontSize: 10, color: 'var(--text-tertiary)' }}>
                    {rev.program_hash.slice(0, 12)}
                  </code>
                </div>
                <div className="wf-help">
                  Published {new Date(rev.published_at).toLocaleString()}
                </div>
              </div>
            ))}
          </div>
        )}
        {onContinueInChat && entry.latest_revision && (
          <button
            type="button"
            className="wf-toolbar-btn"
            style={{ width: '100%', justifyContent: 'center', marginTop: 10 }}
            onClick={() => onContinueInChat(entry)}
          >
            <SendIcon size={13} aria-hidden="true" />
            Use in Chat
          </button>
        )}
      </div>
    </div>
  );
});
