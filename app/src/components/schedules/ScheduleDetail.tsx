import { memo, useState } from 'react';
import PlayIcon from 'lucide-react/dist/esm/icons/play.mjs';
import SquareIcon from 'lucide-react/dist/esm/icons/square.mjs';
import PauseIcon from 'lucide-react/dist/esm/icons/pause.mjs';
import PencilIcon from 'lucide-react/dist/esm/icons/pencil.mjs';
import CopyIcon from 'lucide-react/dist/esm/icons/copy.mjs';
import TrashIcon from 'lucide-react/dist/esm/icons/trash-2.mjs';
import ExternalLinkIcon from 'lucide-react/dist/esm/icons/external-link.mjs';
import MessageSquareIcon from 'lucide-react/dist/esm/icons/message-square.mjs';
import CalendarIcon from 'lucide-react/dist/esm/icons/calendar.mjs';
import RefreshCwIcon from 'lucide-react/dist/esm/icons/refresh-cw.mjs';
import ShieldCheckIcon from 'lucide-react/dist/esm/icons/shield-check.mjs';
import CheckCircleIcon from 'lucide-react/dist/esm/icons/check-circle-2.mjs';
import AlertCircleIcon from 'lucide-react/dist/esm/icons/alert-circle.mjs';
import ClockIcon from 'lucide-react/dist/esm/icons/clock.mjs';
import type {
  CronJobRun,
  CronJobView,
} from '../../features/schedules/schedulesSlice';
import type { Project } from '../../features/project/projectSlice';
import {
  formatDurationMs,
  formatLocalDateTime,
  normalizeTargetType,
  permissionProfileLabel,
  targetTypeLabel,
} from './scheduleUtils';
import { RelativeTime } from './RelativeTime';

interface ScheduleDetailProps {
  job: CronJobView;
  runs: CronJobRun[];
  runsLoading: boolean;
  projects: Project[];
  onRunNow: (jobId: string) => void;
  onCancelRun: (jobId: string, runId: string) => void;
  onToggle: (jobId: string, enabled: boolean) => void;
  onEdit: (jobId: string) => void;
  onDuplicate: (jobId: string) => void;
  onDelete: (jobId: string) => void;
  onRefreshRuns: (jobId: string) => void;
  onOpenTaskChat?: (jobId: string) => void;
  onOpenSession?: (sessionId: string, projectId: string | null) => void;
}

export const ScheduleDetail = memo(function ScheduleDetail({
  job,
  runs,
  runsLoading,
  projects,
  onRunNow,
  onCancelRun,
  onToggle,
  onEdit,
  onDuplicate,
  onDelete,
  onRefreshRuns,
  onOpenTaskChat,
  onOpenSession,
}: ScheduleDetailProps) {
  const [confirmingDelete, setConfirmingDelete] = useState(false);

  const isRunning = job.active_run_count > 0;
  const activeRunId = job.active_run_ids[0] ?? null;
  const targetNorm = normalizeTargetType(job.target_type);
  const projectName =
    job.project && job.project !== '__adhoc_chat__'
      ? projects.find((p) => p.id === job.project)?.name ?? job.project
      : 'Ad-hoc Chat Workspace';

  return (
    <div className="sched-main-inner">
      <div className="sched-detail-head">
        <div>
          <h2 className="sched-detail-title">{job.name}</h2>
          <div className="sched-detail-sub">
            <span className={`sched-badge target-${targetNorm}`}>
              {targetTypeLabel(job.target_type)}
            </span>
            <span>{job.human_schedule}</span>
            <span>·</span>
            <span>
              {job.enabled ? (
                <RelativeTime iso={job.next_run_at} direction="future" prefix="Next: " />
              ) : (
                'Schedule paused'
              )}
            </span>
          </div>
        </div>

        <div className="sched-action-bar">
          {isRunning && activeRunId ? (
            <button
              type="button"
              className="sched-btn sched-btn-danger"
              onClick={() => onCancelRun(job.id, activeRunId)}
            >
              <SquareIcon size={13} aria-hidden="true" />
              Cancel Run
            </button>
          ) : (
            <button
              type="button"
              className="sched-btn sched-btn-primary"
              onClick={() => onRunNow(job.id)}
            >
              <PlayIcon size={13} aria-hidden="true" />
              Run Now
            </button>
          )}

          {onOpenTaskChat && (
            <button
              type="button"
              className="sched-btn"
              onClick={() => onOpenTaskChat(job.id)}
              title="Open this scheduled task's dedicated chat thread"
            >
              <MessageSquareIcon size={13} aria-hidden="true" />
              Open Chat
            </button>
          )}

          <button
            type="button"
            className="sched-btn"
            onClick={() => onToggle(job.id, !job.enabled)}
          >
            <PauseIcon size={13} aria-hidden="true" />
            {job.enabled ? 'Pause' : 'Resume'}
          </button>

          <button
            type="button"
            className="sched-btn"
            onClick={() => onEdit(job.id)}
          >
            <PencilIcon size={13} aria-hidden="true" />
            Edit
          </button>

          <button
            type="button"
            className="sched-btn"
            onClick={() => onDuplicate(job.id)}
            title="Duplicate schedule"
          >
            <CopyIcon size={13} aria-hidden="true" />
            Duplicate
          </button>

          {confirmingDelete ? (
            <>
              <button
                type="button"
                className="sched-btn sched-btn-danger"
                onClick={() => {
                  setConfirmingDelete(false);
                  onDelete(job.id);
                }}
              >
                Confirm Delete
              </button>
              <button
                type="button"
                className="sched-btn"
                onClick={() => setConfirmingDelete(false)}
              >
                Cancel
              </button>
            </>
          ) : (
            <button
              type="button"
              className="sched-btn sched-btn-danger"
              onClick={() => setConfirmingDelete(true)}
            >
              <TrashIcon size={13} aria-hidden="true" />
              Delete
            </button>
          )}
        </div>
      </div>

      {/* Configuration Summary */}
      <section className="sched-section-card" aria-label="Task configuration">
        <h3 className="sched-section-title">Configuration & Guardrails</h3>
        <div className="sched-meta-grid">
          <div className="sched-meta-cell">
            <span className="sched-meta-label">Target</span>
            <span className="sched-meta-value">
              {targetTypeLabel(job.target_type)}
              {job.target_id ? ` (${job.target_id})` : ''}
            </span>
          </div>
          <div className="sched-meta-cell">
            <span className="sched-meta-label">Project Workspace</span>
            <span className="sched-meta-value">{projectName}</span>
          </div>
          <div className="sched-meta-cell">
            <span className="sched-meta-label">Model</span>
            <span className="sched-meta-value">{job.model || 'Default Active Model'}</span>
          </div>
          <div className="sched-meta-cell">
            <span className="sched-meta-label">Unattended Security Profile</span>
            <span className="sched-meta-value" style={{ display: 'inline-flex', alignItems: 'center', gap: 5 }}>
              <ShieldCheckIcon size={13} aria-hidden="true" style={{ color: 'var(--success)' }} />
              {permissionProfileLabel(job.permission_level)}
            </span>
          </div>
          <div className="sched-meta-cell">
            <span className="sched-meta-label">Timezone · Misfire</span>
            <span className="sched-meta-value">
              {job.timezone || 'local'} · {job.misfire_policy === 'run_once' ? 'Catch-up (15m)' : 'Skip missed'}
            </span>
          </div>
          <div className="sched-meta-cell">
            <span className="sched-meta-label">Concurrency · Timeout · Retries</span>
            <span className="sched-meta-value">
              max {job.max_concurrency ?? 1} · {job.timeout_secs}s · {job.max_retries} retries
            </span>
          </div>
        </div>

        {job.skills.length > 0 && (
          <div className="sched-meta-cell">
            <span className="sched-meta-label">Attached Skills</span>
            <div className="sched-chip-row" style={{ marginTop: 4 }}>
              {job.skills.map((skill) => (
                <span key={skill} className="sched-badge">
                  {skill}
                </span>
              ))}
            </div>
          </div>
        )}

        <div className="sched-meta-cell">
          <span className="sched-meta-label">
            {targetNorm === 'workflow' ? 'Workflow Input Payload' : 'Prompt / Instructions'}
          </span>
          <pre className="sched-prompt-box">{job.prompt || '(No prompt provided)'}</pre>
        </div>
      </section>

      {/* Next 5 Upcoming Runs */}
      <section className="sched-section-card" aria-label="Upcoming runs">
        <h3 className="sched-section-title">
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
            <CalendarIcon size={12} aria-hidden="true" />
            Upcoming Scheduled Runs
          </span>
          <span style={{ fontWeight: 400, textTransform: 'none', letterSpacing: 0 }}>
            {job.cadence_type}: {job.cadence_value}
          </span>
        </h3>
        {!job.enabled ? (
          <div className="sched-hint">
            Resume this schedule to activate upcoming triggers.
          </div>
        ) : job.next_runs_preview.length === 0 ? (
          <div className="sched-hint">No future runs scheduled.</div>
        ) : (
          <ol className="sched-upcoming-list">
            {job.next_runs_preview.map((iso, idx) => (
              <li key={iso} className="sched-upcoming-item">
                <span className="sched-upcoming-index">#{idx + 1}</span>
                <span>{formatLocalDateTime(iso)}</span>
                {idx === 0 && (
                  <span style={{ color: 'var(--accent)', fontWeight: 600 }}>
                    (<RelativeTime iso={iso} direction="future" />)
                  </span>
                )}
              </li>
            ))}
          </ol>
        )}
      </section>

      {/* Run History Timeline */}
      <section className="sched-section-card" aria-label="Run history">
        <h3 className="sched-section-title">
          <span>Run History ({runs.length})</span>
          <button
            type="button"
            className="sched-btn sched-btn-icon"
            onClick={() => onRefreshRuns(job.id)}
            disabled={runsLoading}
            title="Refresh run history"
            aria-label="Refresh run history"
          >
            <RefreshCwIcon size={12} aria-hidden="true" />
          </button>
        </h3>

        {runsLoading && runs.length === 0 ? (
          <div className="sched-hint">Loading execution history...</div>
        ) : runs.length === 0 ? (
          <div className="sched-hint">
            No executions recorded yet. Click <strong>Run Now</strong> to test this task immediately.
          </div>
        ) : (
          <div className="sched-runs-list">
            {runs.map((run) => {
              const statusNorm = run.status.toLowerCase();
              return (
                <article key={run.id} className="sched-run-row">
                  <div className="sched-run-top">
                    <div className="sched-run-left">
                      <span className={`sched-badge status-${statusNorm}`}>
                        {statusNorm === 'completed' ? (
                          <CheckCircleIcon size={11} aria-hidden="true" />
                        ) : statusNorm === 'failed' || statusNorm === 'interrupted' ? (
                          <AlertCircleIcon size={11} aria-hidden="true" />
                        ) : (
                          <ClockIcon size={11} aria-hidden="true" />
                        )}
                        {run.status}
                      </span>

                      <span className="sched-badge">{run.trigger_kind}</span>
                      {run.attempt > 1 && (
                        <span className="sched-badge">attempt #{run.attempt}</span>
                      )}

                      <span className="sched-run-time" title={run.started_at}>
                        {formatLocalDateTime(run.started_at)} (<RelativeTime iso={run.started_at} direction="past" />)
                      </span>

                      <span className="sched-run-time">
                        · {formatDurationMs(run.duration_ms)}
                      </span>
                    </div>

                    <div className="sched-action-bar">
                      {statusNorm === 'running' && (
                        <button
                          type="button"
                          className="sched-btn sched-btn-danger"
                          onClick={() => onCancelRun(job.id, run.id)}
                        >
                          <SquareIcon size={11} aria-hidden="true" />
                          Stop
                        </button>
                      )}
                      {run.session_id && onOpenSession && (
                        <button
                          type="button"
                          className="sched-btn"
                          onClick={() => onOpenSession(run.session_id!, job.project)}
                        >
                          Open in Chat
                          <ExternalLinkIcon size={12} aria-hidden="true" />
                        </button>
                      )}
                    </div>
                  </div>

                  {run.error_message && (
                    <div className="sched-run-error">{run.error_message}</div>
                  )}

                  {run.output_preview && (
                    <div className="sched-run-preview">{run.output_preview}</div>
                  )}
                </article>
              );
            })}
          </div>
        )}
      </section>
    </div>
  );
});
